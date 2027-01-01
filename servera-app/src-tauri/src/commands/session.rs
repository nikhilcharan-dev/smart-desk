//! SSH sessions: dialing, terminal input and resize, commands, latency, teardown.

use tauri::{AppHandle, State};
use crate::ssh_client;
use crate::wireguard;
use crate::russh_client::{DialTarget, RusshExecConn};
use crate::state::{AppState, conn_for};

/// What a session is dialed with, once the profile has been looked up and the
/// WireGuard first-hop rewrite applied.
pub(crate) struct SessionDial {
    pub(crate) ip: String,
    pub(crate) port: u16,
    pub(crate) user: String,
    pub(crate) password: Option<String>,
    pub(crate) private_key: Option<String>,
    pub(crate) jump: Option<String>,
    /// Known from a previous connection (the profile remembers it); skips
    /// detection when present.
    pub(crate) remote_os: Option<ssh_client::RemoteOs>,
    pub(crate) sudo_password: Option<String>,
    /// Set for saved profiles, which can remember a typed sudo password.
    pub(crate) profile_id: Option<String>,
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
pub(crate) async fn open_session(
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

#[tauri::command]
pub(crate) async fn start_ssh_session(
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
pub(crate) fn send_ssh_input(state: State<'_, AppState>, session_id: String, input: String) -> Result<(), String> {
    let pty = state.get_russh_pty(&session_id).ok_or("No session found")?;
    pty.send_input(&input)
}

#[tauri::command]
pub(crate) fn close_ssh_session(state: State<'_, AppState>, session_id: String) {
    state.close_russh_pty(&session_id);
    state.close_conn(&session_id);
}

/// Full teardown for logout: drop every SSH session (main terminal *and* every
/// TermHub pane), every connection, every log stream and every tunnel, plus
/// any pending prompt channels. Closing only the main session left background
/// readers and forwards attached to the previous host, so output from the old
/// server kept arriving after connecting to a new one.
#[tauri::command]
pub(crate) fn disconnect_all(state: State<'_, AppState>) {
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
pub(crate) fn resize_terminal(state: State<'_, AppState>, session_id: String, cols: u32, rows: u32) -> Result<(), String> {
    if let Some(pty) = state.get_russh_pty(&session_id) {
        pty.resize(cols, rows)?;
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn exec_ssh_command(state: State<'_, AppState>, session_id: String, command: String, read_only: Option<bool>) -> Result<String, String> {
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
pub(crate) async fn exec_ssh_command_sudo(state: State<'_, AppState>, session_id: String, command: String, read_only: Option<bool>) -> Result<String, String> {
    let conn = conn_for(&state, &session_id)?;
    if read_only == Some(true) {
        conn.exec_command_sudo_read(&command).await
    } else {
        conn.exec_command_sudo(&command).await
    }
}

/// Round-trip SSH latency for a session: one real round trip on a dedicated
/// channel that nothing else touches. `None` when there is no connection or
/// the probe channel is busy, which the TopBar reads as "keep the last
/// reading".
#[tauri::command]
pub(crate) async fn get_connection_latency(state: State<'_, AppState>, session_id: String) -> Result<Option<u64>, String> {
    match state.get_conn(&session_id) {
        Some(conn) => conn.latency().await,
        None => Ok(None),
    }
}
