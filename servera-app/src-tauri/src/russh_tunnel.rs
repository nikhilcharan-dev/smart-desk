//! SSH tunnels — local (-L), dynamic/SOCKS5 (-D) and remote (-R) forwards —
//! as channels on a russh connection. `create_tunnel` in main.rs opens one on
//! the session's own connection when it is to the same target, and on a
//! connection dialed for the purpose otherwise.
//!
//! What this fixes over the ssh2 implementation it replaced, by construction
//! rather than by tuning:
//! - -L/-D shared one blocking `ssh2::Session` between both directions of a
//!   forwarded connection. A read parked waiting for server data held the lock
//!   the opposite direction needed in order to write, so one direction could
//!   stall the other. Here each forwarded connection is a single task that
//!   owns its channel outright and drives the two directions as independent
//!   state machines (see `pump`), each with its own backpressure.
//! - -R ran its session non-blocking so `accept()` could poll, which made every
//!   channel write non-blocking too, and the local->remote copy's `write_all`
//!   treated the resulting `WouldBlock` as a hard error: anything larger than
//!   the transport took in one go was cut off. russh's channel writer waits
//!   for window space instead of failing, so that partial-write path is gone.
//!
//! One property of russh 0.63 this module cannot change: its session loop
//! re-opens a channel's receive window as soon as data *arrives*, not once it
//! is consumed, and applies backpressure by blocking the whole loop while one
//! channel's inbound queue (`Config::channel_buffer_size` messages) is full.
//! A forwarded connection whose local side stops reading therefore stalls
//! every other channel on the same SSH connection until it resumes or closes.
//!
//! No Tauri types in here on purpose: everything is generic over the russh
//! `Handler`, so examples/russh_tunnel_e2e.rs compiles this exact file against
//! a throwaway handler and exercises it against the disposable test sshd.

use russh::client::{self, ChannelOpenHandle, Handle, Msg};
use russh::{ChannelOpenFailure, ChannelStream};
use std::collections::HashMap;
use std::future::Future;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

/// How long an accept loop waits before retrying after `accept()` fails.
/// Retrying rather than giving up: on Windows a client that resets before the
/// accept completes surfaces here as an error, and ending the loop on it would
/// leave the tunnel listed as active with nothing listening behind it.
const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(50);

/// A SOCKS client that connects and never finishes the handshake shouldn't
/// hold a task forever.
const SOCKS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// Upper bound on waiting for the server to answer a `tcpip-forward` or
/// `cancel-tcpip-forward` request. Binding a port is instant on the server; a
/// reply this late means the connection is gone but not yet detected, and the
/// caller is better off with an error than a tunnel that never comes up.
const REMOTE_FORWARD_REPLY_TIMEOUT: Duration = Duration::from_secs(15);

/// The listen address sent with every `tcpip-forward` request. `0.0.0.0` is
/// what libssh2 sends when `channel_forward_listen` is given no host, so the
/// ssh2 path requests exactly this too. With OpenSSH's default
/// `GatewayPorts no` the server binds loopback regardless of what is asked.
const REMOTE_BIND_ADDR: &str = "0.0.0.0";

/// Per-direction copy buffer. Matches russh's default maximum packet size, so
/// a full buffer read from the local socket goes out as one full-size SSH
/// data packet instead of four 8 KiB ones.
const PUMP_BUF_SIZE: usize = 32 * 1024;

/// Why a russh tunnel could not be started — the two cases the caller treats
/// differently.
#[derive(Debug)]
pub enum TunnelStartError {
    /// The local listener could not bind (the port is taken, or not allowed).
    LocalBind(String),
    /// Anything on the SSH side (remote listen refused or timed out, the
    /// port already forwarded on this connection).
    Ssh(String),
}

impl std::fmt::Display for TunnelStartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TunnelStartError::LocalBind(msg) | TunnelStartError::Ssh(msg) => write!(f, "{msg}"),
        }
    }
}
impl std::error::Error for TunnelStartError {}

