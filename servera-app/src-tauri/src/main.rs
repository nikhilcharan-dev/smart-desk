#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ai_config;
mod ai_provider;
mod profile_manager;
mod ssh_client;
mod local_ops;
mod ssh_config;
mod os_support;
mod wireguard;
mod known_hosts;
mod vscode_remote;
mod vault;
mod russh_client;
mod russh_tunnel;
mod sudo_gate;
mod deploy_commands;

use ai_config::{AiConfig, AiConfigManager};
use profile_manager::{Profile, ProfileManager};
use russh_client::{DialTarget, RusshExecConn};
use std::sync::Mutex;
use std::collections::{HashMap, HashSet};
use tauri::{AppHandle, State, Manager};
use serde::{Deserialize, Serialize};
use sysinfo::{CpuRefreshKind, Disks, MemoryRefreshKind, RefreshKind, System};

/* =========================
   STATE
   ========================= */

type MfaSender = tokio::sync::oneshot::Sender<Vec<String>>;
type HostKeySender = tokio::sync::oneshot::Sender<bool>;

struct AppState {
    /// One SSH connection per session id. Everything the app does to a host —
    /// commands, SFTP, the latency probe, log streams, tunnels — is a channel
    /// on it, so cloning a value out and awaiting the clone never contends
    /// with anything else using the connection. See russh_client.rs.
    conns: Mutex<HashMap<String, RusshExecConn>>,
    /// The terminal of each session or split pane, keyed by the same ids as
    /// `conns` — except a split pane, which shares its host's existing
    /// connection and so has a PTY here and no entry there.
    russh_ptys: Mutex<HashMap<String, russh_client::RusshPtySession>>,
    mfa_channels: Mutex<HashMap<String, MfaSender>>,
    host_key_channels: Mutex<HashMap<String, HostKeySender>>,
    /// Open sudo dialogs by request id. See sudo_gate.rs.
    sudo_channels: Mutex<HashMap<String, tokio::sync::oneshot::Sender<sudo_gate::SudoAnswer>>>,
    // Session ids that trust an unknown host key on first sight instead of
    // prompting — set for saved-profile connections, where the user already
    // vouched for the host by saving it. Changed keys still hard-refuse.
    auto_trust_sessions: Mutex<HashSet<String>>,
    /// Dropping a value stops its stream.
    log_streams: Mutex<HashMap<String, russh_client::LogStream>>,
    /// Dropping a value stops its tunnel — see `RusshTunnel`'s `Drop` impl.
    russh_tunnels: Mutex<HashMap<String, russh_tunnel::RusshTunnel>>,
    wireguard: wireguard::GatewaySlot,
    system: Mutex<System>,
}

impl AppState {
    fn new() -> Self {
        Self {
            conns: Mutex::new(HashMap::new()),
            russh_ptys: Mutex::new(HashMap::new()),
            mfa_channels: Mutex::new(HashMap::new()),
            host_key_channels: Mutex::new(HashMap::new()),
            sudo_channels: Mutex::new(HashMap::new()),
            auto_trust_sessions: Mutex::new(HashSet::new()),
            log_streams: Mutex::new(HashMap::new()),
            russh_tunnels: Mutex::new(HashMap::new()),
            wireguard: Mutex::new(None),
            // CPU and memory only: that is all `get_local_stats` reads, and
            // `new_all` scans every process before the window can open.
            system: Mutex::new(System::new_with_specifics(
                RefreshKind::nothing()
                    .with_cpu(CpuRefreshKind::everything())
                    .with_memory(MemoryRefreshKind::everything()),
            )),
        }
    }

    /// A handle to the session's connection. Cheap: the value is a bundle of
    /// `Arc`s, and the lock is never held past this call, so the caller can
    /// await on the clone freely.
    fn get_conn(&self, id: &str) -> Option<RusshExecConn> {
        let guard = self.conns.lock().unwrap_or_else(|p| p.into_inner());
        guard.get(id).cloned()
    }

    fn set_conn(&self, id: &str, conn: RusshExecConn) {
        let mut guard = self.conns.lock().unwrap_or_else(|p| p.into_inner());
        guard.insert(id.to_string(), conn);
    }

    /// Dropping the stored value releases the connection once nothing else
    /// (an in-flight command, a tunnel riding on it) still holds it.
    fn close_conn(&self, id: &str) {
        let mut guard = self.conns.lock().unwrap_or_else(|p| p.into_inner());
        guard.remove(id);
    }

    /// Any live connection that was dialed to this target — what a split pane
    /// opens its terminal on instead of dialing the same host again.
    fn find_conn_matching(&self, ip: &str, port: u16, user: &str) -> Option<RusshExecConn> {
        let guard = self.conns.lock().unwrap_or_else(|p| p.into_inner());
        guard.values().find(|c| c.dial_matches(ip, port, user)).cloned()
    }

    fn get_russh_pty(&self, id: &str) -> Option<russh_client::RusshPtySession> {
        let guard = self.russh_ptys.lock().unwrap_or_else(|p| p.into_inner());
        guard.get(id).cloned()
    }

    fn set_russh_pty(&self, id: &str, pty: russh_client::RusshPtySession) {
        let mut guard = self.russh_ptys.lock().unwrap_or_else(|p| p.into_inner());
        guard.insert(id.to_string(), pty);
    }

    /// Dropping the removed `RusshPtySession` drops its `input_tx`; the
    /// reader/writer task's `input_rx.recv()` then returns `None` and the
    /// task exits on its own, closing its channel.
    fn close_russh_pty(&self, id: &str) {
        let mut guard = self.russh_ptys.lock().unwrap_or_else(|p| p.into_inner());
        guard.remove(id);
    }

    fn register_mfa(&self, id: &str, tx: MfaSender) {
        let mut guard = self.mfa_channels.lock().unwrap_or_else(|p| p.into_inner());
        guard.insert(id.to_string(), tx);
    }

    fn resolve_mfa(&self, id: &str, responses: Vec<String>) -> bool {
        let mut guard = self.mfa_channels.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(tx) = guard.remove(id) {
            let _ = tx.send(responses);
            true
        } else {
            false
        }
    }

    fn register_host_key(&self, id: &str, tx: HostKeySender) {
        let mut guard = self.host_key_channels.lock().unwrap_or_else(|p| p.into_inner());
        guard.insert(id.to_string(), tx);
    }

    /// Remove a pending host-key registration without answering it (timeout cleanup).
    fn take_host_key(&self, id: &str) {
        let mut guard = self.host_key_channels.lock().unwrap_or_else(|p| p.into_inner());
        guard.remove(id);
    }

    fn register_sudo(&self, id: &str, tx: tokio::sync::oneshot::Sender<sudo_gate::SudoAnswer>) {
        let mut guard = self.sudo_channels.lock().unwrap_or_else(|p| p.into_inner());
        guard.insert(id.to_string(), tx);
    }

    /// Remove a pending dialog without answering it (timeout cleanup).
    fn take_sudo(&self, id: &str) -> Option<tokio::sync::oneshot::Sender<sudo_gate::SudoAnswer>> {
        let mut guard = self.sudo_channels.lock().unwrap_or_else(|p| p.into_inner());
        guard.remove(id)
    }

    /// Mark (or clear) a session as auto-trusting unknown host keys.
    fn set_auto_trust(&self, id: &str, on: bool) {
        let mut guard = self.auto_trust_sessions.lock().unwrap_or_else(|p| p.into_inner());
        if on { guard.insert(id.to_string()); } else { guard.remove(id); }
    }

    fn is_auto_trust(&self, id: &str) -> bool {
        let guard = self.auto_trust_sessions.lock().unwrap_or_else(|p| p.into_inner());
        guard.contains(id)
    }

    fn resolve_host_key(&self, id: &str, accepted: bool) -> bool {
        let mut guard = self.host_key_channels.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(tx) = guard.remove(id) {
            let _ = tx.send(accepted);
            true
        } else {
            false
        }
    }
}

/// RAII guard that clears a session's auto-trust flag on every exit path, so an
/// early `?` return mid-dial can't leave the flag set — which would otherwise
/// silently trust a later ad-hoc connection that reuses the same session id.
struct AutoTrustGuard<'a> {
    state: &'a AppState,
    id: String,
}

impl Drop for AutoTrustGuard<'_> {
    fn drop(&mut self) {
        self.state.set_auto_trust(&self.id, false);
    }
}

/// The session's connection, or the error every command that needs one
/// reports when there is none.
fn conn_for(state: &AppState, session_id: &str) -> Result<RusshExecConn, String> {
    state
        .get_conn(session_id)
        .ok_or_else(|| "No exec session found".to_string())
}

/// What a session is dialed with, once the profile has been looked up and the
/// WireGuard first-hop rewrite applied.
struct SessionDial {
    ip: String,
    port: u16,
    user: String,
    password: Option<String>,
    private_key: Option<String>,
    jump: Option<String>,
    /// Known from a previous connection (the profile remembers it); skips
    /// detection when present.
    remote_os: Option<ssh_client::RemoteOs>,
    sudo_password: Option<String>,
    /// Set for saved profiles, which can remember a typed sudo password.
    profile_id: Option<String>,
}

/// Open the terminal and connection for `session_id`, returning the host key
/// fingerprint and the remote OS.
///
/// A primary session dials its own connection, probes it (OS, root, latency
/// channel) and opens a PTY on it. A split pane (`primary == false`) is only a
/// terminal: it opens a PTY channel on the connection its host already has,
/// rather than dialing the same host again, and only dials (without probes)
/// when no such connection exists. Background commands always go through the
/// main session's connection, so a pane needs nothing else.
///
/// Nothing is registered in `AppState` unless the whole sequence succeeds, so
/// a failure — auth, the PTY channel refusing to open — leaves no
/// half-registered session behind.
async fn open_session(
    state: &AppState,
    app: &AppHandle,
    session_id: &str,
    dial: &SessionDial,
    primary: bool,
) -> Result<(String, ssh_client::RemoteOs), String> {
    if !primary {
        if let Some(conn) = state.find_conn_matching(&dial.ip, dial.port, &dial.user) {
            let pty = conn.open_pty(app.clone(), session_id.to_string()).await?;
            state.set_russh_pty(session_id, pty);
            return Ok((conn.host_key_fingerprint.clone().unwrap_or_default(), conn.remote_os));
        }
    }

    let target = DialTarget {
        ip: &dial.ip,
        port: dial.port,
        user: &dial.user,
        password: dial.password.as_deref(),
        private_key: dial.private_key.as_deref(),
        proxy_jump: dial.jump.as_deref(),
    };
    let mut conn = RusshExecConn::dial(&target, app, session_id, dial.remote_os, primary).await?;
    conn.set_sudo_password(dial.sudo_password.clone());
    if primary {
        conn.set_sudo_gate(app.clone(), session_id, dial.profile_id.clone());
    }
    let pty = conn.open_pty(app.clone(), session_id.to_string()).await?;

    let fingerprint = conn.host_key_fingerprint.clone().unwrap_or_default();
    let remote_os = conn.remote_os;
    state.set_conn(session_id, conn);
    state.set_russh_pty(session_id, pty);
    Ok((fingerprint, remote_os))
}

