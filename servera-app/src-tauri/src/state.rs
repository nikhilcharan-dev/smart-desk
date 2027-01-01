//! What every command shares: the live sessions and the helpers that look them up.

use sysinfo::{CpuRefreshKind, MemoryRefreshKind, RefreshKind, System};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use crate::russh_client;
use crate::russh_tunnel;
use crate::sudo_gate;
use crate::wireguard;
use crate::russh_client::RusshExecConn;

pub(crate) type MfaSender = tokio::sync::oneshot::Sender<Vec<String>>;

pub(crate) type HostKeySender = tokio::sync::oneshot::Sender<bool>;

pub(crate) struct AppState {
    /// One SSH connection per session id. Everything the app does to a host —
    /// commands, SFTP, the latency probe, log streams, tunnels — is a channel
    /// on it, so cloning a value out and awaiting the clone never contends
    /// with anything else using the connection. See russh_client.rs.
    pub(crate) conns: Mutex<HashMap<String, RusshExecConn>>,
    /// The terminal of each session or split pane, keyed by the same ids as
    /// `conns` — except a split pane, which shares its host's existing
    /// connection and so has a PTY here and no entry there.
    pub(crate) russh_ptys: Mutex<HashMap<String, russh_client::RusshPtySession>>,
    pub(crate) mfa_channels: Mutex<HashMap<String, MfaSender>>,
    pub(crate) host_key_channels: Mutex<HashMap<String, HostKeySender>>,
    /// Open sudo dialogs by request id. See sudo_gate.rs.
    pub(crate) sudo_channels: Mutex<HashMap<String, tokio::sync::oneshot::Sender<sudo_gate::SudoAnswer>>>,
    // Session ids that trust an unknown host key on first sight instead of
    // prompting — set for saved-profile connections, where the user already
    // vouched for the host by saving it. Changed keys still hard-refuse.
    pub(crate) auto_trust_sessions: Mutex<HashSet<String>>,
    /// Dropping a value stops its stream.
    pub(crate) log_streams: Mutex<HashMap<String, russh_client::LogStream>>,
    /// Dropping a value stops its tunnel — see `RusshTunnel`'s `Drop` impl.
    pub(crate) russh_tunnels: Mutex<HashMap<String, russh_tunnel::RusshTunnel>>,
    pub(crate) wireguard: wireguard::GatewaySlot,
    pub(crate) system: Mutex<System>,
}