/// A running tunnel, with the four fields `get_active_tunnels` reports.
///
/// Dropping it stops the tunnel: the `-L`/`-D` listener closes, every
/// forwarded connection's task ends (closing its channel), and for `-R` the
/// server-side listener is cancelled. Same "drop the handle to stop the task"
/// shape as `RusshPtySession`, instead of the ssh2 tunnels' polled stop flag.
pub struct RusshTunnel {
    pub local_port: u16,
    pub remote_host: String,
    pub remote_port: u16,
    pub tunnel_type: String,
    /// -R only: removes this forward's dispatch entry and cancels the
    /// server-side listener. Run from `Drop`, i.e. before `_stop` is dropped,
    /// so no new forwarded connection is accepted while the old ones wind down.
    cleanup: Option<Box<dyn FnOnce() + Send>>,
    /// Never sent on; dropping it is the stop signal. The accept loop and every
    /// forwarded connection's task hold a receiver, and `stopped()` resolves
    /// once the sender is gone.
    _stop: watch::Sender<()>,
    /// Whatever the connection this tunnel rides on needs alive for as long as
    /// the tunnel is — its jump hosts, see `RusshExecConn::tunnel_handle`. The
    /// tunnel's own tasks hold the target session, but not the sessions it is
    /// carried over. Declared after `_stop` so the tasks are told to end
    /// before the hosts they ride on go away.
    _owner: Option<std::sync::Arc<dyn std::any::Any + Send + Sync>>,
}

impl RusshTunnel {
    /// Hold `owner` until this tunnel is dropped.
    #[allow(dead_code)] // The app uses it; examples/russh_tunnel_e2e.rs has no jump hosts.
    pub fn keep_alive(&mut self, owner: std::sync::Arc<dyn std::any::Any + Send + Sync>) {
        self._owner = Some(owner);
    }
}

impl Drop for RusshTunnel {
    fn drop(&mut self) {
        if let Some(cleanup) = self.cleanup.take() {
            cleanup();
        }
    }
}

/// Resolves once the tunnel owning `stop`'s sender has been dropped.
async fn stopped(stop: &mut watch::Receiver<()>) {
    // `changed()` only returns Ok for a sent value, and nothing is ever sent —
    // it returns Err exactly when the sender is dropped.
    while stop.changed().await.is_ok() {}
}

fn is_stopped(stop: &watch::Receiver<()>) -> bool {
    stop.has_changed().is_err()
}

/// Copy bytes both ways between one TCP socket and one SSH channel until both
/// directions have finished, either side fails, or the tunnel is stopped.
///
/// `copy_bidirectional` drives the two directions as independent state
/// machines inside this one task, each with its own buffer: a direction that
/// is waiting — for the local socket to drain, or for the server to reopen the
/// channel window — never holds up the other one. That is the whole fix for
/// the ssh2 tunnels' shared-lock stall. It is also why this is not a
/// hand-rolled `select!` loop that awaits the write inside the arm (the shape
/// of russh's own client_open_direct_tcpip example): while that arm's write is
/// pending, the loop cannot service the other direction, which recreates the
/// coupling.
///
/// Half-closes propagate: EOF from the local socket becomes a channel EOF, and
/// a channel EOF shuts down the socket's write side, so request/response
/// protocols that signal "done sending" with a half-close keep working.
///
/// The channel is owned by this task alone for its whole life, so nothing ever
/// needs a lock on it — the same one-owner rule `open_pty` follows. Taking a
/// `ChannelStream` (not a `Channel`) matters on every exit path: dropping the
/// stream sends CHANNEL_CLOSE, whereas a bare `Channel` dropped without an
/// explicit `close()` would stay open on the server until the connection ends.
async fn pump(mut socket: TcpStream, mut channel: ChannelStream<Msg>, mut stop: watch::Receiver<()>) {
    tokio::select! {
        _ = tokio::io::copy_bidirectional_with_sizes(&mut socket, &mut channel, PUMP_BUF_SIZE, PUMP_BUF_SIZE) => {}
        _ = stopped(&mut stop) => {}
    }
}

async fn bind_local(port: u16) -> std::io::Result<(TcpListener, u16)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
    // Port 0 means "any free port"; report the one actually bound.
    let bound = listener.local_addr()?.port();
    Ok((listener, bound))
}

/// Accept local connections until the tunnel is stopped, handing each one to
/// `serve` on its own task.
async fn accept_loop<F, Fut>(listener: TcpListener, mut stop: watch::Receiver<()>, serve: F)
where
    F: Fn(TcpStream, SocketAddr, watch::Receiver<()>) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    loop {
        tokio::select! {
            _ = stopped(&mut stop) => break,
            accepted = listener.accept() => match accepted {
                Ok((socket, peer)) => {
                    // Interactive request/response traffic shouldn't wait on
                    // Nagle, same as prepare_forwarded_socket does for ssh2.
                    let _ = socket.set_nodelay(true);
                    tokio::spawn(serve(socket, peer, stop.clone()));
                }
                Err(_) => tokio::time::sleep(ACCEPT_RETRY_DELAY).await,
            },
        }
    }
}