// A command that is not `async` runs on the UI thread and freezes the window
// until it returns, so anything touching the disk, the keyring or another
// program is marked `#[tauri::command(async)]`. Two kinds stay on the UI thread
// on purpose, because it runs them one at a time and in order: terminal input
// (keystrokes must not overtake each other), and the commands that load, change
// and save a store (two at once would lose one of the changes).

/* =========================
   PROFILE COMMANDS
   ========================= */

#[tauri::command]
fn save_profile(app: AppHandle, profile: Profile, password: Option<String>, sudo_password: Option<String>) -> Result<(), String> {
    let mgr = ProfileManager::new(&app);
    let mut profiles = mgr.load()?;

    if let Some(idx) = profiles.iter().position(|p| p.id == profile.id) {
        profiles[idx] = profile.clone();
    } else {
        profiles.push(profile.clone());
    }

    mgr.save(profiles)?;

    let key_user = format!("profile:{}", profile.id);
    if let Some(pwd) = password {
        profile_manager::save_password("servera", &key_user, &pwd)?;
    }

    // Sudo password lives only in the keyring under a separate service, never in
    // profiles.json. An empty string is a clear-request (delete the entry); a
    // None means "unchanged" so editing other fields does not wipe it.
    match sudo_password {
        Some(pwd) if pwd.is_empty() => {
            let _ = profile_manager::delete_password("servera-sudo", &key_user);
        }
        Some(pwd) => {
            profile_manager::save_password("servera-sudo", &key_user, &pwd)?;
        }
        None => {}
    }

    Ok(())
}

/// Report whether a sudo password is stored for this profile, so the edit form
/// can show "set" vs "not set" without ever exposing the value itself.
#[tauri::command(async)]
fn has_sudo_password(id: String) -> bool {
    let key_user = format!("profile:{}", id);
    profile_manager::get_password("servera-sudo", &key_user).is_ok()
}

#[tauri::command(async)]
fn load_profiles(app: AppHandle) -> Result<Vec<Profile>, String> {
    ProfileManager::new(&app).load()
}

#[tauri::command]
fn delete_profile(app: AppHandle, id: String) -> Result<(), String> {
    let mgr = ProfileManager::new(&app);
    let mut profiles = mgr.load()?;
    profiles.retain(|p| p.id != id);
    mgr.save(profiles)?;

    let key_user = format!("profile:{}", id);
    let _ = profile_manager::delete_password("servera", &key_user);
    let _ = profile_manager::delete_password("servera-sudo", &key_user);
    let _ = profile_manager::delete_password("servera-wireguard", &id);
    let _ = profile_manager::delete_password("servera-wireguard-psk", &id);
    Ok(())
}

#[tauri::command]
fn set_profile_default_path(app: AppHandle, id: String, mode: String, path: String) -> Result<(), String> {
    let mgr = ProfileManager::new(&app);
    let mut profiles = mgr.load()?;
    let profile = profiles.iter_mut().find(|p| p.id == id).ok_or("Profile not found")?;
    if mode == "local" {
        profile.default_local_path = Some(path);
    } else {
        profile.default_remote_path = Some(path);
    }
    mgr.save(profiles)
}

#[tauri::command]
async fn connect_to_profile(
    app: AppHandle,
    state: State<'_, AppState>,
    profile_id: String,
    session_id: String,
    primary: Option<bool>,
) -> Result<String, String> {
    // The user vouched for this host by saving it as a profile, so trust an
    // unknown host key on first sight instead of prompting. The guard clears
    // the flag when the dial finishes or bails out. A *changed* key is still
    // hard-refused, and ad-hoc/Quick-Connect dials still get the prompt.
    state.set_auto_trust(&session_id, true);
    let _trust_guard = AutoTrustGuard { state: state.inner(), id: session_id.clone() };

    // The keyring and the WireGuard resolver are synchronous.
    let dial = tokio::task::block_in_place(|| -> Result<SessionDial, String> {
        let mgr = ProfileManager::new(&app);
        let profiles = mgr.load()?;
        let profile = profiles.iter().find(|p| p.id == profile_id).ok_or("Profile not found")?;

        let key_user = format!("profile:{}", profile_id);
        let password = profile_manager::get_password("servera", &key_user).ok();

        if password.is_none() && profile.private_key_path.is_none() {
            return Err("Password not found and no private key provided".to_string());
        }

        let (dial_ip, dial_port, dial_jump) = wireguard::resolve_first_hop(
            &app,
            &state.wireguard,
            &profile.ip,
            profile.port,
            profile.proxy_jump.as_deref(),
            profile.wg_mode.as_deref(),
        )?;

        Ok(SessionDial {
            ip: dial_ip,
            port: dial_port,
            user: profile.user.clone(),
            password,
            private_key: profile.private_key_path.clone(),
            jump: dial_jump,
            remote_os: profile.remote_os.as_ref().map(|s| ssh_client::RemoteOs::from_str(s)),
            sudo_password: profile_manager::get_password("servera-sudo", &key_user).ok(),
            profile_id: Some(profile_id.clone()),
        })
    })?;

    let primary = primary != Some(false);
    let (fingerprint, detected_os) = open_session(&state, &app, &session_id, &dial, primary).await?;

    // Remember a freshly detected OS so the next connection skips the probe.
    // Re-read the profiles rather than writing back the ones loaded before the
    // dial, which could undo an edit made while it was in progress.
    if primary && dial.remote_os.is_none() {
        let mgr = ProfileManager::new(&app);
        if let Ok(mut profiles) = mgr.load() {
            if let Some(profile) = profiles.iter_mut().find(|p| p.id == profile_id) {
                profile.remote_os = Some(detected_os.as_str().to_string());
                let _ = mgr.save(profiles);
            }
        }
    }
    Ok(fingerprint)
}

/* =========================
   SSH SESSION COMMANDS
   ========================= */

#[tauri::command]
async fn start_ssh_session(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: String,
    ip: String,
    user: String,
    port: u16,
    password: Option<String>,
    private_key: Option<String>,
    proxy_jump: Option<String>,
    primary: Option<bool>,
) -> Result<String, String> {
    let (dial_ip, dial_port, dial_jump) = tokio::task::block_in_place(|| {
        wireguard::resolve_first_hop(&app, &state.wireguard, &ip, port, proxy_jump.as_deref(), None)
    })?;

    let dial = SessionDial {
        ip: dial_ip,
        port: dial_port,
        user,
        password,
        private_key,
        jump: dial_jump,
        remote_os: None,
        sudo_password: None,
        profile_id: None,
    };
    let (fingerprint, _os) = open_session(&state, &app, &session_id, &dial, primary != Some(false)).await?;
    Ok(fingerprint)
}

#[tauri::command]
fn resolve_mfa_response(state: State<'_, AppState>, session_id: String, responses: Vec<String>) -> bool {
    state.resolve_mfa(&session_id, responses)
}

#[tauri::command]
fn resolve_host_key_response(state: State<'_, AppState>, session_id: String, accepted: bool) -> bool {
    state.resolve_host_key(&session_id, accepted)
}

/// Remove a stored host key so the next connection re-prompts. Used after a
/// server's key was legitimately rotated and the change was refused.
#[tauri::command]
fn forget_known_host(app: AppHandle, host: String, port: u16) -> Result<(), String> {
    known_hosts::forget(&app, &host, port)
}

#[tauri::command]
fn send_ssh_input(state: State<'_, AppState>, session_id: String, input: String) -> Result<(), String> {
    let pty = state.get_russh_pty(&session_id).ok_or("No session found")?;
    pty.send_input(&input)
}

#[tauri::command]
fn close_ssh_session(state: State<'_, AppState>, session_id: String) {
    state.close_russh_pty(&session_id);
    state.close_conn(&session_id);
}

/// Full teardown for logout: drop every SSH session (main terminal *and* every
/// TermHub pane), every connection, every log stream and every tunnel, plus
/// any pending prompt channels. Closing only the main session left background
/// readers and forwards attached to the previous host, so output from the old
/// server kept arriving after connecting to a new one.
#[tauri::command]
fn disconnect_all(state: State<'_, AppState>) {
    // Dropping each RusshPtySession drops its input_tx, which is what stops
    // that session's reader/writer task — see close_russh_pty's doc comment.
    state.russh_ptys.lock().unwrap_or_else(|p| p.into_inner()).clear();
    state.conns.lock().unwrap_or_else(|p| p.into_inner()).clear();
    // Dropping each value stops it.
    state.log_streams.lock().unwrap_or_else(|p| p.into_inner()).clear();
    state.russh_tunnels.lock().unwrap_or_else(|p| p.into_inner()).clear();

    // Dropping the senders wakes anything blocked on a prompt so a half-finished
    // handshake can't resolve against the next connection's session id.
    state.mfa_channels.lock().unwrap_or_else(|p| p.into_inner()).clear();
    state.host_key_channels.lock().unwrap_or_else(|p| p.into_inner()).clear();
    // Dropping a sender answers its dialog with "no".
    state.sudo_channels.lock().unwrap_or_else(|p| p.into_inner()).clear();
    state.auto_trust_sessions.lock().unwrap_or_else(|p| p.into_inner()).clear();
}

#[tauri::command]
fn resize_terminal(state: State<'_, AppState>, session_id: String, cols: u32, rows: u32) -> Result<(), String> {
    if let Some(pty) = state.get_russh_pty(&session_id) {
        pty.resize(cols, rows)?;
    }
    Ok(())
}

