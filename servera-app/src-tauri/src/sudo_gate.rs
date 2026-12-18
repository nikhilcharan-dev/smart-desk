//! The one place a privileged command waits for the user.
//!
//! A session's connection holds a [`SudoGate`]. Before anything that *changes*
//! the host runs with root rights, and whenever sudo wants a password the app
//! does not have, the gate emits `sudo-request` and suspends until the dialog
//! answers through `resolve_sudo_request`. It lives in the backend so that no
//! button, panel or future feature can reach `sudo` around it.
//!
//! Reads (status, listings) are never confirmed - they run on panel open and on
//! timers - but they do ask for the password when sudo needs one.

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Manager};

use crate::profile_manager;
use crate::ssh_client::SUDO_PASSWORD_INCORRECT;

/// Prefix of the error returned when the user declines (matched by the UI).
pub const SUDO_CANCELLED: &str = "SUDO_CANCELLED";

/// How long a dialog may sit unanswered before it counts as "no".
const ANSWER_TIMEOUT: Duration = Duration::from_secs(120);
/// After the user dismisses a password prompt raised by a read, polling panels
/// must not bring it straight back.
const READ_PROMPT_COOLDOWN: Duration = Duration::from_secs(60);

/// The session's sudo password, shared by every clone of its connection.
pub type PasswordSlot = Arc<Mutex<Option<String>>>;

/// Why a command is about to run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Intent<'a> {
    /// Only reads state: never confirmed.
    Read,
    /// Changes the host: confirmed before it runs as root. The label is what
    /// the dialog says is about to happen, when the command alone is not clear.
    Change(Option<&'a str>),
}

pub struct SudoAnswer {
    pub approved: bool,
    pub password: Option<String>,
    pub remember: bool,
}

pub struct SudoGate {
    app: AppHandle,
    session_id: String,
    /// Set for saved-profile sessions; only those can "remember" a password.
    profile_id: Option<String>,
    /// `user@host`, so the dialog says which server it is about.
    host: String,
    password: SharedPassword,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// The session's password and the turn to ask for it. Several commands can need
/// it at once: one asks, and keeps its turn until sudo has accepted what was
/// typed, so the others find it in the slot instead of asking again.
///
/// `ask(confirm, needs_password, wrong_password)` raises the dialog (`None` =
/// declined). `check(password)` tries it: `Ok(false)` = rejected, `Err` = sudo
/// refused for another reason. Only an accepted password is ever stored.
struct SharedPassword {
    slot: PasswordSlot,
    asking: tokio::sync::Mutex<()>,
    declined_at: Mutex<Option<Instant>>,
}

impl SharedPassword {
    fn new(slot: PasswordSlot) -> Self {
        Self { slot, asking: tokio::sync::Mutex::new(()), declined_at: Mutex::new(None) }
    }

    /// Check what was typed, asking again while sudo rejects it.
    async fn verify<A, AF, C, CF>(&self, mut answer: SudoAnswer, ask: &A, check: &C) -> Result<SudoAnswer, String>
    where
        A: Fn(bool, bool, bool) -> AF,
        AF: Future<Output = Option<SudoAnswer>>,
        C: Fn(String) -> CF,
        CF: Future<Output = Result<bool, String>>,
    {
        let mut tries = 1;
        loop {
            let Some(pw) = answer.password.clone() else { return Ok(answer) };
            if check(pw.clone()).await? {
                *lock(&self.slot) = Some(pw);
                return Ok(answer);
            }
            if tries == 3 {
                return Err(SUDO_PASSWORD_INCORRECT.to_string());
            }
            tries += 1;
            answer = ask(false, true, true).await.ok_or(SUDO_PASSWORD_INCORRECT)?;
        }
    }

    /// `Ok(None)` = the change was declined.
    async fn confirm<A, AF, C, CF>(&self, needs_password: bool, ask: A, check: C) -> Result<Option<SudoAnswer>, String>
    where
        A: Fn(bool, bool, bool) -> AF,
        AF: Future<Output = Option<SudoAnswer>>,
        C: Fn(String) -> CF,
        CF: Future<Output = Result<bool, String>>,
    {
        let _turn = self.asking.lock().await;
        // Another dialog may have supplied it while this one waited its turn.
        let needs_password = needs_password && lock(&self.slot).is_none();
        let Some(answer) = ask(true, needs_password, false).await else { return Ok(None) };
        self.verify(answer, &ask, &check).await.map(Some)
    }