/// Start a local port forward (-L): listen on 127.0.0.1:`local_port` and
/// carry each accepted connection to `remote_host:remote_port` over its own
/// direct-tcpip channel on `handle`'s connection.
pub async fn start_local_forward<H: client::Handler + 'static>(
    handle: Arc<Handle<H>>,
    local_port: u16,
    remote_host: &str,
    remote_port: u16,
) -> Result<RusshTunnel, TunnelStartError> {
    let (listener, bound_port) = bind_local(local_port).await.map_err(|e| {
        TunnelStartError::LocalBind(format!("Cannot bind local port {}: {}", local_port, e))
    })?;
    let (stop_tx, stop_rx) = watch::channel(());
    let target_host = remote_host.to_string();

    tokio::spawn(accept_loop(listener, stop_rx, move |socket, peer, stop| {
        let handle = handle.clone();
        let target_host = target_host.clone();
        async move {
            // Not raced against `stop`: abandoning a pending open would leave
            // the channel open on the server once it confirms, with nothing
            // left to close it. The open always resolves — the server confirms
            // or refuses once its own connect attempt finishes — and `pump`
            // returns immediately if the tunnel was stopped in the meantime.
            // A refused open just drops `socket`, as the ssh2 path does.
            if let Ok(channel) = handle
                .channel_open_direct_tcpip(
                    target_host,
                    remote_port as u32,
                    peer.ip().to_string(),
                    peer.port() as u32,
                )
                .await
            {
                pump(socket, channel.into_stream(), stop).await;
            }
        }
    }));

    Ok(RusshTunnel {
        local_port: bound_port,
        remote_host: remote_host.to_string(),
        remote_port,
        tunnel_type: "local".to_string(),
        cleanup: None,
        _owner: None,
        _stop: stop_tx,
    })
}

/// Start a dynamic SOCKS5 proxy (-D) on 127.0.0.1:`local_port`: each client's
/// CONNECT request is carried over its own direct-tcpip channel.
pub async fn start_dynamic_forward<H: client::Handler + 'static>(
    handle: Arc<Handle<H>>,
    local_port: u16,
) -> Result<RusshTunnel, TunnelStartError> {
    let (listener, bound_port) = bind_local(local_port).await.map_err(|e| {
        TunnelStartError::LocalBind(format!("Cannot bind SOCKS port {}: {}", local_port, e))
    })?;
    let (stop_tx, stop_rx) = watch::channel(());

    tokio::spawn(accept_loop(listener, stop_rx, move |mut socket, peer, stop| {
        let handle = handle.clone();
        async move {
            let (host, port) =
                match tokio::time::timeout(SOCKS_HANDSHAKE_TIMEOUT, socks5_handshake(&mut socket)).await {
                    Ok(Ok(Some(dest))) => dest,
                    _ => return,
                };
            // Not raced against `stop`, for the reason given in start_local_forward.
            match handle
                .channel_open_direct_tcpip(host, port as u32, peer.ip().to_string(), peer.port() as u32)
                .await
            {
                Ok(channel) => {
                    // Into a stream before anything else can fail, so an early
                    // return below still closes the channel.
                    let channel = channel.into_stream();
                    if socket.write_all(&socks5_reply(SOCKS_SUCCEEDED)).await.is_ok() {
                        pump(socket, channel, stop).await;
                    }
                }
                Err(e) => {
                    let _ = socket.write_all(&socks5_reply(socks5_failure_code(&e))).await;
                }
            }
        }
    }));

    Ok(RusshTunnel {
        local_port: bound_port,
        remote_host: "dynamic".to_string(),
        remote_port: 0,
        tunnel_type: "dynamic".to_string(),
        cleanup: None,
        _owner: None,
        _stop: stop_tx,
    })
}