#[tauri::command]
async fn exec_ssh_command(state: State<'_, AppState>, session_id: String, command: String, read_only: Option<bool>) -> Result<String, String> {
    // Auto-fallback: run as the login user, transparently escalating to sudo
    // only when the command fails for lack of privileges.
    // `read_only` is the panel saying "this only reads": anything else is
    // confirmed by the user before it runs as root.
    let conn = conn_for(&state, &session_id)?;
    if read_only == Some(true) {
        conn.exec_command_auto_read(&command).await
    } else {
        conn.exec_command_auto(&command).await
    }
}

/// Always-elevate variant of `exec_ssh_command`. Runs the command through the
/// sudo path (`sudo -n`, then `sudo -S` with the profile's stored password)
/// regardless of whether the plain command would have succeeded — used by the
/// "Run with sudo" toggle for commands that succeed with degraded output as a
/// normal user (e.g. `ss -tlnp` without process names).
#[tauri::command]
async fn exec_ssh_command_sudo(state: State<'_, AppState>, session_id: String, command: String, read_only: Option<bool>) -> Result<String, String> {
    let conn = conn_for(&state, &session_id)?;
    if read_only == Some(true) {
        conn.exec_command_sudo_read(&command).await
    } else {
        conn.exec_command_sudo(&command).await
    }
}

/// The user's answer to a `sudo-request` dialog.
#[tauri::command]
fn resolve_sudo_request(state: State<'_, AppState>, request_id: String, approved: bool, password: Option<String>, remember: bool) -> bool {
    match state.take_sudo(&request_id) {
        Some(tx) => {
            let password = password.filter(|p| !p.is_empty());
            tx.send(sudo_gate::SudoAnswer { approved, password, remember }).is_ok()
        }
        None => false,
    }
}

/// Round-trip SSH latency for a session: one real round trip on a dedicated
/// channel that nothing else touches. `None` when there is no connection or
/// the probe channel is busy, which the TopBar reads as "keep the last
/// reading".
#[tauri::command]
async fn get_connection_latency(state: State<'_, AppState>, session_id: String) -> Result<Option<u64>, String> {
    match state.get_conn(&session_id) {
        Some(conn) => conn.latency().await,
        None => Ok(None),
    }
}

/* =========================
   SFTP COMMANDS
   ========================= */

#[tauri::command]
async fn sftp_list(state: State<'_, AppState>, session_id: String, path: String) -> Result<Vec<ssh_client::FileNode>, String> {
    conn_for(&state, &session_id)?.sftp_list(&path).await
}

#[tauri::command]
async fn sftp_search(state: State<'_, AppState>, session_id: String, path: String, query: String) -> Result<Vec<ssh_client::FileNode>, String> {
    conn_for(&state, &session_id)?.sftp_search(&path, &query).await
}

#[tauri::command]
async fn sftp_read(state: State<'_, AppState>, session_id: String, path: String) -> Result<tauri::ipc::Response, String> {
    // Raw bytes (an ArrayBuffer in the UI): a `Vec<u8>` crosses as a JSON array
    // of numbers, several times the size of the file.
    conn_for(&state, &session_id)?.sftp_read(&path).await.map(tauri::ipc::Response::new)
}

#[tauri::command]
async fn sftp_write(state: State<'_, AppState>, session_id: String, path: String, content: Vec<u8>) -> Result<(), String> {
    conn_for(&state, &session_id)?.sftp_write(&path, &content).await
}

#[tauri::command]
async fn sftp_write_sudo(state: State<'_, AppState>, session_id: String, path: String, content: Vec<u8>) -> Result<(), String> {
    conn_for(&state, &session_id)?.sftp_write_sudo(&path, &content).await
}

#[tauri::command]
async fn sftp_upload(app: tauri::AppHandle, state: State<'_, AppState>, session_id: String, local_path: String, remote_path: String) -> Result<(), String> {
    conn_for(&state, &session_id)?.sftp_upload(&app, &local_path, &remote_path).await
}

#[tauri::command]
async fn sftp_upload_sudo(app: tauri::AppHandle, state: State<'_, AppState>, session_id: String, local_path: String, remote_path: String) -> Result<(), String> {
    conn_for(&state, &session_id)?.sftp_upload_sudo(&app, &local_path, &remote_path).await
}

#[tauri::command]
async fn sftp_download(app: tauri::AppHandle, state: State<'_, AppState>, session_id: String, remote_path: String, local_path: String) -> Result<(), String> {
    conn_for(&state, &session_id)?.sftp_download(&app, &remote_path, &local_path).await
}

#[tauri::command]
async fn sftp_create_dir(state: State<'_, AppState>, session_id: String, path: String) -> Result<(), String> {
    conn_for(&state, &session_id)?.sftp_create_dir(&path).await
}

#[tauri::command]
async fn sftp_create_file(state: State<'_, AppState>, session_id: String, path: String) -> Result<(), String> {
    conn_for(&state, &session_id)?.sftp_create_file(&path).await
}

#[tauri::command]
async fn sftp_delete(state: State<'_, AppState>, session_id: String, path: String, is_dir: bool) -> Result<(), String> {
    conn_for(&state, &session_id)?.sftp_delete(&path, is_dir).await
}

#[tauri::command]
async fn sftp_delete_sudo(state: State<'_, AppState>, session_id: String, path: String, is_dir: bool) -> Result<(), String> {
    conn_for(&state, &session_id)?.sftp_delete_sudo(&path, is_dir).await
}

#[tauri::command]
async fn get_remote_user_info(state: State<'_, AppState>, session_id: String) -> Result<String, String> {
    conn_for(&state, &session_id)?.get_user_info().await
}

#[tauri::command]
async fn sftp_get_permissions(state: State<'_, AppState>, session_id: String, path: String) -> Result<String, String> {
    conn_for(&state, &session_id)?.sftp_get_permissions(&path).await
}

#[tauri::command]
async fn upgrade_remote_access(state: State<'_, AppState>, session_id: String, path: String, action: String) -> Result<String, String> {
    conn_for(&state, &session_id)?.upgrade_access(&path, &action).await
}

#[tauri::command]
async fn sftp_rename(state: State<'_, AppState>, session_id: String, old_path: String, new_path: String) -> Result<(), String> {
    conn_for(&state, &session_id)?.sftp_rename(&old_path, &new_path).await
}

#[tauri::command]
async fn sftp_zip(state: State<'_, AppState>, session_id: String, src: String, dest: String) -> Result<String, String> {
    conn_for(&state, &session_id)?.exec_zip(&src, &dest).await
}

#[tauri::command]
async fn sftp_unzip(state: State<'_, AppState>, session_id: String, src: String, dest: String) -> Result<String, String> {
    conn_for(&state, &session_id)?.exec_unzip(&src, &dest).await
}

#[tauri::command]
async fn check_path_exists(state: State<'_, AppState>, session_id: Option<String>, mode: String, path: String) -> Result<bool, String> {
    if mode == "local" {
        return Ok(std::path::Path::new(&path).exists());
    }
    match session_id.and_then(|sid| state.get_conn(&sid)) {
        Some(conn) => Ok(conn.sftp_exists(&path).await),
        None => Ok(false),
    }
}

/* =========================
   LOCAL FILE COMMANDS
   ========================= */

#[tauri::command(async)]
fn local_read_file(path: String) -> Result<tauri::ipc::Response, String> {
    local_ops::read_capped(&path, ssh_client::MAX_EDIT_BYTES).map(tauri::ipc::Response::new)
}

#[tauri::command(async)]
fn local_write_file(path: String, content: Vec<u8>) -> Result<(), String> {
    local_ops::write_atomic(&path, &content)
}

#[tauri::command(async)]
fn local_list_files(path: String) -> Result<Vec<ssh_client::FileNode>, String> {
    use std::fs;

    if path.is_empty() {
        if cfg!(target_os = "windows") {
            let disks = Disks::new_with_refreshed_list();
            let mut entries = Vec::new();
            for disk in &disks {
                let mount = disk.mount_point().to_string_lossy().to_string();
                entries.push(ssh_client::FileNode {
                    name: mount.clone(),
                    path: mount,
                    is_dir: true,
                    size: disk.available_space(),
                });
            }
            return Ok(entries);
        }
    }

    let dir_path = if path.is_empty() {
        if cfg!(target_os = "windows") {
            std::path::PathBuf::from("C:\\")
        } else {
            std::path::PathBuf::from("/")
        }
    } else {
        std::path::PathBuf::from(path)
    };

    let mut entries = Vec::new();
    let read_dir = fs::read_dir(&dir_path).map_err(|e| e.to_string())?;

    for entry in read_dir {
        let entry = entry.map_err(|e| e.to_string())?;
        let metadata = entry.metadata().map_err(|e| e.to_string())?;
        let file_name = entry.file_name().to_string_lossy().to_string();

        entries.push(ssh_client::FileNode {
            name: file_name,
            path: entry.path().to_string_lossy().to_string(),
            is_dir: metadata.is_dir(),
            size: metadata.len(),
        });
    }

    entries.sort_by(|a, b| {
        if a.is_dir == b.is_dir {
            a.name.to_lowercase().cmp(&b.name.to_lowercase())
        } else if a.is_dir {
            std::cmp::Ordering::Less
        } else {
            std::cmp::Ordering::Greater
        }
    });

    Ok(entries)
}

#[tauri::command(async)]
fn local_create_dir(path: String) -> Result<(), String> {
    std::fs::create_dir_all(path).map_err(|e| e.to_string())
}

#[tauri::command(async)]
fn local_create_file(path: String) -> Result<(), String> {
    std::fs::File::create(path).map_err(|e| e.to_string()).map(|_| ())
}

#[tauri::command(async)]
fn local_delete(path: String, is_dir: bool) -> Result<(), String> {
    if is_dir {
        std::fs::remove_dir_all(&path).map_err(|e| e.to_string())
    } else {
        std::fs::remove_file(&path).map_err(|e| e.to_string())
    }
}

#[tauri::command(async)]
fn local_rename(old_path: String, new_path: String) -> Result<(), String> {
    std::fs::rename(old_path, new_path).map_err(|e| e.to_string())
}

#[tauri::command]
async fn local_zip(src: String, dest: String) -> Result<(), String> {
    local_ops::create_zip(&src, &dest)
}

#[tauri::command]
async fn local_unzip(src: String, dest: String) -> Result<(), String> {
    local_ops::extract_zip(&src, &dest)
}

/* =========================
   AI CHAT COMMANDS
   ========================= */

#[derive(Serialize, Deserialize, Debug, Clone)]
struct ChatMessage {
    role: String,
    content: String,
}