    /// `rejected` is a password sudo has just turned down: it is dropped from
    /// the slot, unless someone else has already replaced it. `Ok(None)` =
    /// declined.
    async fn password<A, AF, C, CF>(&self, rejected: Option<&str>, is_read: bool, ask: A, check: C) -> Result<Option<SudoAnswer>, String>
    where
        A: Fn(bool, bool, bool) -> AF,
        AF: Future<Output = Option<SudoAnswer>>,
        C: Fn(String) -> CF,
        CF: Future<Output = Result<bool, String>>,
    {
        let _turn = self.asking.lock().await;
        {
            let mut slot = lock(&self.slot);
            if rejected.is_some() && slot.as_deref() == rejected {
                *slot = None;
            }
            if let Some(pw) = slot.clone() {
                return Ok(Some(SudoAnswer { approved: true, password: Some(pw), remember: false }));
            }
        }
        if is_read && lock(&self.declined_at).is_some_and(|t| t.elapsed() < READ_PROMPT_COOLDOWN) {
            return Ok(None);
        }
        let result = match ask(false, true, rejected.is_some()).await {
            Some(answer) => self.verify(answer, &ask, &check).await.map(Some),
            None => Ok(None),
        };
        let gave_up = matches!(&result, Ok(None)) || matches!(&result, Err(e) if e == SUDO_PASSWORD_INCORRECT);
        *lock(&self.declined_at) = gave_up.then(Instant::now);
        result
    }
}

/// Does `command` call `sudo`/`doas` itself? With passwordless sudo such a
/// command succeeds on the plain channel and never reaches the sudo ladder, so
/// it has to be spotted by name. A false positive only costs one extra click.
pub fn invokes_sudo(command: &str) -> bool {
    command
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .any(|word| word == "sudo" || word == "doas")
}

impl SudoGate {
    pub fn new(app: AppHandle, session_id: String, profile_id: Option<String>, host: String, password: PasswordSlot) -> Self {
        Self {
            app,
            session_id,
            profile_id,
            host,
            password: SharedPassword::new(password),
        }
    }

    async fn ask(&self, label: Option<&str>, command: &str, confirm: bool, needs_password: bool, wrong_password: bool) -> Option<SudoAnswer> {
        self.request(label, command, confirm, needs_password, wrong_password, true).await
    }

    /// "Go ahead?" for a change that runs as the login user, such as stopping
    /// an app: confirmed like any other, but without claiming it is root.
    pub async fn confirm_unprivileged(&self, label: &str, command: &str) -> Result<(), String> {
        self.request(Some(label), command, true, false, false, false)
            .await
            .map(|_| ())
            .ok_or_else(|| format!("{SUDO_CANCELLED}: the command was not run."))
    }

    async fn request(&self, label: Option<&str>, command: &str, confirm: bool, needs_password: bool, wrong_password: bool, as_root: bool) -> Option<SudoAnswer> {
        let request_id = uuid::Uuid::new_v4().to_string();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let state = self.app.state::<crate::AppState>();
        state.register_sudo(&request_id, tx);
        let _ = self.app.emit(
            "sudo-request",
            serde_json::json!({
                "request_id": request_id,
                "session_id": self.session_id,
                "host": self.host,
                "label": label,
                "command": command,
                "confirm": confirm,
                "as_root": as_root,
                "needs_password": needs_password,
                "wrong_password": wrong_password,
                "can_remember": self.profile_id.is_some(),
            }),
        );
        match tokio::time::timeout(ANSWER_TIMEOUT, rx).await {
            Ok(Ok(answer)) if answer.approved => Some(answer),
            _ => {
                state.take_sudo(&request_id);
                None
            }
        }
    }

    /// "Run this as root?" - asking for the password in the same dialog when
    /// sudo will want one. Declining is an error, so nothing runs.
    pub async fn confirm<C, CF>(&self, label: Option<&str>, command: &str, needs_password: bool, check: C) -> Result<(), String>
    where
        C: Fn(String) -> CF,
        CF: Future<Output = Result<bool, String>>,
    {
        let ask = |confirm, needs_password, wrong| {
            self.ask(label.filter(|_| confirm), command, confirm, needs_password, wrong)
        };
        let answer = self
            .password
            .confirm(needs_password, ask, check)
            .await?
            .ok_or_else(|| format!("{SUDO_CANCELLED}: the command was not run."))?;
        self.remember_if_asked(&answer);
        Ok(())
    }