/// Start a remote port forward (-R): ask the server to listen on
/// `remote_port`, and carry each connection it receives there to
/// `local_host:local_port` on this machine. `forwards` must be the same table
/// the connection's `Handler` dispatches forwarded-tcpip channel opens through.
pub async fn start_remote_forward<H: client::Handler + 'static>(
    handle: Arc<Handle<H>>,
    forwards: RemoteForwards,
    remote_port: u16,
    local_host: &str,
    local_port: u16,
) -> Result<RusshTunnel, TunnelStartError> {
    let requested = remote_port as u32;
    let (stop_tx, stop_rx) = watch::channel(());
    let target = RemoteTarget {
        id: NEXT_FORWARD_ID.fetch_add(1, Ordering::Relaxed),
        host: local_host.to_string(),
        port: local_port,
        stop: stop_rx,
    };
    let id = target.id;

    // Registered before asking: the server may open a forwarded-tcpip channel
    // the moment it has bound the port, before this task has even seen the
    // reply. (Port 0 can't be registered until the server says which port it
    // picked — nothing can connect to a port nobody knows yet anyway.)
    if requested != 0 && !forwards.insert_new(requested, target.clone()) {
        return Err(TunnelStartError::Ssh(format!(
            "Remote port {} is already forwarded on this connection",
            remote_port
        )));
    }

    let bound = match tokio::time::timeout(
        REMOTE_FORWARD_REPLY_TIMEOUT,
        handle.tcpip_forward(REMOTE_BIND_ADDR, requested),
    )
    .await
    {
        // russh returns the server-chosen port only when 0 was requested, and
        // 0 otherwise (the server's reply carries no port in that case).
        Ok(Ok(allocated)) => {
            if requested == 0 {
                allocated
            } else {
                requested
            }
        }
        Ok(Err(e)) => {
            forwards.remove(requested, id);
            return Err(TunnelStartError::Ssh(format!(
                "Remote forward listen failed on port {}: {}",
                remote_port, e
            )));
        }
        Err(_) => {
            forwards.remove(requested, id);
            // The request may still be granted after we gave up on it; cancel
            // so the port isn't left bound on the server with no dispatch entry.
            let handle = handle.clone();
            tokio::spawn(async move {
                let _ = tokio::time::timeout(
                    REMOTE_FORWARD_REPLY_TIMEOUT,
                    handle.cancel_tcpip_forward(REMOTE_BIND_ADDR, requested),
                )
                .await;
            });
            return Err(TunnelStartError::Ssh(format!(
                "Remote forward listen on port {} got no reply from the server",
                remote_port
            )));
        }
    };
    if requested == 0 && !forwards.insert_new(bound, target) {
        return Err(TunnelStartError::Ssh(format!(
            "Server-assigned remote port {} is already forwarded on this connection",
            bound
        )));
    }

    // Captured now, while inside the runtime: the tunnel may be dropped from a
    // synchronous Tauri command on a thread with no runtime context.
    let runtime = tokio::runtime::Handle::current();
    let cleanup_forwards = forwards.clone();
    let cleanup = Box::new(move || {
        cleanup_forwards.remove(bound, id);
        runtime.spawn(async move {
            let _ = tokio::time::timeout(
                REMOTE_FORWARD_REPLY_TIMEOUT,
                handle.cancel_tcpip_forward(REMOTE_BIND_ADDR, bound),
            )
            .await;
        });
    });

    // Field mapping mirrors ssh_client::start_remote_forward exactly, so -R
    // tunnels read the same in get_active_tunnels on either backend:
    // local_port/remote_host name the local target, remote_port the
    // server-side listener.
    Ok(RusshTunnel {
        local_port,
        remote_host: local_host.to_string(),
        remote_port: bound as u16,
        tunnel_type: "remote".to_string(),
        cleanup: Some(cleanup),
        _owner: None,
        _stop: stop_tx,
    })
}

static NEXT_FORWARD_ID: AtomicU64 = AtomicU64::new(1);

/// Where connections arriving on one remote-forward listener go.
#[derive(Clone)]
struct RemoteTarget {
    /// Distinguishes this forward from a later one on the same port, so a
    /// stopped tunnel's cleanup can never remove its successor's entry.
    id: u64,
    host: String,
    port: u16,
    stop: watch::Receiver<()>,
}

/// Dispatch table from a remote-forward's listening port to its local target:
/// one per SSH connection, shared between the connection's `Handler` (which
/// receives the server's forwarded-tcpip channel opens and calls `dispatch`)
/// and `start_remote_forward`.
///
/// It's a table rather than a callback per tunnel because russh has no
/// per-request hook for `tcpip-forward`: every forwarded-tcpip open on the
/// connection goes to the single `Handler` that was moved into
/// `client::connect` when the connection was dialed, so the handler has to
/// look the target up by the port the server says the connection arrived on.
#[derive(Clone, Default)]
pub struct RemoteForwards {
    inner: Arc<Mutex<HashMap<u32, RemoteTarget>>>,
}