#[tauri::command]
async fn query_ai_chat(app: AppHandle, messages: Vec<ChatMessage>) -> Result<String, String> {
    let config = AiConfigManager::new(&app).load();
    if !config.enabled {
        return Err("AI features are disabled. Configure an AI endpoint in Settings.".into());
    }

    let msgs: Vec<ai_provider::ProviderMessage> = messages.into_iter()
        .map(|m| ai_provider::ProviderMessage { role: m.role, content: m.content })
        .collect();

    ai_provider::query_chat(&config, msgs).await
}

#[tauri::command]
async fn stream_ai_chat(app: AppHandle, messages: Vec<ChatMessage>, stream_id: Option<String>) -> Result<(), String> {
    let config = AiConfigManager::new(&app).load();
    if !config.enabled {
        return Err("AI features are disabled. Configure an AI endpoint in Settings.".into());
    }

    let msgs: Vec<ai_provider::ProviderMessage> = messages.into_iter()
        .map(|m| ai_provider::ProviderMessage { role: m.role, content: m.content })
        .collect();

    ai_provider::stream_chat(&app, stream_id.as_deref(), &config, msgs).await
}

/* =========================
   AI CONFIG COMMANDS
   ========================= */

#[tauri::command(async)]
fn load_ai_config(app: AppHandle) -> AiConfig {
    AiConfigManager::new(&app).load()
}

#[tauri::command]
fn save_ai_config(app: AppHandle, config: AiConfig) -> Result<(), String> {
    AiConfigManager::new(&app).save(&config)
}

#[tauri::command]
async fn test_ai_connection(app: AppHandle) -> Result<String, String> {
    let config = AiConfigManager::new(&app).load();
    let result = ai_provider::test_connection(&config).await?;
    serde_json::to_string(&result).map_err(|e| e.to_string())
}

/* =========================
   LOCAL STATS (cached System)
   ========================= */

#[derive(Serialize)]
struct CpuInfo {
    name: String,
    usage: f32,
}

#[derive(Serialize)]
struct DiskInfo {
    name: String,
    mount: String,
    total: u64,
    available: u64,
    usage_pct: f32,
}

#[derive(Serialize)]
struct LocalStats {
    os: String,
    uptime: u64,
    cpus: Vec<CpuInfo>,
    memory_total: u64,
    memory_used: u64,
    memory_pct: f32,
    disks: Vec<DiskInfo>,
}

#[tauri::command]
async fn get_local_stats(state: State<'_, AppState>) -> Result<LocalStats, String> {
    tokio::task::block_in_place(|| -> Result<LocalStats, String> {
    let mut sys = state.system.lock().unwrap_or_else(|p: std::sync::PoisonError<_>| p.into_inner());
    // Only refresh what the dashboard needs — refresh_all() scans every process
    // which is extremely slow on Windows (WMI/perf counters)
    sys.refresh_cpu_usage();
    sys.refresh_memory();

    let cpus: Vec<CpuInfo> = sys.cpus().iter().map(|cpu| {
        CpuInfo {
            name: cpu.name().to_string(),
            usage: cpu.cpu_usage(),
        }
    }).collect();

    let memory_total = sys.total_memory();
    let memory_used = sys.used_memory();
    let memory_pct = if memory_total > 0 {
        (memory_used as f32 / memory_total as f32) * 100.0
    } else {
        0.0
    };

    let disks_info = Disks::new_with_refreshed_list();
    let disks: Vec<DiskInfo> = disks_info.iter().map(|disk| {
        let total = disk.total_space();
        let available = disk.available_space();
        let used = total - available;
        DiskInfo {
            name: disk.name().to_string_lossy().to_string(),
            mount: disk.mount_point().to_string_lossy().to_string(),
            total,
            available,
            usage_pct: if total > 0 { (used as f32 / total as f32) * 100.0 } else { 0.0 },
        }
    }).collect();

    Ok(LocalStats {
        os: System::name().unwrap_or_else(|| "Unknown".into()),
        uptime: System::uptime(),
        cpus,
        memory_total,
        memory_used,
        memory_pct,
        disks,
    })
    }) // block_in_place
}

/* =========================
   SNIPPETS PERSISTENCE
   ========================= */

#[tauri::command(async)]
fn load_snippets(app: AppHandle) -> Result<String, String> {
    let config_dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    let snippets_path = config_dir.join("snippets.json");
    if snippets_path.exists() {
        std::fs::read_to_string(snippets_path).map_err(|e| e.to_string())
    } else {
        Ok("[]".to_string())
    }
}

#[tauri::command]
fn save_snippets(app: AppHandle, content: String) -> Result<(), String> {
    let config_dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&config_dir).map_err(|e| e.to_string())?;
    let snippets_path = config_dir.join("snippets.json");
    std::fs::write(snippets_path, content).map_err(|e| e.to_string())
}

/* =========================
   SECRETS VAULT COMMANDS
   ========================= */

#[tauri::command(async)]
fn vault_load_items(app: AppHandle) -> Result<Vec<vault::VaultItem>, String> {
    let mgr = vault::VaultManager::new(&app);
    mgr.load_items()
}

#[tauri::command]
fn vault_save_item(app: AppHandle, item: vault::VaultItem) -> Result<vault::VaultItem, String> {
    let mgr = vault::VaultManager::new(&app);
    mgr.save_item(item)
}

#[tauri::command]
fn vault_delete_item(app: AppHandle, id: String) -> Result<(), String> {
    let mgr = vault::VaultManager::new(&app);
    mgr.delete_item(&id)
}

#[tauri::command]
fn vault_touch_item(app: AppHandle, id: String) -> Result<(), String> {
    let mgr = vault::VaultManager::new(&app);
    mgr.touch_item(&id)
}

#[tauri::command(async)]
fn vault_export_backup(app: AppHandle) -> Result<String, String> {
    let mgr = vault::VaultManager::new(&app);
    mgr.export_backup()
}

#[tauri::command]
fn vault_import_backup(app: AppHandle, json_data: String) -> Result<usize, String> {
    let mgr = vault::VaultManager::new(&app);
    mgr.import_backup(&json_data)
}

/* =========================
   SSH CONFIG IMPORT COMMANDS
   ========================= */

#[tauri::command(async)]
fn detect_ssh_config_path() -> ssh_config::DetectResult {
    ssh_config::resolver::detect_ssh_config()
}

#[tauri::command(async)]
fn parse_ssh_config(path: String) -> Result<Vec<ssh_config::parser::SshConfigEntry>, String> {
    let mut seen = Vec::new();
    let entries = ssh_config::parser::parse_ssh_config(std::path::Path::new(&path), &mut seen)?;
    
    // Filter out pure wildcard entries if that's all we have, or if we want to check for WG
    if entries.iter().all(|e| e.is_wildcard && e.hostname.is_none()) {
        if let Ok(Some(wg)) = ssh_config::wireguard::parse_wireguard_config(std::path::Path::new(&path)) {
            let mut wg_entry = ssh_config::parser::SshConfigEntry::default();
            wg_entry.host_patterns = vec![format!("WireGuard: {}", wg.endpoint)];
            // Extract IP/Host from endpoint (host:port)
            wg_entry.hostname = Some(wg.endpoint.split(':').next().unwrap_or(&wg.endpoint).to_string());
            wg_entry.is_wireguard = true;
            wg_entry.wg_config = Some(wg);
            return Ok(vec![wg_entry]);
        }
    }
    
    Ok(entries)
}

#[tauri::command]
fn import_ssh_profiles(app: AppHandle, entries: Vec<ssh_config::parser::SshConfigEntry>) -> Result<ssh_config::ImportResult, String> {
    let mgr = ProfileManager::new(&app);
    let mut existing_profiles = mgr.load()?;
    let mut imported = 0;
    let mut skipped = 0;
    let errors = Vec::new();

    for entry in entries {
        let new_profiles = ssh_config::mapper::map_entry_to_profile(&entry);
        for p in new_profiles {
            // Check for duplicates by IP and User
            if existing_profiles.iter().any(|ep| ep.ip == p.ip && ep.user == p.user) {
                skipped += 1;
                continue;
            }
            existing_profiles.push(p);
            imported += 1;
        }
    }

    mgr.save(existing_profiles)?;
    Ok(ssh_config::ImportResult {
        imported,
        skipped,
        errors,
    })
}

/* =========================
   OS-SPECIFIC COMMANDS (Milestone 3)
   ========================= */

/// `os_support`'s probes take a synchronous "run this command" callback. This
/// is that callback over a connection: it runs each command to completion on
/// the runtime. Only call it from inside `tokio::task::block_in_place`.
fn blocking_exec(conn: &RusshExecConn) -> impl Fn(&str) -> Result<String, String> + '_ {
    let rt = tokio::runtime::Handle::current();
    move |cmd| rt.block_on(conn.exec_command(cmd))
}

#[tauri::command]
async fn get_system_metadata(state: State<'_, AppState>, session_id: String) -> Result<serde_json::Value, String> {
    let conn = conn_for(&state, &session_id)?;
    tokio::task::block_in_place(|| {
        // Detect package manager
        let manager = os_support::detect_package_manager(blocking_exec(&conn));
        let manager_name = manager.as_ref().map(|m| m.name().to_string()).unwrap_or_else(|| "Unknown".to_string());
        let has_manager = manager.is_some();

        Ok(serde_json::json!({
            "manager": manager_name,
            "has_manager": has_manager,
            "needs_root": manager.as_ref().is_some_and(|m| m.needs_root()),
        }))
    })
}

#[tauri::command]
async fn get_package_updates(state: State<'_, AppState>, session_id: String) -> Result<Vec<os_support::PackageInfo>, String> {
    let conn = conn_for(&state, &session_id)?;
    let manager = tokio::task::block_in_place(|| os_support::detect_package_manager(blocking_exec(&conn)))
        .ok_or_else(|| "No supported package manager detected on this host".to_string())?;

    // 1. Refresh. It only re-reads package indexes, so it is not confirmed.
    if manager.needs_root() {
        conn.exec_command_sudo_read(manager.update_cmd()).await?;
    } else {
        conn.exec_command(manager.update_cmd()).await?;
    }

    // 2. List
    let output = conn.exec_command(manager.list_upgradable_cmd()).await?;

    // 3. Parse
    Ok(manager.parse_upgradable(&output))
}

