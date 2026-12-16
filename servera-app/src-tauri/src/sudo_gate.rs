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

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Manager};

use crate::profile_manager;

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
    password: PasswordSlot,
    /// Several reads can need the password at once; only one may ask.
    asking: tokio::sync::Mutex<()>,
    declined_at: Mutex<Option<Instant>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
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
            password,
            asking: tokio::sync::Mutex::new(()),
            declined_at: Mutex::new(None),
        }
    }

    async fn ask(&self, label: Option<&str>, command: &str, confirm: bool, needs_password: bool, wrong_password: bool) -> Option<SudoAnswer> {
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
    pub async fn confirm(&self, label: Option<&str>, command: &str, needs_password: bool) -> Result<SudoAnswer, String> {
        let _turn = self.asking.lock().await;
        // Another dialog may have supplied it while this one waited its turn.
        let needs_password = needs_password && lock(&self.password).is_none();
        self.ask(label, command, true, needs_password, false)
            .await
            .ok_or_else(|| format!("{SUDO_CANCELLED}: the command was not run."))
    }

    /// Just the password: for reads, and after a wrong one. `None` = declined.
    pub async fn password(&self, command: &str, wrong: bool, is_read: bool) -> Option<SudoAnswer> {
        let _turn = self.asking.lock().await;
        if !wrong {
            if let Some(pw) = lock(&self.password).clone() {
                return Some(SudoAnswer { approved: true, password: Some(pw), remember: false });
            }
        }
        if is_read && lock(&self.declined_at).is_some_and(|t| t.elapsed() < READ_PROMPT_COOLDOWN) {
            return None;
        }
        let answer = self.ask(None, command, false, true, wrong).await;
        *lock(&self.declined_at) = if answer.is_none() { Some(Instant::now()) } else { None };
        answer
    }

    /// Save a password that has just worked to the profile's keyring entry, the
    /// same one the profile form writes. Only when the user ticked "remember".
    pub fn remember(&self, password: &str) {
        if let Some(id) = &self.profile_id {
            let _ = profile_manager::save_password("servera-sudo", &format!("profile:{id}"), password);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::invokes_sudo;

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