impl RemoteForwards {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u32, RemoteTarget>> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Insert unless `port` already has an entry; returns whether it inserted.
    fn insert_new(&self, port: u32, target: RemoteTarget) -> bool {
        match self.lock().entry(port) {
            std::collections::hash_map::Entry::Occupied(_) => false,
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(target);
                true
            }
        }
    }

    /// Remove `port`'s entry only if it is still the forward `id` registered.
    fn remove(&self, port: u32, id: u64) {
        let mut table = self.lock();
        if table.get(&port).is_some_and(|t| t.id == id) {
            table.remove(&port);
        }
    }

    /// Route a forwarded-tcpip channel the server opened. Called from
    /// `Handler::server_channel_open_forwarded_tcpip`, which russh runs inside
    /// its session loop — so nothing here may wait on anything slow. The local
    /// connect happens on a spawned task, which accepts the channel only once
    /// the local target has answered and rejects it (`ConnectFailed`)
    /// otherwise: the same order OpenSSH's client uses, so a dead local target
    /// shows up on the remote side as a refused connection rather than one
    /// that opens and then closes. Accepting later is safe because russh only
    /// registers the channel, and starts routing its data, when the accept is
    /// processed.
    ///
    /// Keyed by `connected_port` alone: that is the port this connection's
    /// forward is listening on, and one connection can't hold two forwards on
    /// the same port. `connected_address` is whatever listen address was
    /// requested, not something to match on.
    ///
    /// Anything not in the table is refused, where russh's default handler
    /// would accept the channel and then drop it.
    pub async fn dispatch(
        &self,
        channel: russh::Channel<Msg>,
        connected_port: u32,
        reply: ChannelOpenHandle,
    ) {
        let target = self.lock().get(&connected_port).cloned();
        let Some(target) = target else {
            reply.reject(ChannelOpenFailure::AdministrativelyProhibited).await;
            return;
        };
        tokio::spawn(async move {
            if is_stopped(&target.stop) {
                reply.reject(ChannelOpenFailure::AdministrativelyProhibited).await;
                return;
            }
            match TcpStream::connect((target.host.as_str(), target.port)).await {
                Ok(socket) => {
                    let _ = socket.set_nodelay(true);
                    reply.accept().await;
                    pump(socket, channel.into_stream(), target.stop).await;
                }
                Err(_) => reply.reject(ChannelOpenFailure::ConnectFailed).await,
            }
        });
    }
}

// ── SOCKS5 (RFC 1928), server side ──────────────────────────────────────────
// The same deliberately minimal subset the ssh2 version speaks — no
// authentication, CONNECT only — but read with exact lengths instead of
// assuming each message arrives in one `read`, with IPv6 targets accepted, and
// with an error reply wherever the protocol defines one.

const SOCKS_VERSION: u8 = 0x05;
const SOCKS_METHOD_NO_AUTH: u8 = 0x00;
const SOCKS_METHOD_NONE_ACCEPTABLE: u8 = 0xFF;
const SOCKS_CMD_CONNECT: u8 = 0x01;
const SOCKS_ATYP_IPV4: u8 = 0x01;
const SOCKS_ATYP_DOMAIN: u8 = 0x03;
const SOCKS_ATYP_IPV6: u8 = 0x04;
const SOCKS_SUCCEEDED: u8 = 0x00;
const SOCKS_GENERAL_FAILURE: u8 = 0x01;
const SOCKS_NOT_ALLOWED: u8 = 0x02;
const SOCKS_CONNECTION_REFUSED: u8 = 0x05;
const SOCKS_COMMAND_NOT_SUPPORTED: u8 = 0x07;
const SOCKS_ADDRESS_TYPE_NOT_SUPPORTED: u8 = 0x08;