#[tauri::command]
async fn perform_package_upgrade(state: State<'_, AppState>, session_id: String) -> Result<String, String> {
    let conn = conn_for(&state, &session_id)?;
    let manager = tokio::task::block_in_place(|| os_support::detect_package_manager(blocking_exec(&conn)))
        .ok_or_else(|| "No supported package manager detected on this host".to_string())?;

    if manager.needs_root() {
        let label = format!("Upgrade all packages with {}", manager.name());
        conn.exec_command_sudo_as(manager.upgrade_cmd(), &label).await
    } else {
        conn.exec_command(manager.upgrade_cmd()).await
    }
}

/// Processes on the host, parsed per OS (see `os_support::processes`).
#[tauri::command]
async fn list_processes(state: State<'_, AppState>, session_id: String) -> Result<Vec<os_support::processes::ProcessEntry>, String> {
    let conn = conn_for(&state, &session_id)?;
    let out = conn.exec_command_auto_read(&os_support::processes::list_cmd(conn.remote_os)).await?;
    Ok(os_support::processes::parse(conn.remote_os, &out))
}

/// Force-kill one process, after the user confirms. The PID is a `u32`, so
/// nothing user-typed reaches the remote shell.
#[tauri::command]
async fn kill_process(state: State<'_, AppState>, session_id: String, pid: u32) -> Result<(), String> {
    let conn = conn_for(&state, &session_id)?;
    conn.exec_command_confirmed(&os_support::processes::kill_cmd(conn.remote_os, pid), &format!("Force-kill process {pid}"))
        .await?;
    Ok(())
}

/// Listening TCP ports. Elevated first so root-owned sockets show their PID
/// (needed for Close Port); falls back to an unprivileged scan when sudo is
/// unavailable, in which case other users' process names are missing.
#[tauri::command]
async fn list_listening_ports(state: State<'_, AppState>, session_id: String) -> Result<Vec<os_support::ports::PortEntry>, String> {
    let conn = conn_for(&state, &session_id)?;
    let cmd = os_support::ports::list_cmd(conn.remote_os);
    let out = match conn.exec_command_sudo_read(&cmd).await {
        Ok(out) => out,
        Err(_) => conn.exec_command(&cmd).await?,
    };
    Ok(os_support::ports::parse(conn.remote_os, &out))
}

#[tauri::command]
async fn get_standard_metrics(state: State<'_, AppState>, session_id: String) -> Result<os_support::SystemMetrics, String> {
    let conn = conn_for(&state, &session_id)?;
    let monitor = os_support::get_monitor(conn.remote_os);
    let output = conn.exec_command(&monitor.gather_stats_cmd()).await?;
    monitor.parse_stats(&output)
}

/* =========================
   FIREWALL (ufw / firewalld)
   ========================= */

use os_support::firewall::{self, Backend, FirewallInfo, FirewallStatus};

/// Which firewall the host runs, and what to offer to install when it has none.
#[tauri::command]
async fn firewall_detect(state: State<'_, AppState>, session_id: String) -> Result<FirewallInfo, String> {
    let conn = conn_for(&state, &session_id)?;
    if conn.remote_os != ssh_client::RemoteOs::Linux {
        return Ok(FirewallInfo { backend: None, install_package: None });
    }
    let out = conn.exec_command(&firewall::detect_cmd()).await.unwrap_or_default();
    let backend = firewall::choose_backend(&out);
    let install_package = if backend.is_none() {
        tokio::task::block_in_place(|| os_support::detect_package_manager(blocking_exec(&conn)))
            .and_then(|m| firewall::install_package(m.name()))
            .map(str::to_string)
    } else {
        None
    };
    Ok(FirewallInfo { backend, install_package })
}

// Every firewall operation needs root, so all of these take the always-elevate
// path: `sudo -n`, then the profile's stored sudo password.

#[tauri::command]
async fn firewall_status(state: State<'_, AppState>, session_id: String, backend: Backend) -> Result<FirewallStatus, String> {
    let out = conn_for(&state, &session_id)?.exec_command_sudo_read(&backend.status_cmd()).await?;
    backend.parse_status(&out)
}

#[tauri::command]
async fn firewall_toggle(state: State<'_, AppState>, session_id: String, backend: Backend, enable: bool) -> Result<(), String> {
    let label = if enable {
        "Enable the firewall. Without a rule that allows SSH this WILL lock you out."
    } else {
        "Disable the firewall. This may expose every port."
    };
    conn_for(&state, &session_id)?.exec_command_sudo_as(&backend.toggle_cmd(enable), label).await?;
    Ok(())
}

#[tauri::command]
async fn firewall_add_rule(state: State<'_, AppState>, session_id: String, backend: Backend, action: String, target: String, proto: String) -> Result<(), String> {
    let cmd = backend.add_rule_cmd(&action, &target, &proto)?;
    let label = format!("Add a firewall rule: {action} {target} ({proto})");
    conn_for(&state, &session_id)?.exec_command_sudo_as(&cmd, &label).await?;
    Ok(())
}

#[tauri::command]
async fn firewall_delete_rule(state: State<'_, AppState>, session_id: String, backend: Backend, id: String) -> Result<(), String> {
    let cmd = backend.delete_rule_cmd(&id)?;
    conn_for(&state, &session_id)?.exec_command_sudo_as(&cmd, "Delete a firewall rule").await?;
    Ok(())
}

/// Install the distro's default firewall with the host's own package manager.
#[tauri::command]
async fn firewall_install(state: State<'_, AppState>, session_id: String) -> Result<String, String> {
    let conn = conn_for(&state, &session_id)?;
    let (pkg, cmd) = tokio::task::block_in_place(|| {
        let manager = os_support::detect_package_manager(blocking_exec(&conn))
            .ok_or_else(|| "No supported package manager detected on this host".to_string())?;
        let pkg = firewall::install_package(manager.name())
            .ok_or_else(|| format!("No supported firewall package for {}", manager.name()))?;
        Ok::<_, String>((pkg, manager.install_cmd(pkg)))
    })?;
    let script = format!("sh -c {}", ssh_client::shell_escape(&cmd));
    conn.exec_command_sudo_as(&script, &format!("Install {pkg}")).await?;
    Ok(pkg.to_string())
}

/* =========================
   SERVICES (systemd / launchd / Windows SCM)
   ========================= */

use os_support::docker;
use os_support::services::{self, InitSystem, ServiceAction, ServiceEntry, ServiceField, ServicesInfo};

/// The init system a host's OS implies; on Linux only systemd is managed, and
/// `services_detect` has already said whether it is running.
fn init_system_for(os: ssh_client::RemoteOs) -> InitSystem {
    match os {
        ssh_client::RemoteOs::Linux => InitSystem::Systemd,
        ssh_client::RemoteOs::Darwin => InitSystem::Launchd,
        ssh_client::RemoteOs::Windows => InitSystem::Windows,
    }
}

#[tauri::command]
async fn services_detect(state: State<'_, AppState>, session_id: String) -> Result<ServicesInfo, String> {
    let conn = conn_for(&state, &session_id)?;
    let probe = if conn.remote_os == ssh_client::RemoteOs::Linux {
        conn.exec_command(&services::detect_cmd()).await.unwrap_or_default()
    } else {
        String::new()
    };
    Ok(services::detect(conn.remote_os, &probe))
}

/// Every service with its state and boot setting. systemd and the Windows SCM
/// list for any user; launchd's system domain is root's.
#[tauri::command]
async fn services_list(state: State<'_, AppState>, session_id: String, init: InitSystem) -> Result<Vec<ServiceEntry>, String> {
    let conn = conn_for(&state, &session_id)?;
    let cmd = services::list_cmd(init);
    let out = match init {
        InitSystem::Launchd => conn.exec_command_sudo_read(&cmd).await?,
        _ => conn.exec_command(&cmd).await?,
    };
    Ok(services::parse_list(init, &out))
}

/// Start, stop, restart, enable or disable one service. Always as root, so
/// the sudo gate confirms it first, in words (with a warning for sshd).
#[tauri::command]
async fn service_action(
    state: State<'_, AppState>,
    session_id: String,
    init: InitSystem,
    name: String,
    action: ServiceAction,
) -> Result<(), String> {
    let cmd = services::action_cmd(init, &name, action)?;
    let label = services::action_label(&name, action);
    conn_for(&state, &session_id)?.exec_command_sudo_as(&cmd, &label).await?;
    Ok(())
}

#[tauri::command]
async fn service_detail(state: State<'_, AppState>, session_id: String, init: InitSystem, name: String) -> Result<Vec<ServiceField>, String> {
    let conn = conn_for(&state, &session_id)?;
    let cmd = services::detail_cmd(init, &name)?;
    let out = match init {
        InitSystem::Launchd => conn.exec_command_sudo_read(&cmd).await?,
        _ => conn.exec_command(&cmd).await?,
    };
    Ok(services::parse_detail(init, &out))
}

/// The service's recent log. Elevated first: another user's journal is
/// root's to read. Without sudo it shows what the login user may see.
#[tauri::command]
async fn service_logs(state: State<'_, AppState>, session_id: String, init: InitSystem, name: String, lines: u32) -> Result<String, String> {
    let conn = conn_for(&state, &session_id)?;
    let cmd = services::logs_cmd(init, &name, lines)?;
    match conn.exec_command_sudo_read(&cmd).await {
        Ok(out) => Ok(out),
        Err(_) => conn.exec_command(&cmd).await,
    }
}

/* =========================
   DOCKER (stats, inspect, Compose stacks)
   ========================= */

/// Whether this login has to go through sudo to reach the docker socket.
async fn docker_needs_sudo(conn: &RusshExecConn) -> bool {
    match conn.exec_command_full("docker ps -q").await {
        Ok(out) => out.code != 0 && ssh_client::looks_like_permission_failure(&out),
        Err(_) => true,
    }
}

/// One CPU/memory sample of every running container.
#[tauri::command]
async fn docker_stats(state: State<'_, AppState>, session_id: String) -> Result<Vec<docker::ContainerStats>, String> {
    let out = conn_for(&state, &session_id)?.exec_command_auto_read(&docker::stats_cmd()).await?;
    Ok(docker::parse_stats(&out))
}

#[tauri::command]
async fn docker_inspect(state: State<'_, AppState>, session_id: String, container: String) -> Result<serde_json::Value, String> {
    let cmd = docker::inspect_cmd(&container)?;
    let out = conn_for(&state, &session_id)?.exec_command_auto_read(&cmd).await?;
    docker::parse_inspect(&out)
}