impl AppState {
    pub(crate) fn new() -> Self {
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
    pub(crate) fn get_conn(&self, id: &str) -> Option<RusshExecConn> {
        let guard = self.conns.lock().unwrap_or_else(|p| p.into_inner());
        guard.get(id).cloned()
    }

    pub(crate) fn set_conn(&self, id: &str, conn: RusshExecConn) {
        let mut guard = self.conns.lock().unwrap_or_else(|p| p.into_inner());
        guard.insert(id.to_string(), conn);
    }

    /// Dropping the stored value releases the connection once nothing else
    /// (an in-flight command, a tunnel riding on it) still holds it.
    pub(crate) fn close_conn(&self, id: &str) {
        let mut guard = self.conns.lock().unwrap_or_else(|p| p.into_inner());
        guard.remove(id);
    }

    /// Any live connection that was dialed to this target — what a split pane
    /// opens its terminal on instead of dialing the same host again.
    pub(crate) fn find_conn_matching(&self, ip: &str, port: u16, user: &str) -> Option<RusshExecConn> {
        let guard = self.conns.lock().unwrap_or_else(|p| p.into_inner());
        guard.values().find(|c| c.dial_matches(ip, port, user)).cloned()
    }

    pub(crate) fn get_russh_pty(&self, id: &str) -> Option<russh_client::RusshPtySession> {
        let guard = self.russh_ptys.lock().unwrap_or_else(|p| p.into_inner());
        guard.get(id).cloned()
    }

    pub(crate) fn set_russh_pty(&self, id: &str, pty: russh_client::RusshPtySession) {
        let mut guard = self.russh_ptys.lock().unwrap_or_else(|p| p.into_inner());
        guard.insert(id.to_string(), pty);
    }

    /// Dropping the removed `RusshPtySession` drops its `input_tx`; the
    /// reader/writer task's `input_rx.recv()` then returns `None` and the
    /// task exits on its own, closing its channel.
    pub(crate) fn close_russh_pty(&self, id: &str) {
        let mut guard = self.russh_ptys.lock().unwrap_or_else(|p| p.into_inner());
        guard.remove(id);
    }

    pub(crate) fn register_mfa(&self, id: &str, tx: MfaSender) {
        let mut guard = self.mfa_channels.lock().unwrap_or_else(|p| p.into_inner());
        guard.insert(id.to_string(), tx);
    }

    pub(crate) fn resolve_mfa(&self, id: &str, responses: Vec<String>) -> bool {
        let mut guard = self.mfa_channels.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(tx) = guard.remove(id) {
            let _ = tx.send(responses);
            true
        } else {
            false
        }
    }

    pub(crate) fn register_host_key(&self, id: &str, tx: HostKeySender) {
        let mut guard = self.host_key_channels.lock().unwrap_or_else(|p| p.into_inner());
        guard.insert(id.to_string(), tx);
    }

    /// Remove a pending host-key registration without answering it (timeout cleanup).
    pub(crate) fn take_host_key(&self, id: &str) {
        let mut guard = self.host_key_channels.lock().unwrap_or_else(|p| p.into_inner());
        guard.remove(id);
    }

    pub(crate) fn register_sudo(&self, id: &str, tx: tokio::sync::oneshot::Sender<sudo_gate::SudoAnswer>) {
        let mut guard = self.sudo_channels.lock().unwrap_or_else(|p| p.into_inner());
        guard.insert(id.to_string(), tx);
    }

    /// Remove a pending dialog without answering it (timeout cleanup).
    pub(crate) fn take_sudo(&self, id: &str) -> Option<tokio::sync::oneshot::Sender<sudo_gate::SudoAnswer>> {
        let mut guard = self.sudo_channels.lock().unwrap_or_else(|p| p.into_inner());
        guard.remove(id)
    }

    /// Mark (or clear) a session as auto-trusting unknown host keys.
    pub(crate) fn set_auto_trust(&self, id: &str, on: bool) {
        let mut guard = self.auto_trust_sessions.lock().unwrap_or_else(|p| p.into_inner());
        if on { guard.insert(id.to_string()); } else { guard.remove(id); }
    }

    pub(crate) fn is_auto_trust(&self, id: &str) -> bool {
        let guard = self.auto_trust_sessions.lock().unwrap_or_else(|p| p.into_inner());
        guard.contains(id)
    }

    pub(crate) fn resolve_host_key(&self, id: &str, accepted: bool) -> bool {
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
pub(crate) struct AutoTrustGuard<'a> {
    pub(crate) state: &'a AppState,
    pub(crate) id: String,
}

impl Drop for AutoTrustGuard<'_> {
    fn drop(&mut self) {
        self.state.set_auto_trust(&self.id, false);
    }
}

/// The session's connection, or the error every command that needs one
/// reports when there is none.
pub(crate) fn conn_for(state: &AppState, session_id: &str) -> Result<RusshExecConn, String> {
    state
        .get_conn(session_id)
        .ok_or_else(|| "No exec session found".to_string())
}

/// `os_support`'s probes take a synchronous "run this command" callback. This
/// is that callback over a connection: it runs each command to completion on
/// the runtime. Only call it from inside `tokio::task::block_in_place`.
pub(crate) fn blocking_exec(conn: &RusshExecConn) -> impl Fn(&str) -> Result<String, String> + '_ {
    let rt = tokio::runtime::Handle::current();
    move |cmd| rt.block_on(conn.exec_command(cmd))
}