/// Run the SOCKS5 greeting and read the CONNECT request. `Ok(Some(dest))` is
/// a destination to open; `Ok(None)` means the client asked for something
/// unsupported and has already been sent the matching refusal, if the protocol
/// has one. The final success/failure reply is the caller's, once it knows
/// whether the channel opened.
async fn socks5_handshake<S: AsyncRead + AsyncWrite + Unpin>(
    s: &mut S,
) -> std::io::Result<Option<(String, u16)>> {
    let mut greeting = [0u8; 2];
    s.read_exact(&mut greeting).await?;
    if greeting[0] != SOCKS_VERSION {
        return Ok(None);
    }
    let mut methods = vec![0u8; greeting[1] as usize];
    s.read_exact(&mut methods).await?;
    if !methods.contains(&SOCKS_METHOD_NO_AUTH) {
        s.write_all(&[SOCKS_VERSION, SOCKS_METHOD_NONE_ACCEPTABLE]).await?;
        return Ok(None);
    }
    s.write_all(&[SOCKS_VERSION, SOCKS_METHOD_NO_AUTH]).await?;

    let mut request = [0u8; 4]; // VER CMD RSV ATYP
    s.read_exact(&mut request).await?;
    if request[0] != SOCKS_VERSION {
        return Ok(None);
    }
    if request[1] != SOCKS_CMD_CONNECT {
        s.write_all(&socks5_reply(SOCKS_COMMAND_NOT_SUPPORTED)).await?;
        return Ok(None);
    }
    let host = match request[3] {
        SOCKS_ATYP_IPV4 => {
            let mut addr = [0u8; 4];
            s.read_exact(&mut addr).await?;
            Ipv4Addr::from(addr).to_string()
        }
        SOCKS_ATYP_DOMAIN => {
            let mut len = [0u8; 1];
            s.read_exact(&mut len).await?;
            let mut name = vec![0u8; len[0] as usize];
            s.read_exact(&mut name).await?;
            // Passed through unresolved: the server resolves it, like
            // `curl --socks5-hostname` expects.
            String::from_utf8_lossy(&name).into_owned()
        }
        SOCKS_ATYP_IPV6 => {
            let mut addr = [0u8; 16];
            s.read_exact(&mut addr).await?;
            Ipv6Addr::from(addr).to_string()
        }
        _ => {
            s.write_all(&socks5_reply(SOCKS_ADDRESS_TYPE_NOT_SUPPORTED)).await?;
            return Ok(None);
        }
    };
    let mut port = [0u8; 2];
    s.read_exact(&mut port).await?;
    Ok(Some((host, u16::from_be_bytes(port))))
}

/// A reply with an all-zero IPv4 bound address, as the ssh2 version sends.
fn socks5_reply(code: u8) -> [u8; 10] {
    [SOCKS_VERSION, code, 0x00, SOCKS_ATYP_IPV4, 0, 0, 0, 0, 0, 0]
}