/// Compose stacks: the projects Compose knows (running or stopped), plus
/// compose files on disk that were never brought up.
#[tauri::command]
async fn compose_list(state: State<'_, AppState>, session_id: String) -> Result<Vec<docker::ComposeStack>, String> {
    let conn = conn_for(&state, &session_id)?;
    let find_cmd = docker::compose_find_cmd();
    let (ls, found) = tokio::join!(
        conn.exec_command_auto_read(docker::COMPOSE_LS_CMD),
        conn.exec_command(&find_cmd),
    );
    // Compose v1 has no `ls`, which is fine. Sudo that could not finish is
    // not: every deployed stack would show as never brought up.
    let ls = match ls {
        Ok(out) => out,
        Err(e) if e.contains("SUDO_") => return Err(e),
        Err(_) => String::new(),
    };
    Ok(docker::merge_stacks(&ls, &found.unwrap_or_default()))
}

/// Up, down, restart, stop, pull or read the logs of one stack. Down and stop
/// take containers away whether or not root is involved, so they are always
/// confirmed; the rest only when they end up running through sudo.
#[tauri::command]
async fn compose_action(
    state: State<'_, AppState>,
    session_id: String,
    name: String,
    project: Option<String>,
    files: Vec<String>,
    action: docker::ComposeAction,
) -> Result<String, String> {
    let conn = conn_for(&state, &session_id)?;
    let cmd = docker::compose_cmd(project.as_deref(), &files, action)?;
    match action {
        docker::ComposeAction::Logs => conn.exec_command_auto_read(&cmd).await,
        docker::ComposeAction::Down => {
            let label = format!("Take down Compose stack {name}: its containers and networks are removed (volumes are kept)");
            conn.exec_command_confirmed(&cmd, &label).await
        }
        docker::ComposeAction::Stop => {
            conn.exec_command_confirmed(&cmd, &format!("Stop every container of Compose stack {name}")).await
        }
        docker::ComposeAction::Up => conn.exec_command_auto_as(&cmd, &format!("Bring up Compose stack {name}")).await,
        docker::ComposeAction::Restart => conn.exec_command_auto_as(&cmd, &format!("Restart Compose stack {name}")).await,
        docker::ComposeAction::Pull => conn.exec_command_auto_as(&cmd, &format!("Pull the images of Compose stack {name}")).await,
    }
}

/* =========================
   LOG STREAMING COMMANDS
   ========================= */

#[tauri::command]
async fn start_log_stream(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: String,
    stream_id: String,
    log_path: String,
    ip: String,
    user: String,
    port: u16,
    password: Option<String>,
    private_key: Option<String>,
    proxy_jump: Option<String>,
    profile_id: Option<String>,
) -> Result<(), String> {
    // Determine OS and root-ness from the existing session if possible. On a
    // non-root Unix login most system logs (journalctl, /var/log/*) are only
    // readable by root, so we transparently elevate the stream command.
    let session_conn = state.get_conn(&session_id);
    let (remote_os, is_root) = session_conn
        .as_ref()
        .map(|c| (c.remote_os, c.is_root))
        .unwrap_or((ssh_client::RemoteOs::Linux, false));

    let command = if log_path == "__journalctl__" {
        match remote_os {
            ssh_client::RemoteOs::Darwin => "log stream --style syslog".to_string(),
            ssh_client::RemoteOs::Windows => "powershell -NoProfile -Command \"Get-WinEvent -LogName System -MaxEvents 50\"".to_string(),
            _ => "journalctl -f --no-pager 2>/dev/null || echo 'journalctl not available'".to_string(),
        }
    } else if let Some(unit) = log_path.strip_prefix("__unit__:") {
        services::follow_cmd(init_system_for(remote_os), unit)?
    } else if let Some(container) = log_path.strip_prefix("__docker__:") {
        docker::container_follow_cmd(container)?
    } else if let Some(project) = log_path.strip_prefix("__compose__:") {
        docker::compose_follow_cmd(project)?
    } else if let Some(spec) = log_path.strip_prefix("__pm2__:") {
        // `<user>|<process>`; an empty user is the login user's own PM2.
        let (user, name) = spec.split_once('|').unwrap_or(("", spec));
        os_support::deploy::control::pm2_follow_cmd(name, user)?
    } else if let Some(app) = log_path.strip_prefix("__deploy__:") {
        os_support::deploy::control::deploy_follow_cmd(app)?
    } else {
        match remote_os {
            ssh_client::RemoteOs::Windows => format!("powershell -NoProfile -Command \"Get-Content -Path {} -Wait -Tail 20\"", ssh_client::ps_escape(&log_path)),
            _ => format!("tail -f {} 2>/dev/null || echo 'Cannot stream'", log_path),
        }
    };

    // Elevate log streaming on a non-root Unix login. Windows has no sudo
    // model, so never elevate there.
    let mut elevate = !is_root && remote_os != ssh_client::RemoteOs::Windows;
    // The login user's own PM2 and deploy logs must stay theirs: elevating
    // would ask for a password and talk to root's PM2 instead.
    if log_path.starts_with("__deploy__:") || log_path.starts_with("__pm2__:|") {
        elevate = false;
    }
    let docker_stream = log_path.starts_with("__docker__:") || log_path.starts_with("__compose__:");

    // A caller that names no host streams from the session's own.
    let (conn, sudo_pw) = if ip.is_empty() && profile_id.is_none() {
        (session_conn.ok_or("No exec session found")?, None)
    } else {
        // When streaming from a saved profile, resolve credentials server-side
        // — profile connections never expose the keyring password to the UI,
        // so a password/private_key passed in from the frontend for a profile
        // session is always empty and would fail auth.
        let (dial, sudo_pw) = tokio::task::block_in_place(|| -> Result<(SessionDial, Option<String>), String> {
            let (ip, user, port, password, private_key, proxy_jump, wg_mode, sudo_pw) = if let Some(pid) = &profile_id {
                let mgr = ProfileManager::new(&app);
                let profiles = mgr.load()?;
                let profile = profiles.iter().find(|p| &p.id == pid).cloned()
                    .ok_or_else(|| "Profile not found".to_string())?;
                let key_user = format!("profile:{}", profile.id);
                let pw = profile_manager::get_password("servera", &key_user).ok();
                let sudo_pw = profile_manager::get_password("servera-sudo", &key_user).ok();
                (profile.ip, profile.user, profile.port, pw, profile.private_key_path, profile.proxy_jump, profile.wg_mode, sudo_pw)
            } else {
                (ip, user, port, password, private_key, proxy_jump, None, None)
            };

            let (dial_ip, dial_port, dial_jump) = wireguard::resolve_first_hop(
                &app, &state.wireguard, &ip, port, proxy_jump.as_deref(), wg_mode.as_deref(),
            )?;
            let dial = SessionDial {
                ip: dial_ip,
                port: dial_port,
                user,
                password,
                private_key,
                jump: dial_jump,
                remote_os: None,
                sudo_password: None,
                profile_id: None,
            };
            Ok((dial, sudo_pw))
        })?;

        // The stream rides the session's connection when that is to the host
        // asked for, and a connection of its own otherwise.
        let conn = match session_conn.filter(|c| c.dial_matches(&dial.ip, dial.port, &dial.user)) {
            Some(c) => c,
            None => {
                let target = DialTarget {
                    ip: &dial.ip,
                    port: dial.port,
                    user: &dial.user,
                    password: dial.password.as_deref(),
                    private_key: dial.private_key.as_deref(),
                    proxy_jump: dial.jump.as_deref(),
                };
                RusshExecConn::dial(&target, &app, &session_id, Some(remote_os), false).await?
            }
        };
        (conn, sudo_pw)
    };

    // Docker needs root only when the login user is outside the `docker`
    // group. Elevating regardless would ask sudo of someone who needs none of
    // it, and fail outright where sudo wants a password nobody stored.
    if elevate && docker_stream {
        elevate = docker_needs_sudo(&conn).await;
    }

    // Drop the registry entry once the stream ends. A stream that ends on its
    // own — rotated file, removed path, a container that exits — only flips a
    // flag in the UI, which never calls stop_log_stream for it.
    //
    // A short-lived command can end before its handle is registered below, when
    // there is nothing yet to remove. `ended` lets the registering side see that
    // and drop the entry it just made, instead of leaving a dead one behind.
    let ended = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cleanup_app = app.clone();
    let cleanup_id = stream_id.clone();
    let cleanup_ended = ended.clone();
    let stream = conn
        .open_log_stream(app, stream_id.clone(), &command, elevate, sudo_pw.as_deref(), move || {
            cleanup_ended.store(true, std::sync::atomic::Ordering::SeqCst);
            let state = cleanup_app.state::<AppState>();
            let mut streams = state.log_streams.lock().unwrap_or_else(|p| p.into_inner());
            streams.remove(&cleanup_id);
        })
        .await?;

    let mut streams = state.log_streams.lock().unwrap_or_else(|p| p.into_inner());
    streams.insert(stream_id.clone(), stream);
    if ended.load(std::sync::atomic::Ordering::SeqCst) {
        streams.remove(&stream_id);
    }
    Ok(())
}

#[tauri::command]
fn stop_log_stream(state: State<'_, AppState>, stream_id: String) {
    // Dropping the handle ends the stream's task, which closes its channel.
    state.log_streams.lock().unwrap_or_else(|p| p.into_inner()).remove(&stream_id);
}

/* =========================
   TUNNEL COMMANDS
   ========================= */

#[derive(Serialize, Clone)]
struct TunnelInfo {
    id: String,
    tunnel_type: String,
    local_port: u16,
    remote_host: String,
    remote_port: u16,
}

impl TunnelInfo {
    fn of(id: &str, t: &russh_tunnel::RusshTunnel) -> Self {
        Self {
            id: id.to_string(),
            tunnel_type: t.tunnel_type.clone(),
            local_port: t.local_port,
            remote_host: t.remote_host.clone(),
            remote_port: t.remote_port,
        }
    }
}