    /// Just the password: for reads, and after `rejected` one. `None` =
    /// declined.
    pub async fn password<C, CF>(&self, command: &str, rejected: Option<&str>, is_read: bool, check: C) -> Result<Option<String>, String>
    where
        C: Fn(String) -> CF,
        CF: Future<Output = Result<bool, String>>,
    {
        let ask = |confirm, needs_password, wrong| self.ask(None, command, confirm, needs_password, wrong);
        let answer = self.password.password(rejected, is_read, ask, check).await?;
        Ok(answer.and_then(|a| {
            self.remember_if_asked(&a);
            a.password
        }))
    }

    /// Save a password that has just worked to the profile's keyring entry, the
    /// same one the profile form writes. Only when the user ticked "remember".
    fn remember_if_asked(&self, answer: &SudoAnswer) {
        if let (true, Some(id), Some(password)) = (answer.remember, &self.profile_id, &answer.password) {
            let _ = profile_manager::save_password("servera-sudo", &format!("profile:{id}"), password);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A dialog the user takes a while over, answering from `typed`, and a sudo
    /// a round trip away that only accepts "right".
    struct Rig {
        shared: SharedPassword,
        typed: Mutex<VecDeque<&'static str>>,
        dialogs: AtomicUsize,
    }

    impl Rig {
        fn new(saved: Option<&str>, typed: &[&'static str]) -> Self {
            Self {
                shared: SharedPassword::new(Arc::new(Mutex::new(saved.map(str::to_string)))),
                typed: Mutex::new(typed.iter().copied().collect()),
                dialogs: AtomicUsize::new(0),
            }
        }

        async fn ask(&self) -> Option<SudoAnswer> {
            self.dialogs.fetch_add(1, Ordering::SeqCst);
            tokio::task::yield_now().await;
            let password = lock(&self.typed).pop_front()?.to_string();
            Some(SudoAnswer { approved: true, password: Some(password), remember: false })
        }

        async fn check(pw: String) -> Result<bool, String> {
            tokio::task::yield_now().await;
            Ok(pw == "right")
        }

        async fn read(&self, rejected: Option<&str>) -> Result<Option<String>, String> {
            let answer = self.shared.password(rejected, true, |_, _, _| self.ask(), Self::check).await?;
            Ok(answer.and_then(|a| a.password))
        }

        fn dialogs(&self) -> usize {
            self.dialogs.load(Ordering::SeqCst)
        }

        fn stored(&self) -> Option<String> {
            lock(&self.shared.slot).clone()
        }
    }

    fn right() -> Result<Option<String>, String> {
        Ok(Some("right".into()))
    }

    #[tokio::test]
    async fn one_typed_password_serves_every_waiter() {
        let rig = Rig::new(None, &["right"]);
        assert_eq!(tokio::join!(rig.read(None), rig.read(None), rig.read(None)), (right(), right(), right()));
        assert_eq!(rig.dialogs(), 1);
    }

    #[tokio::test]
    async fn a_password_from_the_confirm_dialog_serves_waiting_reads() {
        let rig = Rig::new(None, &["right"]);
        let change = rig.shared.confirm(true, |_, _, _| rig.ask(), Rig::check);
        let (change, read) = tokio::join!(change, rig.read(None));
        assert!(change.unwrap().is_some());
        assert_eq!((read, rig.dialogs()), (right(), 1));
    }

    #[tokio::test]
    async fn a_stale_saved_password_is_replaced_by_one_dialog() {
        let rig = Rig::new(Some("stale"), &["right"]);
        assert_eq!(tokio::join!(rig.read(Some("stale")), rig.read(Some("stale"))), (right(), right()));
        assert_eq!(rig.dialogs(), 1);
    }

    #[tokio::test]
    async fn a_wrong_password_is_never_stored() {
        let rig = Rig::new(None, &["no", "right"]);
        assert_eq!((rig.read(None).await, rig.dialogs()), (right(), 2));

        let rig = Rig::new(None, &["no", "nope", "never"]);
        let (first, second) = tokio::join!(rig.read(None), rig.read(None));
        assert_eq!(first, Err(SUDO_PASSWORD_INCORRECT.to_string()));
        // Given up on: the reads behind it do not raise the dialog again.
        assert_eq!((second, rig.dialogs(), rig.stored()), (Ok(None), 3, None));
    }

    #[test]
    fn spots_sudo_typed_into_a_command() {
        for c in ["sudo rm -rf /x", "cd /a && sudo systemctl restart x", "/usr/bin/sudo -n id", "doas reboot", "a|sudo tee f"] {
            assert!(invokes_sudo(c), "{c}");
        }
        for c in ["rm -rf /x", "cat /etc/sudoers", "echo pseudo", "visudo -c", "ls sudo_logs"] {
            assert!(!invokes_sudo(c), "{c}");
        }
    }
}