/// Map why the server refused the channel onto the nearest SOCKS5 reply code.
fn socks5_failure_code(e: &russh::Error) -> u8 {
    match e {
        russh::Error::ChannelOpenFailure(ChannelOpenFailure::AdministrativelyProhibited) => {
            SOCKS_NOT_ALLOWED
        }
        russh::Error::ChannelOpenFailure(ChannelOpenFailure::ConnectFailed) => {
            SOCKS_CONNECTION_REFUSED
        }
        _ => SOCKS_GENERAL_FAILURE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{duplex, AsyncReadExt, AsyncWriteExt};

    /// Drive `socks5_handshake` against `client_bytes`, returning its result
    /// and everything it wrote back to the client.
    async fn handshake(client_bytes: &[u8]) -> (std::io::Result<Option<(String, u16)>>, Vec<u8>) {
        let (mut client, mut server) = duplex(1024);
        client.write_all(client_bytes).await.unwrap();
        client.shutdown().await.unwrap();
        let result = socks5_handshake(&mut server).await;
        drop(server);
        let mut written = Vec::new();
        client.read_to_end(&mut written).await.unwrap();
        (result, written)
    }

    #[tokio::test]
    async fn socks5_connect_ipv4() {
        let (r, out) =
            handshake(&[5, 1, 0, 5, 1, 0, 1, 10, 0, 0, 7, 0x1F, 0x90]).await;
        assert_eq!(r.unwrap(), Some(("10.0.0.7".to_string(), 8080)));
        assert_eq!(out, vec![5, 0]);
    }

    #[tokio::test]
    async fn socks5_connect_domain_is_passed_through_unresolved() {
        let mut req = vec![5, 2, 2, 0, 5, 1, 0, 3, 11];
        req.extend_from_slice(b"example.com");
        req.extend_from_slice(&443u16.to_be_bytes());
        let (r, out) = handshake(&req).await;
        assert_eq!(r.unwrap(), Some(("example.com".to_string(), 443)));
        assert_eq!(out, vec![5, 0]);
    }

    #[tokio::test]
    async fn socks5_connect_ipv6() {
        let mut req = vec![5, 1, 0, 5, 1, 0, 4];
        req.extend_from_slice(&Ipv6Addr::LOCALHOST.octets());
        req.extend_from_slice(&22u16.to_be_bytes());
        let (r, _) = handshake(&req).await;
        assert_eq!(r.unwrap(), Some(("::1".to_string(), 22)));
    }

    #[tokio::test]
    async fn socks5_refuses_when_no_auth_is_not_offered() {
        // Only username/password (0x02) offered.
        let (r, out) = handshake(&[5, 1, 2]).await;
        assert_eq!(r.unwrap(), None);
        assert_eq!(out, vec![5, 0xFF]);
    }

    #[tokio::test]
    async fn socks5_refuses_bind_and_udp_commands() {
        let (r, out) = handshake(&[5, 1, 0, 5, 2, 0, 1, 127, 0, 0, 1, 0, 80]).await;
        assert_eq!(r.unwrap(), None);
        assert_eq!(out[..2], [5, 0]);
        assert_eq!(out[2..4], [5, SOCKS_COMMAND_NOT_SUPPORTED]);
    }

    #[tokio::test]
    async fn socks5_refuses_unknown_address_type() {
        let (r, out) = handshake(&[5, 1, 0, 5, 1, 0, 9]).await;
        assert_eq!(r.unwrap(), None);
        assert_eq!(out[2..4], [5, SOCKS_ADDRESS_TYPE_NOT_SUPPORTED]);
    }

    #[tokio::test]
    async fn socks5_ignores_non_socks5_clients() {
        // A SOCKS4 greeting gets no reply at all, as with the ssh2 version.
        let (r, out) = handshake(&[4, 1, 0, 80, 127, 0, 0, 1, 0]).await;
        assert_eq!(r.unwrap(), None);
        assert!(out.is_empty());
    }

    #[tokio::test]
    async fn socks5_truncated_request_is_an_error_not_a_hang() {
        let (r, _) = handshake(&[5, 1, 0, 5, 1, 0, 1, 127, 0]).await;
        assert!(r.is_err());
    }

    #[test]
    fn socks5_failure_codes_follow_the_channel_open_failure() {
        let refused = russh::Error::ChannelOpenFailure(ChannelOpenFailure::ConnectFailed);
        let prohibited =
            russh::Error::ChannelOpenFailure(ChannelOpenFailure::AdministrativelyProhibited);
        assert_eq!(socks5_failure_code(&refused), SOCKS_CONNECTION_REFUSED);
        assert_eq!(socks5_failure_code(&prohibited), SOCKS_NOT_ALLOWED);
        assert_eq!(socks5_failure_code(&russh::Error::Disconnect), SOCKS_GENERAL_FAILURE);
    }

    fn target(id: u64) -> (RemoteTarget, watch::Sender<()>) {
        let (tx, rx) = watch::channel(());
        (RemoteTarget { id, host: "127.0.0.1".into(), port: 80, stop: rx }, tx)
    }

    #[test]
    fn remote_forwards_refuse_a_second_forward_on_the_same_port() {
        let table = RemoteForwards::default();
        let (a, _a_stop) = target(1);
        let (b, _b_stop) = target(2);
        assert!(table.insert_new(8080, a));
        assert!(!table.insert_new(8080, b));
        assert_eq!(table.lock().get(&8080).map(|t| t.id), Some(1));
    }

    #[test]
    fn remote_forwards_remove_only_the_matching_forward() {
        let table = RemoteForwards::default();
        let (a, _a_stop) = target(1);
        let (b, _b_stop) = target(2);
        assert!(table.insert_new(8080, a));
        table.remove(8080, 1);
        assert!(table.insert_new(8080, b));
        // A stale cleanup from the first forward must not evict the second.
        table.remove(8080, 1);
        assert_eq!(table.lock().get(&8080).map(|t| t.id), Some(2));
    }

    #[test]
    fn dropping_the_sender_is_what_stops() {
        let (tx, rx) = watch::channel(());
        assert!(!is_stopped(&rx));
        drop(tx);
        assert!(is_stopped(&rx));
    }
}