#[tauri::command]
async fn create_tunnel(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: String,
    tunnel_id: String,
    tunnel_type: String,
    local_port: u16,
    remote_host: Option<String>,
    remote_port: Option<u16>,
    ip: String,
    user: String,
    port: u16,
    password: Option<String>,
    private_key: Option<String>,
    proxy_jump: Option<String>,
    profile_id: Option<String>,
) -> Result<TunnelInfo, String> {
    let dial = tokio::task::block_in_place(|| -> Result<SessionDial, String> {
        // When opening a tunnel for a saved profile, resolve credentials
        // server-side rather than trusting whatever the frontend has in
        // memory — profile connections never expose the keyring password
        // to the UI, so a password passed in for a profile session is
        // always empty and would fail auth.
        let (ip, user, port, password, private_key, proxy_jump, wg_mode) = if let Some(pid) = &profile_id {
            let mgr = ProfileManager::new(&app);
            let profiles = mgr.load()?;
            let profile = profiles.iter().find(|p| &p.id == pid).cloned()
                .ok_or_else(|| "Profile not found".to_string())?;
            let key_user = format!("profile:{}", profile.id);
            let pw = profile_manager::get_password("servera", &key_user).ok();
            (profile.ip, profile.user, profile.port, pw, profile.private_key_path, profile.proxy_jump, profile.wg_mode)
        } else {
            (ip, user, port, password, private_key, proxy_jump, None)
        };

        let (dial_ip, dial_port, dial_jump) = wireguard::resolve_first_hop(
            &app, &state.wireguard, &ip, port, proxy_jump.as_deref(), wg_mode.as_deref(),
        )?;
        Ok(SessionDial {
            ip: dial_ip,
            port: dial_port,
            user,
            password,
            private_key,
            jump: dial_jump,
            remote_os: None,
            sudo_password: None,
            profile_id: None,
        })
    })?;

    // A tunnel is more channels on a connection. If this session already has
    // one to the target, use it; `dial_matches` guards against reusing it for
    // a different host, since `session_id` alone doesn't guarantee the
    // caller's ip/user/port agree with what that connection dialed. Otherwise
    // (a saved gateway tunnel has no session of its own) dial one for the
    // tunnel, which the tunnel then keeps alive.
    let conn = match state.get_conn(&session_id).filter(|c| c.dial_matches(&dial.ip, dial.port, &dial.user)) {
        Some(conn) => conn,
        None => {
            let target = DialTarget {
                ip: &dial.ip,
                port: dial.port,
                user: &dial.user,
                password: dial.password.as_deref(),
                private_key: dial.private_key.as_deref(),
                proxy_jump: dial.jump.as_deref(),
            };
            RusshExecConn::dial(&target, &app, &session_id, None, false).await?
        }
    };

    let (handle, remote_forwards, owner) = conn.tunnel_handle();
    let started = match tunnel_type.as_str() {
        "local" => {
            let rh = remote_host.as_deref().unwrap_or("127.0.0.1");
            let rp = remote_port.unwrap_or(80);
            russh_tunnel::start_local_forward(handle, local_port, rh, rp).await
        }
        "dynamic" => russh_tunnel::start_dynamic_forward(handle, local_port).await,
        "remote" => {
            let lh = remote_host.as_deref().unwrap_or("127.0.0.1");
            let lp = remote_port.unwrap_or(80);
            russh_tunnel::start_remote_forward(handle, remote_forwards, local_port, lh, lp).await
        }
        other => return Err(format!("Unknown tunnel type: {}", other)),
    };
    let mut tunnel = started.map_err(|e| e.to_string())?;
    tunnel.keep_alive(owner);

    let info = TunnelInfo::of(&tunnel_id, &tunnel);
    state.russh_tunnels.lock().unwrap_or_else(|p| p.into_inner()).insert(tunnel_id, tunnel);
    Ok(info)
}

#[tauri::command]
fn close_tunnel(state: State<'_, AppState>, tunnel_id: String) -> Result<(), String> {
    // Dropping the tunnel stops it — see RusshTunnel's Drop impl.
    match state.russh_tunnels.lock().unwrap_or_else(|p| p.into_inner()).remove(&tunnel_id) {
        Some(_) => Ok(()),
        None => Err("Tunnel not found".into()),
    }
}

#[tauri::command]
fn get_active_tunnels(state: State<'_, AppState>) -> Vec<TunnelInfo> {
    let tunnels = state.russh_tunnels.lock().unwrap_or_else(|p| p.into_inner());
    let mut infos: Vec<TunnelInfo> = tunnels.iter().map(|(id, t)| TunnelInfo::of(id, t)).collect();
    drop(tunnels);

    // The WireGuard gateway shows up as a synthetic tunnel; the id embeds the
    // endpoint host so profile-matching in the frontend works unchanged.
    if let Some(status) = wireguard::get_status(&state.wireguard) {
        let endpoint_host = status.endpoint.split(':').next().unwrap_or(&status.endpoint);
        let endpoint_port = status.endpoint.split(':').nth(1).and_then(|p| p.parse().ok()).unwrap_or(51820);
        infos.push(TunnelInfo {
            id: format!("wg-{}", endpoint_host),
            tunnel_type: "wireguard".to_string(),
            local_port: 0,
            remote_host: endpoint_host.to_string(),
            remote_port: endpoint_port,
        });
    }
    infos
}

#[tauri::command]
async fn stop_all_tunnels(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    // Dropping each value stops it — see RusshTunnel's Drop impl.
    state.russh_tunnels.lock().unwrap_or_else(|p| p.into_inner()).clear();
    wireguard::stop_gateway(&app, &state.wireguard);
    Ok(())
}

#[tauri::command(async)]
fn stop_wireguard_gateway(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    wireguard::stop_gateway(&app, &state.wireguard);
    Ok(())
}

#[tauri::command(async)]
fn get_wireguard_status(state: State<'_, AppState>) -> Option<wireguard::WgStatusPayload> {
    wireguard::get_status(&state.wireguard)
}

#[tauri::command]
async fn start_gateway_from_profile(
    app: AppHandle,
    state: State<'_, AppState>,
    profile_id: String
) -> Result<usize, String> {
    // 1. Stop all existing tunnels first (Solo Mode)
    let _ = stop_all_tunnels(app.clone(), state.clone()).await;

    let mgr = ProfileManager::new(&app);
    let profiles = mgr.load()?;
    let profile = profiles.iter().find(|p| p.id == profile_id).cloned()
        .ok_or_else(|| "Profile not found".to_string())?;

    let mut started = 0;

    // Handle WireGuard
    if let Some(wg) = profile.wg_config.clone() {
        let private_key = profile_manager::get_password("servera-wireguard", &profile.id)
            .ok()
            .or_else(|| wg.private_key.clone())
            .ok_or_else(|| "No WireGuard private key stored for this gateway — re-import the .conf file".to_string())?;
        let psk = profile_manager::get_password("servera-wireguard-psk", &profile.id).ok();

        let mut wg = wg;
        if psk.is_some() {
            wg.preshared_key = psk;
        }

        let payload = tokio::task::block_in_place(|| {
            wireguard::start_gateway(
                &app,
                &state.wireguard,
                Some(profile.id.clone()),
                &wg,
                &private_key,
                &profiles,
            )
        })?;
        return Ok(payload.forwards.len().max(1));
    }

    // Handle SSH Tunnels
    if let Some(tunnels) = profile.tunnels {
        // Try to get password from keyring if needed
        let key_user = format!("profile:{}", profile.id);
        let password = crate::profile_manager::get_password("servera", &key_user).ok();

        for fw in tunnels {
            let tunnel_id = format!("saved-{}-{}", fw.local_port, profile.ip);
            let tunnel_type = if fw.is_remote { "remote" } else { "local" };
            
            create_tunnel(
                app.clone(),
                state.clone(),
                "gateway-saved".to_string(),
                tunnel_id,
                tunnel_type.to_string(),
                fw.local_port,
                Some(fw.remote_host),
                Some(fw.remote_port),
                profile.ip.clone(),
                profile.user.clone(),
                profile.port,
                password.clone(),
                profile.private_key_path.clone(),
                profile.proxy_jump.clone(),
                Some(profile.id.clone())
            ).await?;
            started += 1;
        }
    }

    Ok(started)
}

#[tauri::command]
async fn start_tunnels_from_entry(
    app: AppHandle,
    state: State<'_, AppState>,
    entry: ssh_config::parser::SshConfigEntry
) -> Result<usize, String> {
    let mut started = 0;

    if entry.is_wireguard {
        if let Some(wg) = entry.wg_config {
            let private_key = wg.private_key.clone()
                .ok_or_else(|| "The WireGuard config has no PrivateKey".to_string())?;
            let seeds = ProfileManager::new(&app).load().unwrap_or_default();
            let payload = tokio::task::block_in_place(|| {
                wireguard::start_gateway(&app, &state.wireguard, None, &wg, &private_key, &seeds)
            })?;
            return Ok(payload.forwards.len().max(1));
        }
        return Ok(started);
    }

    let ip = entry.hostname.clone().ok_or("No hostname in entry")?;
    let user = entry.user.clone().unwrap_or_else(|| "root".to_string());
    let port = entry.port.unwrap_or(22);

    for fw in entry.local_forwards {
        create_tunnel(
            app.clone(), state.clone(), "gateway-import".to_string(),
            format!("auto-L-{}-{}", fw.local_port, ip), "local".to_string(),
            fw.local_port, Some(fw.remote_host), Some(fw.remote_port),
            ip.clone(), user.clone(), port, None, None, entry.proxy_jump.clone(), None
        ).await?;
        started += 1;
    }

    for fw in entry.remote_forwards {
        create_tunnel(
            app.clone(), state.clone(), "gateway-import".to_string(),
            format!("auto-R-{}-{}", fw.remote_port, ip), "remote".to_string(),
            fw.local_port, Some(fw.remote_host), Some(fw.remote_port),
            ip.clone(), user.clone(), port, None, None, entry.proxy_jump.clone(), None
        ).await?;
        started += 1;
    }

    Ok(started)
}

/* =========================
   VS CODE REMOTE COMMANDS
   ========================= */

#[tauri::command(async)]
fn check_vscode_cli() -> bool {
    vscode_remote::check_vscode_cli()
}

#[tauri::command(async)]
fn ensure_remote_ssh_extension() -> Result<bool, String> {
    vscode_remote::ensure_remote_ssh_extension()
}

#[tauri::command(async)]
fn ensure_ssh_config_host(app: AppHandle, profile_id: String) -> Result<String, String> {
    let mgr = ProfileManager::new(&app);
    let profiles = mgr.load()?;
    let profile = profiles
        .iter()
        .find(|p| p.id == profile_id)
        .ok_or_else(|| "Profile not found".to_string())?;
    vscode_remote::ensure_ssh_config_host(profile)
}

#[tauri::command(async)]
fn open_vscode_remote(alias: String, path: String) -> Result<(), String> {
    vscode_remote::open_vscode_remote(&alias, &path)
}

/* =========================
   FLEET ORCHESTRATION COMMANDS
   ========================= */

#[derive(Serialize, Clone)]
struct FleetResult {
    profile_id: String,
    profile_name: String,
    host: String,
    output: String,
    success: bool,
    duration_ms: u64,
}

/// Run `cmd` on one profile's host over a connection dialed just for it.
async fn fleet_run_one(app: AppHandle, profile: Profile, cmd: String) -> FleetResult {
    let start = std::time::Instant::now();
    let profile_name = if profile.name.is_empty() {
        format!("{}@{}", profile.user, profile.ip)
    } else {
        profile.name.clone()
    };
    let host = format!("{}@{}:{}", profile.user, profile.ip, profile.port);
    let failed = |output: String| FleetResult {
        profile_id: profile.id.clone(),
        profile_name: profile_name.clone(),
        host: host.clone(),
        output,
        success: false,
        duration_ms: start.elapsed().as_millis() as u64,
    };

    let key_user = format!("profile:{}", profile.id);
    let password = profile_manager::get_password("servera", &key_user).ok();

    let state = app.state::<AppState>();
    let (dial_ip, dial_port, dial_jump) = match tokio::task::block_in_place(|| {
        wireguard::resolve_first_hop(
            &app,
            &state.wireguard,
            &profile.ip,
            profile.port,
            profile.proxy_jump.as_deref(),
            profile.wg_mode.as_deref(),
        )
    }) {
        Ok(resolved) => resolved,
        Err(e) => return failed(format!("Connection failed: {}", e)),
    };

    let session_id = format!("fleet-{}", uuid::Uuid::new_v4());
    let target = DialTarget {
        ip: &dial_ip,
        port: dial_port,
        user: &profile.user,
        password: password.as_deref(),
        private_key: profile.private_key_path.as_deref(),
        proxy_jump: dial_jump.as_deref(),
    };
    let conn = match RusshExecConn::dial(&target, &app, &session_id, None, false).await {
        Ok(conn) => conn,
        Err(e) => return failed(format!("Connection failed: {}", e)),
    };

    // Report the real command outcome instead of a blanket success — a
    // command that failed on a host now shows red.
    let (output, success) = match conn.exec_command(&cmd).await {
        Ok(out) => (out, true),
        Err(e) => (e, false),
    };
    FleetResult {
        profile_id: profile.id.clone(),
        profile_name,
        host,
        output,
        success,
        duration_ms: start.elapsed().as_millis() as u64,
    }
}

#[tauri::command]
async fn fleet_run_command(
    app: AppHandle,
    profile_ids: Vec<String>,
    command: String,
) -> Result<Vec<FleetResult>, String> {
    let mgr = ProfileManager::new(&app);
    let profiles = mgr.load()?;

    let mut handles = Vec::new();

    for pid in profile_ids {
        let profile = profiles.iter().find(|p| p.id == pid).cloned();
        let cmd = command.clone();
        let app_clone = app.clone();

        handles.push(tokio::spawn(async move {
            match profile {
                Some(profile) => fleet_run_one(app_clone, profile, cmd).await,
                None => FleetResult {
                    profile_id: pid,
                    profile_name: "Unknown".into(),
                    host: "".into(),
                    output: "Profile not found".into(),
                    success: false,
                    duration_ms: 0,
                },
            }
        }));
    }

    let mut results = Vec::new();
    for handle in handles {
        match handle.await {
            Ok(r) => results.push(r),
            Err(e) => results.push(FleetResult {
                profile_id: "".into(),
                profile_name: "".into(),
                host: "".into(),
                output: format!("Task error: {}", e),
                success: false,
                duration_ms: 0,
            }),
        }
    }
    Ok(results)
}

/* =========================
   SHUTDOWN
   ========================= */

/// Everything that holds a resource on a remote host or on this machine, let go
/// of in order, when the app exits. The process ending closes the sockets
/// anyway, but abruptly: no SSH disconnect is sent, so a server learns of it
/// from a dropped TCP connection rather than a goodbye, and the managed
/// `AppState` is never dropped on this platform, so none of the `Drop`-based
/// cleanup (tunnel forwards, log streams, PTY channels) would run at all.
fn shutdown_all(app: &AppHandle) {
    let state = app.state::<AppState>();

    // Streams, tunnels and terminals first: dropping each is its stop signal.
    state.log_streams.lock().unwrap_or_else(|p| p.into_inner()).clear();
    state.russh_tunnels.lock().unwrap_or_else(|p| p.into_inner()).clear();
    state.russh_ptys.lock().unwrap_or_else(|p| p.into_inner()).clear();
    state.mfa_channels.lock().unwrap_or_else(|p| p.into_inner()).clear();
    state.host_key_channels.lock().unwrap_or_else(|p| p.into_inner()).clear();

    // Then the connections themselves, all at once and bounded: a host that has
    // stopped answering must not keep the window from closing. Done before the
    // WireGuard gateway goes, since a session may be riding on it.
    let conns: Vec<RusshExecConn> = state
        .conns
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .drain()
        .map(|(_, conn)| conn)
        .collect();
    if !conns.is_empty() {
        tauri::async_runtime::block_on(async move {
            let mut closing = tokio::task::JoinSet::new();
            for conn in conns {
                closing.spawn(async move { conn.disconnect().await });
            }
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), async {
                while closing.join_next().await.is_some() {}
            })
            .await;
        });
    }

    wireguard::stop_gateway(app, &state.wireguard);
}

/// Load the page again when its process has crashed. The app itself goes on
/// running then, with a dead page in its window and every connection still
/// open; the new page drops those as it starts (see main.jsx).
#[cfg(windows)]
fn reload_after_crash(webview: tauri::webview::PlatformWebview) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PROCESS_FAILED_KIND, COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
    };
    /// A page that crashes again this soon would only go on doing so.
    const AGAIN: std::time::Duration = std::time::Duration::from_secs(10);

    let mut last: Option<std::time::Instant> = None;
    let handler = webview2_com::ProcessFailedEventHandler::create(Box::new(move |page, args| {
        let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
        if let Some(args) = &args {
            unsafe { args.ProcessFailedKind(&mut kind)? };
        }
        let looping = last.is_some_and(|t| t.elapsed() < AGAIN);
        if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED && !looping {
            last = Some(std::time::Instant::now());
            if let Some(page) = page {
                unsafe { page.Reload()? };
            }
        }
        Ok(())
    }));
    // Without it the app is as it was before: nothing worth failing over.
    unsafe {
        if let Ok(page) = webview.controller().CoreWebView2() {
            let _ = page.add_ProcessFailed(&handler, &mut 0);
        }
    }
}

/* =========================
   MAIN
   ========================= */

fn main() {
    tauri::Builder::default()
        .manage(AppState::new())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            #[cfg(windows)]
            if let Some(window) = app.get_webview_window("main") {
                window.with_webview(reload_after_crash)?;
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            // SSH
            start_ssh_session,
            send_ssh_input,
            close_ssh_session,
            disconnect_all,
            resize_terminal,
            exec_ssh_command,
            exec_ssh_command_sudo,
            resolve_sudo_request,
            get_connection_latency,
            // Profiles
            save_profile,
            has_sudo_password,
            load_profiles,
            delete_profile,
            set_profile_default_path,
            connect_to_profile,
            // SFTP
            sftp_list,
            sftp_search,
            sftp_read,
            sftp_write,
            sftp_write_sudo,
            sftp_upload,
            sftp_upload_sudo,
            sftp_download,
            sftp_create_dir,
            sftp_create_file,
            sftp_delete,
            sftp_delete_sudo,
            sftp_rename,
            sftp_zip,
            sftp_unzip,
            get_remote_user_info,
            sftp_get_permissions,
            upgrade_remote_access,
            // Local
            local_list_files,
            local_read_file,
            local_write_file,
            local_create_dir,
            local_create_file,
            local_delete,
            local_rename,
            local_zip,
            local_unzip,
            check_path_exists,
            // AI
            query_ai_chat,
            stream_ai_chat,
            load_ai_config,
            save_ai_config,
            test_ai_connection,
            // Stats
            get_local_stats,
            // Snippets
            load_snippets,
            save_snippets,
            // SSH Config
            detect_ssh_config_path,
            parse_ssh_config,
            import_ssh_profiles,
            resolve_mfa_response,
            resolve_host_key_response,
            forget_known_host,
            // OS-Specific
            get_system_metadata,
            get_package_updates,
            perform_package_upgrade,
            get_standard_metrics,
            list_processes,
            kill_process,
            list_listening_ports,
            firewall_detect,
            firewall_status,
            firewall_toggle,
            firewall_add_rule,
            firewall_delete_rule,
            firewall_install,
            services_detect,
            services_list,
            service_action,
            service_detail,
            service_logs,
            docker_stats,
            docker_inspect,
            compose_list,
            compose_action,
            // Deployments
            deploy_commands::apps_scan,
            deploy_commands::app_control,
            deploy_commands::app_adopt,
            deploy_commands::app_update,
            deploy_commands::app_env_write,
            deploy_commands::app_remove,
            deploy_commands::deploy_preflight,
            deploy_commands::deploy_setup_server,
            deploy_commands::deploy_key,
            deploy_commands::deploy_analyze,
            deploy_commands::deploy_config,
            deploy_commands::deploy_start,
            deploy_commands::deploy_status,
            deploy_commands::deploy_rollback,
            deploy_commands::deploy_publish,
            deploy_commands::deploy_ssl,
            deploy_commands::deploy_mongo,
            deploy_commands::deploy_autodeploy,
            // Log Streaming
            start_log_stream,
            stop_log_stream,
            // Tunnels
            create_tunnel,
            close_tunnel,
            get_active_tunnels,
            stop_all_tunnels,
            start_tunnels_from_entry,
            start_gateway_from_profile,
            // WireGuard
            stop_wireguard_gateway,
            get_wireguard_status,
            // VS Code Remote
            check_vscode_cli,
            ensure_remote_ssh_extension,
            ensure_ssh_config_host,
            open_vscode_remote,
            // Fleet Orchestration
            fleet_run_command,
            // Secrets Vault
            vault_load_items,
            vault_save_item,
            vault_delete_item,
            vault_touch_item,
            vault_export_backup,
            vault_import_backup,
        ])
        .build(tauri::generate_context!())
        .expect("error while running tauri application")
        .run(|app_handle, event| {
            if let tauri::RunEvent::Exit = event {
                shutdown_all(app_handle);
            }
        });
}
