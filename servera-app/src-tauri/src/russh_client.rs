//! The SSH backend: one russh connection per session, carrying everything the
//! app does to a host as channels on it — the interactive PTY, one-shot
//! commands (`exec_*`, sudo, the latency probe), SFTP and file operations
//! (`russh_client_files.rs`), log streams, and -L/-D/-R tunnels
//! (`russh_tunnel.rs`). Channels are independent async streams, so none of
//! them queues behind another and there is no lock to hold across a command.
//!
//! See docs/superpowers/plans/2026-09-26-russh-migration.md for the history.
//!
//! A connection may be reached through a ProxyJump chain (`dial`,
//! `connect_via_jumps`): each hop is a `direct-tcpip` channel on the one
//! before it, fed to `russh::client::connect_stream` as the next session's
//! transport.
//!
//! Authentication (agent, key file, password, keyboard-interactive MFA) lives
//! in `russh_client_auth.rs`.

use crate::known_hosts;
use crate::russh_tunnel::RemoteForwards;
use crate::sudo_gate::{invokes_sudo, Intent, PasswordSlot, SudoGate};
use crate::ssh_client::{
    classify_is_root, classify_os_from_uname, classify_os_from_ver, looks_like_permission_failure,
    shell_escape, CmdOutput, RemoteOs, SUDO_PASSWORD_INCORRECT, SUDO_PASSWORD_REQUIRED,
};
use russh::client::{self, Handle};
use russh::ChannelMsg;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

#[path = "russh_client_auth.rs"]
mod auth;
#[path = "russh_client_files.rs"]
mod files;

/// `russh::client::Handler::Error` needs `From<russh::Error> + Send + Debug`.
/// A plain `String` doesn't implement `From<russh::Error>`, so this thin
/// wrapper exists only to carry the descriptive refusal text (in particular,
/// `known_hosts::verify`'s detailed TOFU-mismatch message) all the way
/// out of `client::connect` unchanged, the same way the ssh2 path's `Result<_,
/// String>` does today.
#[derive(Debug)]
pub struct HandlerError(pub String);

impl std::fmt::Display for HandlerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for HandlerError {}
impl From<russh::Error> for HandlerError {
    fn from(e: russh::Error) -> Self {
        HandlerError(e.to_string())
    }
}

pub(crate) struct ClientHandler {
    app: AppHandle,
    session_id: String,
    /// The host/port this hop's key is checked and stored under. For a hop
    /// this machine dials itself, the dialed address — already resolved
    /// through WireGuard's `resolve_first_hop` by the caller, exactly like
    /// `establish_session` takes `dial_ip`/`dial_port`, not the profile's
    /// original address. For a hop behind a jump host, the address that jump
    /// host was asked to connect to, as named in the chain.
    host: String,
    port: u16,
    /// True when this hop is carried over a jump host's `direct-tcpip`
    /// channel rather than a socket this machine dialed itself — see
    /// `skips_host_key_check`.
    tunneled: bool,
    /// Written once `check_server_key` has computed it, regardless of
    /// whether the host is trusted, loopback, or new — read back by
    /// `connect()` afterwards to populate `RusshExecConn::host_key_fingerprint`,
    /// matching ssh2's `SshConnection`/`SshExecConn`, which always expose the
    /// presented key's fingerprint even when (as for a WireGuard loopback
    /// hop) it was never checked against the known_hosts store.
    fingerprint_out: Arc<std::sync::Mutex<Option<String>>>,
    /// Where the server's forwarded-tcpip channel opens (one per connection
    /// arriving on a -R listener) are routed. Shared with the owning
    /// `RusshExecConn`, which registers each -R tunnel in it — this handler
    /// was moved into `client::connect` at dial time, so a table both sides
    /// hold is the only way a later tunnel can reach it.
    remote_forwards: RemoteForwards,
}

impl client::Handler for ClientHandler {
    type Error = HandlerError;

    async fn check_server_key(
        &mut self,
        server_public_key: &russh::keys::PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let (raw, key_type) = match server_public_key {
            russh::keys::PublicKeyOrCertificate::PublicKey { key, .. } => {
                let bytes = key
                    .to_bytes()
                    .map_err(|e| HandlerError(format!("could not encode host key: {e}")))?;
                (bytes, key.algorithm().as_str().to_string())
            }
            russh::keys::PublicKeyOrCertificate::Certificate(_) => {
                // Neither this backend nor the ssh2 path supports certificate
                // host keys today — refuse rather than silently mis-trust.
                return Err(HandlerError(
                    "Certificate-based host keys are not supported.".into(),
                ));
            }
        };
        let fingerprint = known_hosts::fingerprint_hex(&raw);
        *self.fingerprint_out.lock().unwrap_or_else(|p| p.into_inner()) = Some(fingerprint.clone());

        // Mirrors establish_session: the far side of a WireGuard dynamic
        // forward is already authenticated by the tunnel itself. Comes AFTER
        // stashing the fingerprint above, not before — ssh2's equivalent
        // still exposes a fingerprint for a loopback hop, it just never
        // checks it against the store.
        if skips_host_key_check(&self.host, self.tunneled) {
            return Ok(true);
        }

        known_hosts::verify(
            &self.app,
            &self.session_id,
            &self.host,
            self.port,
            &fingerprint,
            &key_type,
        )
        .await
        .map_err(HandlerError)?;
        Ok(true)
    }

    /// A connection arrived on one of this connection's -R listeners. Must
    /// return promptly — russh awaits this inside its session loop — so
    /// `dispatch` only looks the port up and hands the local connect to a
    /// task of its own. Overridden because the default accepts the channel
    /// and then drops it.
    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: russh::Channel<client::Msg>,
        _connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        self.remote_forwards.dispatch(channel, connected_port, reply).await;
        Ok(())
    }
}

/// Whether a hop's host key is exempt from the TOFU check. Only a loopback
/// address this machine dials itself is: that is the WireGuard gateway's
/// dynamic 127.0.0.1 forward (or genuine localhost), the case the exemption
/// exists for. A hop reached through a jump host never is, whatever it is
/// called — "localhost" there is the jump host's own loopback, a separate
/// sshd whose key is checked like any other. (`establish_session` applies
/// the exemption to every hop by name, so the ssh2 path also skips a
/// jump-host-relative loopback hop; this backend deliberately does not.)
fn skips_host_key_check(host: &str, tunneled: bool) -> bool {
    !tunneled && known_hosts::is_loopback_host(host)
}

/// The persistent probe channel `latency()` pings. Kept open for the life of
/// the connection instead of opened fresh per call: a channel-open round trip
/// would itself dominate the very latency being measured.
struct PingChannel {
    channel: russh::Channel<client::Msg>,
    /// Total bytes echoed back so far. Compared against a running target
    /// rather than matching each ping 1:1 against one `Data` message — a
    /// non-`Data` message (e.g. `WindowAdjusted`) can arrive interleaved, and
    /// coalesced echoes can put more than one ping's byte in a single `Data`.
    /// An earlier version of this that matched by message identity hung
    /// indefinitely on the second ping; see the plan doc's Phase 1/2 entry.
    echoed: usize,
}

/// How many session channels a primary connection keeps open ahead of need.
const SPARE_CHANNELS: usize = 2;

/// A server frees a finished command's session a moment after saying it is
/// done, so at its limit the next command can be refused although one is about
/// to be free. Tried again this often, this far apart, before giving up.
const REFUSED_RETRIES: usize = 4;
const REFUSED_PAUSE: Duration = Duration::from_millis(50);

/// Session channels opened before anything asks for one. Running a command
/// costs two round trips, one to open its channel and one to run it; taking a
/// channel that is already open leaves only the second.
///
/// A server caps sessions per connection (`MaxSessions`, 10 on OpenSSH) and a
/// spare counts towards it, so everything that needs a session channel takes it
/// from here (`session_channel`): a spare is then always the next one used,
/// never one that was in the way.
#[derive(Default)]
struct Spares {
    ready: Vec<russh::Channel<client::Msg>>,
    /// Opens in flight, so concurrent commands do not each start a refill.
    opening: usize,
    /// Told when one of those has finished, either way.
    settled: Arc<tokio::sync::Notify>,
}

type SpareSlot = Arc<std::sync::Mutex<Spares>>;

/// Whether a spare is still usable. A server may have closed it while it sat
/// idle (OpenSSH's `ChannelTimeout`); that shows up as a message already
/// waiting on it. Never waits for one.
async fn is_open(channel: &mut russh::Channel<client::Msg>) -> bool {
    loop {
        match tokio::time::timeout(Duration::ZERO, channel.wait()).await {
            Err(_) => return true,
            Ok(Some(ChannelMsg::Eof | ChannelMsg::Close)) | Ok(None) => return false,
            Ok(Some(_)) => {}
        }
    }
}

/// Most output collected into one event to the UI.
const OUTPUT_BATCH: usize = 256 * 1024;

/// Add to `buf` the output that has already arrived on `channel`, without
/// waiting for more, so a burst reaches the UI as one event rather than one per
/// SSH packet. Returns the first message that was not output, if it met one,
/// for the caller to handle next.
async fn drain_output(
    channel: &mut russh::Channel<client::Msg>,
    buf: &mut Vec<u8>,
) -> Option<Option<ChannelMsg>> {
    while buf.len() < OUTPUT_BATCH {
        match tokio::time::timeout(Duration::ZERO, channel.wait()).await {
            Err(_) => return None,
            Ok(Some(ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. })) => {
                buf.extend_from_slice(&data)
            }
            Ok(other) => return Some(other),
        }
    }
    None
}

#[derive(Clone)]
pub struct RusshExecConn {
    // `channel_open_session` etc. take `&self`, so an `Arc` is enough to share
    // this across clones without needing `&mut` — no lock required to open a
    // new channel, only the persistent ping channel below needs one.
    handle: Arc<Handle<ClientHandler>>,
    pub remote_os: RemoteOs,
    pub is_root: bool,
    /// Shared by every clone, so a password typed mid-session reaches them all.
    sudo_password: PasswordSlot,
    /// Confirms privileged changes and asks for the sudo password; absent on
    /// connections with no UI behind them (fleet, tunnels, tests).
    gate: Option<Arc<SudoGate>>,
    pub host_key_fingerprint: Option<String>,
    /// `None` for a connection dialed without probes (`dial(.., probe: false)`)
    /// — the ones that only exist to carry a tunnel, a log stream or a fleet
    /// command, and have no TopBar latency to report.
    ping: Option<Arc<tokio::sync::Mutex<PingChannel>>>,
    /// `None`, like `ping`, for a connection dialed without probes.
    spares: Option<SpareSlot>,
    /// The cached SFTP subsystem for short file operations; see `files.rs`.
    sftp: files::SftpSlot,
    /// Shared with this connection's `ClientHandler` — see its field doc.
    remote_forwards: RemoteForwards,
    /// The dial target and login this connection was opened with, so a
    /// tunnel request can be checked against it before riding on it. For a
    /// chain (`connect_via_jumps`), this is the *target*'s address — the hop
    /// the returned connection actually lands on — not the first hop dialed.
    dial_host: String,
    dial_port: u16,
    user: String,
    /// The jump-host sessions `handle` is tunneled through, first-dialed
    /// first; empty for a direct connection. Never used after connect — held
    /// so every hop lives exactly as long as the connection riding on it.
    _jumps: Arc<Vec<Handle<ClientHandler>>>,
}

/// One message the PTY reader/writer task accepts over its mpsc channel.
/// `send_input`/`resize` (called from a Tauri command, not the task itself)
/// just enqueue one of these — see `RusshExecConn::open_pty` for why the
/// channel itself is never shared behind a lock.
enum PtyCommand {
    Input(Vec<u8>),
    Resize(u32, u32),
}

/// A running log stream. Dropping it stops the stream.
pub struct LogStream {
    _stop: tokio::sync::oneshot::Sender<()>,
}

/// A PTY channel opened on a `RusshExecConn`'s connection. Cheap to store and
/// to call: `send_input`/`resize` only need `&self` because they merely
/// enqueue onto an `UnboundedSender` — the actual channel I/O all happens
/// inside the single task `open_pty` spawns, which is the channel's sole
/// owner for its whole lifetime (see that method's doc comment for why).
#[derive(Clone)]
pub struct RusshPtySession {
    input_tx: tokio::sync::mpsc::UnboundedSender<PtyCommand>,
}

impl RusshPtySession {
    pub fn send_input(&self, data: &str) -> Result<(), String> {
        self.input_tx
            .send(PtyCommand::Input(data.as_bytes().to_vec()))
            .map_err(|_| "PTY session closed".to_string())
    }

    pub fn resize(&self, cols: u32, rows: u32) -> Result<(), String> {
        self.input_tx
            .send(PtyCommand::Resize(cols, rows))
            .map_err(|_| "PTY session closed".to_string())
    }
}

/// What the elevated log stream's remote shell prints when `sudo` needs no
/// password, and what `sudo` itself prints when it does (its prompt): the cue
/// for whether, and when, the password can safely be sent.
const SUDO_READY_MARKER: &str = "__SERVERA_SUDO_READY__";
const SUDO_PROMPT_MARKER: &str = "__SERVERA_SUDO_PROMPT__";

/// Did `sudo -S` turn the password down?
fn rejected_password(out: &CmdOutput) -> bool {
    let low = out.stderr.to_lowercase();
    out.code != 0 && ["try again", "incorrect password", "sorry"].iter().any(|s| low.contains(s))
}

/// Read from `channel` until the remote side reports where sudo stands.
/// `Ok(true)`: sudo is asking for the password. `Ok(false)`: it needs none.
/// Anything before the marker (a banner, an `stty` error) is discarded, or,
/// when the command ends without reaching one, reported.
async fn wait_for_sudo(channel: &mut russh::Channel<client::Msg>) -> Result<bool, String> {
    let mut seen: Vec<u8> = Vec::new();
    let waited = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match channel.wait().await {
                Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                    seen.extend_from_slice(&data);
                    let text = String::from_utf8_lossy(&seen);
                    if text.contains(SUDO_PROMPT_MARKER) {
                        return Some(true);
                    }
                    if text.contains(SUDO_READY_MARKER) {
                        return Some(false);
                    }
                }
                Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => return None,
                Some(_) => {}
            }
        }
    })
    .await;
    if let Ok(Some(needs_password)) = waited {
        return Ok(needs_password);
    }
    let said = String::from_utf8_lossy(&seen).trim().to_string();
    Err(format!(
        "Could not start the elevated stream; no password was sent{}",
        if said.is_empty() { String::new() } else { format!(": {said}") }
    ))
}

// ── Dialing: one hop, or a ProxyJump chain of them ─────────────────────────

/// One jump host in a ProxyJump chain: where it is, who to log in as, and the
/// same password/key-file credentials `RusshExecConn::connect` takes for the
/// target (the key file is tried first, as there).
#[derive(Clone)]
pub struct JumpHop {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: Option<String>,
    /// Path to a private key file (OpenSSH, PKCS#1 PEM or PKCS#8). No passphrase support — the same
    /// limitation `load_private_key` documents for the target.
    pub private_key: Option<String>,
}

/// Borrowed view of one hop, so the target (taken as plain parameters, the
/// way `connect` always has) and the `JumpHop`s ahead of it share one dial
/// loop.
#[derive(Clone, Copy)]
struct HopSpec<'a> {
    host: &'a str,
    port: u16,
    user: &'a str,
    password: Option<&'a str>,
    private_key: Option<&'a str>,
}

impl<'a> From<&'a JumpHop> for HopSpec<'a> {
    fn from(hop: &'a JumpHop) -> Self {
        Self {
            host: &hop.host,
            port: hop.port,
            user: &hop.user,
            password: hop.password.as_deref(),
            private_key: hop.private_key.as_deref(),
        }
    }
}

/// An authenticated session to the last hop dialed, plus the jump-host
/// sessions it is tunneled through (first-dialed first; empty if none).
struct DialedChain {
    handle: Handle<ClientHandler>,
    jumps: Vec<Handle<ClientHandler>>,
    host_key_fingerprint: Option<String>,
    /// The target's own dispatch table for -R forwards opened on the returned
    /// connection — see `RemoteForwards`'s doc comment. Threaded through
    /// exactly like `host_key_fingerprint`: `open_hop` hands one back for
    /// every hop, and only the last hop's is kept, since a -R tunnel is
    /// always opened on the connection `dial_chain` returns, never a jump
    /// hop passed through on the way there.
    remote_forwards: RemoteForwards,
    /// The target's own address and login — the last entry of `hops`, not
    /// necessarily the first hop this machine dialed. `create_tunnel` checks
    /// a tunnel request against this before reusing the connection for it.
    dial_host: String,
    dial_port: u16,
    user: String,
}

/// Originator a `direct-tcpip` open request reports to the jump host, which
/// only logs it: libssh2's default, i.e. what the ssh2 path's
/// `channel_direct_tcpip(host, port, None)` sends today.
const DIRECT_TCPIP_ORIGINATOR: (&str, u32) = ("127.0.0.1", 22);

/// Bound on each channel open and authentication within a ProxyJump chain —
/// the 30 s `sess.set_timeout(30_000)` puts on every blocking libssh2 call on
/// the ssh2 path, so a stalled hop fails the same way instead of hanging the
/// connect forever.
const CHAIN_STEP_TIMEOUT: Duration = Duration::from_secs(30);

/// Bound on each hop's handshake within a ProxyJump chain: the same 30 s plus
/// the 120 s `known_hosts::verify` already gives the user to answer a
/// host-key prompt from inside `check_server_key`, so a slow answer is never
/// cut short.
const CHAIN_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30 + 120);

/// The host key type (as `known_hosts` stores it) a negotiated algorithm
/// presents. Every RSA signature variant is the one `ssh-rsa` key.
fn host_key_type(alg: &russh::keys::Algorithm) -> &str {
    match alg {
        russh::keys::Algorithm::Rsa { .. } => "ssh-rsa",
        other => other.as_str(),
    }
}

/// `default` with the algorithms for the `pinned` key types moved to the front,
/// each group in its original order. The server takes the first algorithm in
/// this list that it also supports, so a server that still has a key of a
/// pinned type presents that key, the one the user already trusted. A server
/// that has none falls through to the rest of the list.
fn host_key_order(default: &[russh::keys::Algorithm], pinned: &[String]) -> Vec<russh::keys::Algorithm> {
    let (mut ordered, rest): (Vec<_>, Vec<_>) = default
        .iter()
        .cloned()
        .partition(|alg| pinned.iter().any(|p| p == host_key_type(alg)));
    ordered.extend(rest);
    ordered
}

/// The russh client configuration for one hop, which asks the server for the
/// host key types `pinned` for that hop first.
fn client_config(pinned: &[String]) -> Arc<client::Config> {
    let defaults = russh::Preferred::default();
    Arc::new(client::Config {
        preferred: russh::Preferred {
            key: std::borrow::Cow::Owned(host_key_order(&defaults.key, pinned)),
            ..defaults
        },
        nodelay: true,
        // Built into the transport, unlike ssh2's `spawn_exec_keepalive_thread` —
        // no extra thread needed to keep this connection alive until logout.
        // Every hop of a chain runs its own, the way ssh2 keeps a keepalive
        // thread per jump session.
        keepalive_interval: Some(Duration::from_secs(15)),
        ..Default::default()
    })
}

/// Await `fut`, bounded by `limit` when there is one.
async fn within<T>(
    limit: Option<Duration>,
    what: &str,
    fut: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, String> {
    match limit {
        None => fut.await,
        Some(limit) => tokio::time::timeout(limit, fut)
            .await
            .map_err(|_| format!("{what} timed out after {}s", limit.as_secs()))?,
    }
}

/// How a hop's SSH connection is carried.
enum HopTransport {
    /// A TCP connection this machine dials itself.
    Direct,
    /// A `direct-tcpip` channel the previous hop opened to this one.
    Tunnel(russh::Channel<client::Msg>),
}

/// Handshake with and authenticate one hop over `transport`, returning its
/// session and the host key fingerprint it presented. `bounded` applies the
/// chain timeouts above; a lone direct connection runs unbounded, exactly as
/// `connect` always has.
async fn open_hop(
    config: Arc<client::Config>,
    hop: HopSpec<'_>,
    transport: HopTransport,
    bounded: bool,
    app: &AppHandle,
    session_id: &str,
) -> Result<(Handle<ClientHandler>, Option<String>, RemoteForwards), String> {
    let fingerprint_out = Arc::new(std::sync::Mutex::new(None));
    let remote_forwards = RemoteForwards::default();
    let handler = ClientHandler {
        app: app.clone(),
        session_id: session_id.to_string(),
        host: hop.host.to_string(),
        port: hop.port,
        tunneled: matches!(transport, HopTransport::Tunnel(_)),
        fingerprint_out: fingerprint_out.clone(),
        remote_forwards: remote_forwards.clone(),
    };
    let handshake = async move {
        let connected = match transport {
            HopTransport::Direct => client::connect(config, (hop.host, hop.port), handler).await,
            // `into_stream` gives the channel's read and write sides separate
            // owners with no lock between them, so the nested session's writes
            // never queue behind a pending read. The channel itself is the
            // next hop's transport — no loopback listener, no piping threads.
            HopTransport::Tunnel(channel) => {
                client::connect_stream(config, channel.into_stream(), handler).await
            }
        };
        connected.map_err(|e| e.to_string())
    };
    let mut handle = within(
        bounded.then_some(CHAIN_HANDSHAKE_TIMEOUT),
        "SSH handshake",
        handshake,
    )
    .await?;
    within(
        bounded.then_some(CHAIN_STEP_TIMEOUT),
        "Authentication",
        auth::authenticate(&mut handle, hop.user, hop.password, hop.private_key, app, session_id),
    )
    .await?;
    let fingerprint = fingerprint_out.lock().unwrap_or_else(|p| p.into_inner()).clone();
    Ok((handle, fingerprint, remote_forwards))
}

/// Dial `hops` in order and return the authenticated session to the last.
/// The first is dialed over TCP from this machine; each later one through a
/// `direct-tcpip` channel opened on the session before it, which then carries
/// that hop's entire SSH connection. Every hop is host-key checked and
/// authenticated before anything is dialed through it. A single hop is a
/// plain direct connection, identical to what `connect` has always done.
async fn dial_chain(
    hops: &[HopSpec<'_>],
    app: &AppHandle,
    session_id: &str,
) -> Result<DialedChain, String> {
    let (first, rest) = hops
        .split_first()
        .ok_or_else(|| "No host to connect to.".to_string())?;
    // hops is never empty here, so this is always the target — the last hop,
    // whether or not there's a jump chain in front of it.
    let target = hops.last().expect("split_first already confirmed hops is non-empty");
    // Each hop has its own host keys, so each asks for its own pinned types.
    let config_for = |hop: &HopSpec<'_>| {
        client_config(&known_hosts::pinned_key_types(app, hop.host, hop.port))
    };
    let chained = !rest.is_empty();
    let total = hops.len();

    let (mut handle, mut host_key_fingerprint, mut remote_forwards) =
        open_hop(config_for(first), *first, HopTransport::Direct, chained, app, session_id)
            .await
            .map_err(|e| describe_hop_error(chained, first, 1, total, &e))?;
    let mut jumps = Vec::with_capacity(rest.len());

    for (i, hop) in rest.iter().enumerate() {
        let step = async {
            let channel = within(
                Some(CHAIN_STEP_TIMEOUT),
                "Opening the forwarding channel",
                async {
                    handle
                        .channel_open_direct_tcpip(
                            hop.host,
                            u32::from(hop.port),
                            DIRECT_TCPIP_ORIGINATOR.0,
                            DIRECT_TCPIP_ORIGINATOR.1,
                        )
                        .await
                        .map_err(|e| format!("the previous hop could not open a channel to it: {e}"))
                },
            )
            .await?;
            open_hop(config_for(hop), *hop, HopTransport::Tunnel(channel), true, app, session_id).await
        };
        match step.await {
            Ok((next, fingerprint, forwards)) => {
                jumps.push(std::mem::replace(&mut handle, next));
                host_key_fingerprint = fingerprint;
                remote_forwards = forwards;
            }
            Err(e) => {
                // Tear the partial chain down from its root: closing the first
                // hop's TCP connection ends every session tunneled through it,
                // including a handshake a timeout abandoned mid-flight, whose
                // task would otherwise hold its tunnel — and so every jump
                // host behind it — open.
                let root = jumps.first().unwrap_or(&handle);
                let _ = root.disconnect(russh::Disconnect::ByApplication, "", "").await;
                return Err(describe_hop_error(true, hop, i + 2, total, &e));
            }
        }
    }

    Ok(DialedChain {
        handle,
        jumps,
        host_key_fingerprint,
        remote_forwards,
        dial_host: target.host.to_string(),
        dial_port: target.port,
        user: target.user.to_string(),
    })
}

/// Name the hop an error came from, when there is more than one. A direct
/// connection's errors read exactly as they always have.
fn describe_hop_error(chained: bool, hop: &HopSpec<'_>, n: usize, total: usize, err: &str) -> String {
    if chained {
        format!("{}@{}:{} (hop {n} of {total}): {err}", hop.user, hop.host, hop.port)
    } else {
        err.to_string()
    }
}

/// Run one command to completion on its own channel and return its raw
/// stdout, discarding stderr/exit code — used only for the OS/root probes at
/// connect time, where `SshExecConn::detect_os`/`detect_root`'s ssh2
/// equivalent does the same "best-effort, ignore failures" thing.
async fn run_probe(handle: &Handle<ClientHandler>, command: &str) -> Option<String> {
    let mut ch = handle.channel_open_session().await.ok()?;
    ch.exec(true, command.as_bytes()).await.ok()?;
    let mut out = Vec::new();
    loop {
        match ch.wait().await {
            Some(ChannelMsg::Data { data }) => out.extend_from_slice(&data),
            Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => break,
            Some(_) => {}
        }
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// Read the output of `uname -s; id -u`: the OS, if it is one `uname` names,
/// and whether the login is root. The uid is the last line, so anything a shell
/// startup file prints first does not hide it.
fn parse_host_probe(out: &str) -> (Option<RemoteOs>, bool) {
    let uid = out.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or_default();
    (classify_os_from_uname(out), classify_is_root(uid))
}

/// The remote OS (unless `fixed_os` already says) and whether the login is
/// root, in one command where the host has `uname`.
async fn probe_host(handle: &Handle<ClientHandler>, fixed_os: Option<RemoteOs>) -> (RemoteOs, bool) {
    match fixed_os {
        Some(RemoteOs::Windows) => return (RemoteOs::Windows, false),
        Some(os) => {
            let out = run_probe(handle, "id -u").await.unwrap_or_default();
            return (os, parse_host_probe(&out).1);
        }
        None => {}
    }
    let out = run_probe(handle, "uname -s; id -u").await.unwrap_or_default();
    if let (Some(os), is_root) = parse_host_probe(&out) {
        return (os, is_root);
    }
    if let Some(os) = run_probe(handle, "ver").await.and_then(|s| classify_os_from_ver(&s)) {
        return (os, false);
    }
    // No `uname` and not Windows: treated as Linux, with whatever `id` said.
    (RemoteOs::Linux, parse_host_probe(&out).1)
}

/// Open the channel `latency()` pings.
async fn open_ping(handle: &Handle<ClientHandler>) -> Option<PingChannel> {
    let channel = handle.channel_open_session().await.ok()?;
    channel.exec(false, &b"cat"[..]).await.ok()?;
    Some(PingChannel { channel, echoed: 0 })
}

/// Read one exec channel to completion, matching ssh2's `exec_command_full`
/// shape (stdout, stderr, exit code) so the sudo-fallback logic above can be
/// shared verbatim between backends.
/// How long to wait, after a command's output has ended, for its exit status
/// and the channel close that follow it.
const EXIT_STATUS_GRACE: Duration = Duration::from_secs(5);

async fn read_command_channel(channel: &mut russh::Channel<client::Msg>) -> CmdOutput {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut code: i32 = -1;
    let mut eof = false;
    loop {
        // sshd sends the exit status AFTER the channel's EOF, then closes. Stopping
        // at EOF loses it for any command quiet enough to be done by then (chmod,
        // mkdir, mv, rm), which would then look like a failure with code -1. Read
        // on to the close, but do not trust a server that never sends one.
        let next = if eof {
            match tokio::time::timeout(EXIT_STATUS_GRACE, channel.wait()).await {
                Ok(msg) => msg,
                Err(_) => break,
            }
        } else {
            channel.wait().await
        };
        match next {
            Some(ChannelMsg::Data { data }) => stdout.extend_from_slice(&data),
            Some(ChannelMsg::ExtendedData { data, .. }) => stderr.extend_from_slice(&data),
            Some(ChannelMsg::ExitStatus { exit_status }) => code = exit_status as i32,
            Some(ChannelMsg::Eof) => eof = true,
            Some(ChannelMsg::Close) | None => break,
            Some(_) => {}
        }
    }
    CmdOutput {
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        code,
    }
}

/// Parse a profile's `proxy_jump` string (`user@host:port,user@host:port`)
/// into dial order: the first hop in the result is the one this machine dials
/// itself. The string reads back to front — its LAST entry is dialed first,
/// each earlier one through the one after it, and the target through its first
/// entry — which is how `establish_session` has always read it, and why
/// `wireguard::resolve_first_hop` rewrites the last entry. A hop with no user
/// is `root`, one with no (or an unparseable) port is 22.
///
/// Jump hops carry no password or key file: they authenticate through the
/// agent or keyboard-interactive only, exactly as they did on ssh2.
pub(crate) fn parse_proxy_jump(spec: &str) -> Vec<JumpHop> {
    let mut hops: Vec<JumpHop> = spec
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let (user, host_part) = match entry.find('@') {
                Some(at) => (&entry[..at], &entry[at + 1..]),
                None => ("root", entry),
            };
            let (host, port) = match host_part.find(':') {
                Some(colon) => (&host_part[..colon], host_part[colon + 1..].parse().unwrap_or(22)),
                None => (host_part, 22),
            };
            JumpHop {
                host: host.to_string(),
                port,
                user: user.to_string(),
                password: None,
                private_key: None,
            }
        })
        .collect();
    hops.reverse();
    hops
}

/// Where and as whom to connect — the target, after any WireGuard rewrite.
pub struct DialTarget<'a> {
    pub ip: &'a str,
    pub port: u16,
    pub user: &'a str,
    pub password: Option<&'a str>,
    pub private_key: Option<&'a str>,
    /// The profile's `proxy_jump` string, as `wireguard::resolve_first_hop`
    /// returned it. See `parse_proxy_jump` for how it is read.
    pub proxy_jump: Option<&'a str>,
}

impl RusshExecConn {
    /// Dial and authenticate a connection to `target`, through its ProxyJump
    /// chain if it has one. `probe` runs the OS/root detection and opens the
    /// persistent latency channel — what a session's primary connection wants.
    /// A connection that only carries a tunnel, a log stream or one fleet
    /// command passes `false` and skips those round trips.
    pub async fn dial(
        target: &DialTarget<'_>,
        app: &AppHandle,
        session_id: &str,
        fixed_os: Option<RemoteOs>,
        probe: bool,
    ) -> Result<Self, String> {
        let jumps = target.proxy_jump.map(parse_proxy_jump).unwrap_or_default();
        let hops: Vec<HopSpec<'_>> = jumps
            .iter()
            .map(HopSpec::from)
            .chain(std::iter::once(HopSpec {
                host: target.ip,
                port: target.port,
                user: target.user,
                password: target.password,
                private_key: target.private_key,
            }))
            .collect();
        Self::from_chain(dial_chain(&hops, app, session_id).await?, fixed_os, probe).await
    }

    /// Dial and authenticate a direct connection. `ip`/`port` are the
    /// already-resolved dial target (post-WireGuard-rewrite).
    #[allow(dead_code)] // The app goes through `dial`; the live tests use this one.
    pub async fn connect(
        ip: &str,
        port: u16,
        user: &str,
        password: Option<&str>,
        private_key: Option<&str>,
        app: &AppHandle,
        session_id: &str,
        fixed_os: Option<RemoteOs>,
    ) -> Result<Self, String> {
        let target = HopSpec { host: ip, port, user, password, private_key };
        Self::from_chain(dial_chain(&[target], app, session_id).await?, fixed_os, true).await
    }

    /// `connect`, but reaching the target through `jump_chain` — ProxyJump.
    /// `jump_chain` is in dial order: its first hop is dialed directly from
    /// this machine (so it is the hop `wireguard::resolve_first_hop` rewrites),
    /// each later hop through a `direct-tcpip` channel on the one before it,
    /// and the target through the last. Each such channel is handed to
    /// `russh::client::connect_stream` as the next session's transport.
    ///
    /// Every hop, jump hosts included, goes through `ClientHandler`'s host-key
    /// check under its own host:port before any credential is sent to it; see
    /// `skips_host_key_check` for the one exemption, which only the first hop
    /// can qualify for. `host_key_fingerprint` is the target's. The jump
    /// sessions live exactly as long as the returned connection. An empty
    /// `jump_chain` is exactly `connect`. `parse_proxy_jump` produces a
    /// `jump_chain` from a profile's string.
    #[allow(dead_code)] // The app goes through `dial`; the live tests use this one.
    pub async fn connect_via_jumps(
        jump_chain: &[JumpHop],
        ip: &str,
        port: u16,
        user: &str,
        password: Option<&str>,
        private_key: Option<&str>,
        app: &AppHandle,
        session_id: &str,
        fixed_os: Option<RemoteOs>,
    ) -> Result<Self, String> {
        let hops: Vec<HopSpec<'_>> = jump_chain
            .iter()
            .map(HopSpec::from)
            .chain(std::iter::once(HopSpec { host: ip, port, user, password, private_key }))
            .collect();
        Self::from_chain(dial_chain(&hops, app, session_id).await?, fixed_os, true).await
    }

    /// Everything after authentication — the OS/root probes and the
    /// persistent latency channel when `probe` — done the same way whether the
    /// session was dialed directly or through jump hosts. Without them the OS
    /// is `fixed_os` or Linux, and the login is assumed not to be root.
    async fn from_chain(chain: DialedChain, fixed_os: Option<RemoteOs>, probe: bool) -> Result<Self, String> {
        let handle = Arc::new(chain.handle);
        let (remote_os, is_root, ping, spares) = if probe {
            // All at once: each is a channel of its own, so together they take
            // as long as the slowest one, not the sum. The terminal then opens
            // on one of the spares without a round trip. In order of need, as a
            // server short on sessions refuses the later ones; losing the
            // latency reading or a spare is not a reason to fail the connect.
            let ((remote_os, is_root), ping, a, b) = tokio::join!(
                probe_host(&handle, fixed_os),
                open_ping(&handle),
                handle.channel_open_session(),
                handle.channel_open_session(),
            );
            let ready = [a, b].into_iter().filter_map(Result::ok).collect();
            (
                remote_os,
                is_root,
                ping.map(|p| Arc::new(tokio::sync::Mutex::new(p))),
                Some(Arc::new(std::sync::Mutex::new(Spares { ready, ..Default::default() }))),
            )
        } else {
            (fixed_os.unwrap_or(RemoteOs::Linux), false, None, None)
        };

        Ok(Self {
            handle,
            remote_os,
            is_root,
            sudo_password: PasswordSlot::default(),
            gate: None,
            host_key_fingerprint: chain.host_key_fingerprint,
            ping,
            spares,
            sftp: files::SftpSlot::default(),
            remote_forwards: chain.remote_forwards,
            dial_host: chain.dial_host,
            dial_port: chain.dial_port,
            user: chain.user,
            _jumps: Arc::new(chain.jumps),
        })
    }

    /// A session channel to run something on: a spare when one is ready, else
    /// opened now. Either way the spares are topped up in the background.
    pub(crate) async fn session_channel(&self) -> Result<russh::Channel<client::Msg>, russh::Error> {
        let Some(spares) = &self.spares else {
            return self.handle.channel_open_session().await;
        };
        while let Some(mut channel) = Self::take_spare(spares) {
            if is_open(&mut channel).await {
                self.refill_spares(spares);
                return Ok(channel);
            }
        }
        let mut retries = REFUSED_RETRIES;
        loop {
            match self.handle.channel_open_session().await {
                Ok(channel) => {
                    self.refill_spares(spares);
                    return Ok(channel);
                }
                Err(e) => {
                    // At the server's session limit a refill can have won the
                    // last slot from this open.
                    if let Some(channel) = Self::spare_in_flight(spares).await {
                        return Ok(channel);
                    }
                    if retries == 0 || !matches!(e, russh::Error::ChannelOpenFailure(_)) {
                        return Err(e);
                    }
                    retries -= 1;
                    tokio::time::sleep(REFUSED_PAUSE).await;
                }
            }
        }
    }

    /// The next spare to become ready, for as long as any is being opened.
    async fn spare_in_flight(spares: &SpareSlot) -> Option<russh::Channel<client::Msg>> {
        let settled = spares.lock().unwrap_or_else(|p| p.into_inner()).settled.clone();
        loop {
            let next = settled.notified();
            {
                let mut s = spares.lock().unwrap_or_else(|p| p.into_inner());
                if !s.ready.is_empty() || s.opening == 0 {
                    return s.ready.pop();
                }
            }
            next.await;
        }
    }

    fn take_spare(spares: &SpareSlot) -> Option<russh::Channel<client::Msg>> {
        spares.lock().unwrap_or_else(|p| p.into_inner()).ready.pop()
    }

    fn refill_spares(&self, spares: &SpareSlot) {
        let missing = {
            let mut s = spares.lock().unwrap_or_else(|p| p.into_inner());
            let missing = SPARE_CHANNELS.saturating_sub(s.ready.len() + s.opening);
            s.opening += missing;
            missing
        };
        for _ in 0..missing {
            let (handle, spares) = (self.handle.clone(), spares.clone());
            tokio::spawn(async move {
                let opened = handle.channel_open_session().await;
                let mut s = spares.lock().unwrap_or_else(|p| p.into_inner());
                s.opening -= 1;
                // Refused means the host is at its limit: do without.
                s.ready.extend(opened);
                s.settled.notify_waiters();
            });
        }
    }

    /// Open an interactive PTY on this connection — a second channel
    /// alongside the exec/ping channels, not a second dial. Used for the
    /// primary session's terminal so a connection that already succeeded via
    /// this backend doesn't also need an ssh2 connection just for the PTY.
    ///
    /// `Channel::wait()` (reading) needs `&mut self`, while `data_bytes`/
    /// `window_change` (writing) only need `&self` — sharing one channel
    /// behind a lock so both call sites could reach it would mean a queued
    /// keystroke waits for the lock a long-pending `wait()` is holding,
    /// recreating the exact lock-contention bug this migration exists to
    /// fix. Instead, one task owns the channel outright for its whole life —
    /// this is russh's own recommended shape, matching its
    /// `client_exec_interactive` example — and `send_input`/`resize` just
    /// enqueue onto an unbounded mpsc the same task also selects on, so a
    /// write is never blocked behind an in-flight read.
    pub async fn open_pty(
        &self,
        app_handle: AppHandle,
        session_id: String,
    ) -> Result<RusshPtySession, String> {
        let mut channel = self.session_channel().await.map_err(|e| e.to_string())?;
        channel
            .request_pty(false, "xterm-256color", 80, 24, 0, 0, &[])
            .await
            .map_err(|e| e.to_string())?;
        channel.request_shell(false).await.map_err(|e| e.to_string())?;

        let (input_tx, mut input_rx) = tokio::sync::mpsc::unbounded_channel::<PtyCommand>();

        tokio::spawn(async move {
            let event_name = format!("ssh-output:{}", session_id);
            let error_event = format!("ssh-error:{}", session_id);
            // Bytes of a UTF-8 sequence split across two `Data` messages are
            // carried over rather than decoded into replacement characters —
            // the same fix already made for the ssh2 reader, and needed here
            // for the same reason: the transport chunks bytes with no regard
            // for character boundaries.
            let mut pending: Vec<u8> = Vec::new();
            // The message `drain_output` stopped at, handled on the next pass.
            let mut carried: Option<Option<ChannelMsg>> = None;
            loop {
                let has_carried = carried.is_some();
                tokio::select! {
                    cmd = input_rx.recv(), if !has_carried => {
                        match cmd {
                            Some(PtyCommand::Input(bytes)) => {
                                if channel.data_bytes(bytes).await.is_err() {
                                    break;
                                }
                            }
                            Some(PtyCommand::Resize(cols, rows)) => {
                                let _ = channel.window_change(cols, rows, 0, 0).await;
                            }
                            // Sender dropped — close_ssh_session/disconnect_all
                            // removed this session's entry from AppState.
                            None => break,
                        }
                    }
                    msg = async {
                        match carried.take() {
                            Some(msg) => msg,
                            None => channel.wait().await,
                        }
                    } => {
                        match msg {
                            Some(ChannelMsg::Data { data })
                            | Some(ChannelMsg::ExtendedData { data, .. }) => {
                                pending.extend_from_slice(&data);
                                carried = drain_output(&mut channel, &mut pending).await;
                                let complete = crate::ssh_client::utf8_complete_len(&pending);
                                if complete > 0 {
                                    let chunk = String::from_utf8_lossy(&pending[..complete]).into_owned();
                                    pending.drain(..complete);
                                    let _ = app_handle.emit(&event_name, chunk);
                                }
                            }
                            // The shell ended: quiet, no error for a clean `exit`.
                            Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) => {
                                if !pending.is_empty() {
                                    let _ = app_handle.emit(&event_name, String::from_utf8_lossy(&pending).into_owned());
                                }
                                break;
                            }
                            // The channel's message stream ended with no Eof or
                            // Close first: the transport itself is gone (network
                            // loss, keepalive timeout, the server dropping us).
                            // The UI's reconnect banner is driven by this event.
                            // Not reported when the session was closed on
                            // purpose, which drops `input_rx`'s senders too.
                            None => {
                                if !pending.is_empty() {
                                    let _ = app_handle.emit(&event_name, String::from_utf8_lossy(&pending).into_owned());
                                }
                                if !input_rx.is_closed() {
                                    let _ = app_handle.emit(&error_event, "Connection lost".to_string());
                                }
                                break;
                            }
                            Some(_) => {}
                        }
                    }
                }
            }
            // Dropping a `Channel` does not close it on the server: without
            // this, closing a split pane would leave its shell running until
            // the whole connection ended.
            let _ = channel.close().await;
        });

        Ok(RusshPtySession { input_tx })
    }

    /// Run `command` on a channel of its own and stream what it prints to the
    /// `log-stream:<stream_id>` event until it ends or the returned handle is
    /// dropped. The stream is one more channel on this connection, not a
    /// connection of its own.
    ///
    /// `elevate` runs it under sudo. With a password (the argument, else this
    /// connection's), the channel has no PTY — so the password written to
    /// stdin is not echoed into the log — and `sudo -S` reads it; without one
    /// it relies on passwordless sudo (`-n`), which never prompts, so a PTY is
    /// fine and keeps `tail`/`journalctl` line-buffered.
    ///
    /// `on_end` runs once the reader stops for good, on every path (the
    /// command ending, a lost connection, or the handle being dropped). The
    /// UI is told with a final `__EOF__` payload unless it was the one to stop
    /// the stream.
    pub async fn open_log_stream(
        &self,
        app: AppHandle,
        stream_id: String,
        command: &str,
        elevate: bool,
        sudo_password: Option<&str>,
        on_end: impl FnOnce() + Send + 'static,
    ) -> Result<LogStream, String> {
        let mut channel = self.session_channel().await.map_err(|e| e.to_string())?;

        let mut password = sudo_password.map(str::to_string).or_else(|| self.sudo_password());
        // Following a log is a read: no confirmation, but sudo may still need
        // the password.
        if elevate && password.is_none() {
            if let Some(gate) = &self.gate {
                if !self.sudo_needs_no_password().await {
                    // Unanswered or refused leaves `sudo -n`, whose own
                    // message then ends up in the log view.
                    let check = |pw| self.check_sudo_password(pw);
                    password = gate.password(command, None, true, check).await.ok().flatten();
                }
            }
        }
        match (elevate, password.as_deref()) {
            (true, Some(pw)) => {
                // On a pty, and not a bare exec channel. Without one nothing
                // tells the command the channel is gone: sshd just closes its
                // pipes, so an idle `journalctl -f` (or a `tail -f` on a quiet
                // file, on older tails) keeps running as root until it next
                // writes - for ever, if the log is quiet. With one, closing the
                // channel hangs up the terminal and the whole command goes.
                //
                // A pty echoes what it is sent, though, which would put the
                // password in the log. So echo is switched off first, on the
                // server, and the password is held back until sudo itself asks
                // for it (its prompt is the marker below). If echo cannot be
                // switched off, no password is ever sent. When sudo needs no
                // password (cached, or passwordless) it is not sent one.
                let cmd = shell_escape(command);
                let inner = format!(
                    "stty -echo || exit 1; \
                     if sudo -n true 2>/dev/null; then printf '{SUDO_READY_MARKER}\\n'; exec sudo -n -- sh -c {cmd}; fi; \
                     exec sudo -S -p '{SUDO_PROMPT_MARKER}' -- sh -c {cmd}"
                );
                channel
                    .request_pty(false, "xterm-256color", 200, 50, 0, 0, &[])
                    .await
                    .map_err(|e| e.to_string())?;
                channel
                    .exec(true, format!("sh -c {}", shell_escape(&inner)).as_bytes())
                    .await
                    .map_err(|e| e.to_string())?;
                match wait_for_sudo(&mut channel).await {
                    Ok(true) => {
                        // The trailing ^D ends sudo's input if it asks again (a
                        // wrong password), so it fails and the stream ends
                        // instead of waiting for a password that will not come.
                        channel
                            .data_bytes(format!("{}\n\u{4}", pw).into_bytes())
                            .await
                            .map_err(|e| e.to_string())?;
                    }
                    Ok(false) => {}
                    Err(e) => {
                        let _ = channel.close().await;
                        return Err(e);
                    }
                }
            }
            (true, None) => {
                let wrapped = format!("sudo -n -- sh -c {}", shell_escape(command));
                channel
                    .request_pty(false, "xterm-256color", 200, 50, 0, 0, &[])
                    .await
                    .map_err(|e| e.to_string())?;
                channel.exec(true, wrapped.as_bytes()).await.map_err(|e| e.to_string())?;
            }
            (false, _) => {
                channel
                    .request_pty(false, "xterm-256color", 200, 50, 0, 0, &[])
                    .await
                    .map_err(|e| e.to_string())?;
                channel.exec(true, command.as_bytes()).await.map_err(|e| e.to_string())?;
            }
        }

        let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
        // The stream owns the connection for as long as it runs, so one dialed
        // just for it (jump hosts included) lives exactly that long.
        let connection = self.clone();
        tokio::spawn(async move {
            let _connection = connection;
            let event_name = format!("log-stream:{}", stream_id);
            let mut pending: Vec<u8> = Vec::new();
            let mut stopped_by_caller = false;
            let mut carried: Option<Option<ChannelMsg>> = None;
            loop {
                tokio::select! {
                    // Resolves (with Err) when the handle is dropped.
                    _ = &mut stop_rx => {
                        stopped_by_caller = true;
                        break;
                    }
                    msg = async {
                        match carried.take() {
                            Some(msg) => msg,
                            None => channel.wait().await,
                        }
                    } => match msg {
                        Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                            pending.extend_from_slice(&data);
                            carried = drain_output(&mut channel, &mut pending).await;
                            let complete = crate::ssh_client::utf8_complete_len(&pending);
                            if complete > 0 {
                                let chunk = String::from_utf8_lossy(&pending[..complete]).into_owned();
                                pending.drain(..complete);
                                let _ = app.emit(&event_name, chunk);
                            }
                        }
                        Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => break,
                        Some(_) => {}
                    },
                }
            }
            if !pending.is_empty() {
                let _ = app.emit(&event_name, String::from_utf8_lossy(&pending).into_owned());
            }
            if !stopped_by_caller {
                let _ = app.emit(&event_name, "__EOF__");
            }
            // Dropping a `Channel` does not close it on the server, and the
            // command (`tail -f`, `journalctl -f`) would run on after the
            // stream was stopped, so close it explicitly.
            let _ = channel.close().await;
            on_end();
        });

        Ok(LogStream { _stop: stop_tx })
    }

    /// Say goodbye to the server: an SSH disconnect on the target and then on
    /// each jump host (last-dialed first), which ends every channel riding on
    /// them — PTYs, log streams, tunnels. Used on app exit, where there is no
    /// time to let each task close its own channel. Errors are ignored: the
    /// connection may already be gone.
    ///
    /// Returns once each goodbye is on the wire, not merely queued: the process
    /// is about to exit, and would take a queued one with it. A host that has
    /// stopped answering can hold that up, so callers bound the wait.
    pub async fn disconnect(&self) {
        for hop in std::iter::once(&*self.handle).chain(self._jumps.iter().rev()) {
            let _ = hop.disconnect(russh::Disconnect::ByApplication, "", "").await;
            // The session's task ends right after writing it.
            while !hop.is_closed() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    }

    /// Mirrors `SshExecConn::set_sudo_password` — called on the freshly
    /// connected, not-yet-shared value, before it's stored for the session.
    pub fn set_sudo_password(&mut self, pw: Option<String>) {
        self.put_sudo_password(pw);
    }

    /// Put this connection's privileged changes behind the UI's dialog. Called
    /// with `set_sudo_password`, before the connection is shared.
    pub fn set_sudo_gate(&mut self, app: AppHandle, session_id: &str, profile_id: Option<String>) {
        let host = format!("{}@{}", self.user, self.dial_host);
        self.gate = Some(Arc::new(SudoGate::new(app, session_id.to_string(), profile_id, host, self.sudo_password.clone())));
    }

    /// This connection's handle and remote-forward dispatch table, for
    /// `russh_tunnel.rs` to open an additional tunnel channel on the SAME
    /// dial rather than a new one — exec, PTY, and now tunnels are all just
    /// more channels on one connection. `russh_tunnel`'s functions are generic
    /// over `client::Handler`, so they take this exact type without needing
    /// to know anything about `ClientHandler` beyond its existing bound.
    ///
    /// The third value keeps this connection's jump hosts alive: a tunnel
    /// holds `Arc<Handle>` clones, which keep the target session up, but the
    /// jump sessions it is carried over belong to this value, not to the
    /// handle. A tunnel that outlives the session that created it (closing a
    /// session does not stop its tunnels) must own them too.
    pub fn tunnel_handle(
        &self,
    ) -> (Arc<Handle<ClientHandler>>, RemoteForwards, Arc<dyn std::any::Any + Send + Sync>) {
        (self.handle.clone(), self.remote_forwards.clone(), self._jumps.clone())
    }

    /// Whether this connection was dialed to `ip:port` as `user`. A tunnel
    /// request names its own ip/user/port independently of `session_id` (the
    /// ssh2 fallback dials fresh with them every time and never had a reason
    /// to check), so before reusing this connection for a tunnel, confirm
    /// it's actually a connection to the target the caller asked for, rather
    /// than trusting that `session_id` alone implies a match.
    pub fn dial_matches(&self, ip: &str, port: u16, user: &str) -> bool {
        self.dial_host == ip && self.dial_port == port && self.user == user
    }

    pub async fn exec_command_full(&self, command: &str) -> Result<CmdOutput, String> {
        let mut channel = self.session_channel().await.map_err(|e| e.to_string())?;
        channel
            .exec(true, command.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        Ok(read_command_channel(&mut channel).await)
    }

    fn lenient(r: CmdOutput) -> Result<String, String> {
        if r.code == 0 || !r.stdout.trim().is_empty() {
            Ok(r.stdout)
        } else if !r.stderr.trim().is_empty() {
            Err(r.stderr.trim().to_string())
        } else {
            Err(format!("Command failed (exit {})", r.code))
        }
    }

    pub async fn exec_command(&self, command: &str) -> Result<String, String> {
        Self::lenient(self.exec_command_full(command).await?)
    }

    /// Run a `sudo -S` command line, typing `pw` into it. No PTY, so the
    /// password isn't echoed into captured output.
    async fn exec_with_stdin_password(&self, wrapped: &str, pw: &str) -> Result<CmdOutput, String> {
        let mut channel = self.session_channel().await.map_err(|e| e.to_string())?;
        channel
            .exec(true, wrapped.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        channel
            .data_bytes(format!("{}\n", pw).into_bytes())
            .await
            .map_err(|e| e.to_string())?;
        channel.eof().await.map_err(|e| e.to_string())?;
        Ok(read_command_channel(&mut channel).await)
    }

    /// Same `sudo -S -p '' -- sh -c …` shape as
    /// `SshExecConn::exec_sudo_with_password`, including the same stderr
    /// sniffing for a rejected password.
    async fn exec_sudo_with_password(&self, command: &str, pw: &str) -> Result<CmdOutput, String> {
        let wrapped = format!("sudo -S -p '' -- sh -c {}", shell_escape(command));
        let out = self.exec_with_stdin_password(&wrapped, pw).await?;
        if rejected_password(&out) {
            return Err(SUDO_PASSWORD_INCORRECT.to_string());
        }
        Ok(out)
    }

    /// Does sudo accept `pw`? `-v` only validates, so this is quick however
    /// long the command waiting on it takes; `-k` ignores cached credentials.
    async fn check_sudo_password(&self, pw: String) -> Result<bool, String> {
        let out = self.exec_with_stdin_password("sudo -k -S -p '' -v", &pw).await?;
        match out.code {
            0 => Ok(true),
            _ if rejected_password(&out) => Ok(false),
            code => Err(match out.stderr.trim() {
                "" => format!("sudo failed (exit {code})"),
                why => why.to_string(),
            }),
        }
    }

    /// Does sudo run for this login without asking for a password?
    async fn sudo_needs_no_password(&self) -> bool {
        matches!(self.exec_command_full("sudo -n true").await, Ok(o) if o.code == 0)
    }

    pub(crate) fn sudo_password(&self) -> Option<String> {
        self.sudo_password.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn put_sudo_password(&self, pw: Option<String>) {
        *self.sudo_password.lock().unwrap_or_else(|p| p.into_inner()) = pw;
    }

    /// Ask the user before something that changes the host runs with root
    /// rights. Nothing to do for a read, or for a connection with no UI behind
    /// it. A password typed into the dialog is in the session's slot after.
    async fn approve(&self, command: &str, intent: Intent<'_>, through_sudo: bool) -> Result<(), String> {
        let (Some(gate), Intent::Change(label)) = (&self.gate, intent) else {
            return Ok(());
        };
        let needs_password =
            through_sudo && self.sudo_password().is_none() && !self.sudo_needs_no_password().await;
        gate.confirm(label, command, needs_password, |pw| self.check_sudo_password(pw)).await
    }

    /// `sudo -n` first, then `sudo -S` with the session's password, asking for
    /// one when there is none or it is rejected.
    async fn run_sudo(&self, command: &str, intent: Intent<'_>) -> Result<CmdOutput, String> {
        self.approve(command, intent, true).await?;
        self.run_sudo_approved(command, intent == Intent::Read).await
    }

    async fn run_sudo_approved(&self, command: &str, is_read: bool) -> Result<CmdOutput, String> {
        let noninteractive = format!("sudo -n -- sh -c {}", shell_escape(command));
        let np = self.exec_command_full(&noninteractive).await?;
        // When sudo needs no password, a failure is the command's own: report
        // it rather than asking for a password and running the command again.
        if np.code == 0 || self.sudo_needs_no_password().await {
            return Ok(np);
        }

        let mut rejected: Option<String> = None;
        for _ in 0..3 {
            let unanswered = if rejected.is_some() { SUDO_PASSWORD_INCORRECT } else { SUDO_PASSWORD_REQUIRED };
            let cached = self.sudo_password().filter(|pw| rejected.as_ref() != Some(pw));
            let pw = match (cached, &self.gate) {
                (Some(pw), _) => Some(pw),
                (None, Some(gate)) => {
                    let check = |pw| self.check_sudo_password(pw);
                    gate.password(command, rejected.as_deref(), is_read, check).await?
                }
                (None, None) => None,
            };
            let Some(pw) = pw else {
                return Err(unanswered.to_string());
            };
            match self.exec_sudo_with_password(command, &pw).await {
                // With a UI there is someone to ask again.
                Err(e) if e == SUDO_PASSWORD_INCORRECT && self.gate.is_some() => rejected = Some(pw),
                result => return result,
            }
        }
        Err(SUDO_PASSWORD_INCORRECT.to_string())
    }

    /// Run as the login user, escalating only if that is refused for lack of
    /// privileges. A change that ends up running as root is confirmed first.
    pub(crate) async fn exec_elevated(&self, command: &str, intent: Intent<'_>) -> Result<CmdOutput, String> {
        if self.remote_os == RemoteOs::Windows {
            return self.exec_command_full(command).await;
        }
        if self.is_root {
            self.approve(command, intent, false).await?;
            return self.exec_command_full(command).await;
        }
        // A `sudo` typed into the command itself succeeds on the plain channel
        // wherever sudo is passwordless, so it is confirmed up front.
        let approved = matches!(intent, Intent::Change(_)) && invokes_sudo(command);
        if approved {
            self.approve(command, intent, true).await?;
        }
        let plain = self.exec_command_full(command).await?;
        if !looks_like_permission_failure(&plain) {
            return Ok(plain);
        }
        if approved {
            self.run_sudo_approved(command, false).await
        } else {
            self.run_sudo(command, intent).await
        }
    }

    async fn exec_auto(&self, command: &str, intent: Intent<'_>) -> Result<String, String> {
        Self::lenient(self.exec_elevated(command, intent).await?)
    }

    async fn exec_root(&self, command: &str, intent: Intent<'_>) -> Result<String, String> {
        if self.remote_os == RemoteOs::Windows {
            return self.exec_command(command).await;
        }
        if self.is_root {
            self.approve(command, intent, false).await?;
            return self.exec_command(command).await;
        }
        Self::lenient(self.run_sudo(command, intent).await?)
    }

    // The unsuffixed forms are for changes, so that a caller that says nothing
    // gets the confirmation; reads opt out with the `_read` forms.

    pub async fn exec_command_auto(&self, command: &str) -> Result<String, String> {
        self.exec_auto(command, Intent::Change(None)).await
    }

    pub async fn exec_command_auto_read(&self, command: &str) -> Result<String, String> {
        self.exec_auto(command, Intent::Read).await
    }

    /// `exec_command_auto` with a plain-words description for the dialog,
    /// shown if the command ends up running as root.
    pub async fn exec_command_auto_as(&self, command: &str, label: &str) -> Result<String, String> {
        self.exec_auto(command, Intent::Change(Some(label))).await
    }

    pub async fn exec_command_sudo(&self, command: &str) -> Result<String, String> {
        self.exec_root(command, Intent::Change(None)).await
    }

    pub async fn exec_command_sudo_read(&self, command: &str) -> Result<String, String> {
        self.exec_root(command, Intent::Read).await
    }

    /// `exec_command_sudo` with a plain-words description for the dialog.
    pub async fn exec_command_sudo_as(&self, command: &str, label: &str) -> Result<String, String> {
        self.exec_root(command, Intent::Change(Some(label))).await
    }

    /// For buttons that destroy something whether or not root is involved
    /// (killing a process): always confirmed, once, then run like `_auto`.
    pub async fn exec_command_confirmed(&self, command: &str, label: &str) -> Result<String, String> {
        if let Some(gate) = &self.gate {
            gate.confirm(Some(label), command, false, |pw| self.check_sudo_password(pw)).await?;
        }
        // Already confirmed, so escalation only has to get the password.
        Self::lenient(self.exec_elevated(command, Intent::Read).await?)
    }

    /// Ask before a change that runs as the login user. `what` is shown in the
    /// dialog in place of the script that will run. Never escalates.
    pub async fn confirm_change(&self, what: &str, label: &str) -> Result<(), String> {
        match &self.gate {
            // A root login runs everything as root, so say so.
            Some(gate) if self.is_root => gate.confirm(Some(label), what, false, |pw| self.check_sudo_password(pw)).await,
            Some(gate) => gate.confirm_unprivileged(label, what).await,
            None => Ok(()),
        }
    }

    /// One real round trip: write a byte to the persistent `cat` channel and
    /// time its echo. `None` (rather than an error) when the probe channel is
    /// already in use, or when this connection was dialed without a probe
    /// channel — the TopBar treats that as "keep the last reading".
    pub async fn latency(&self) -> Result<Option<u64>, String> {
        let Some(ping) = &self.ping else { return Ok(None) };
        let mut ping = match ping.try_lock() {
            Ok(g) => g,
            Err(_) => return Ok(None),
        };
        let t = Instant::now();
        ping.channel
            .data_bytes(&b"x"[..])
            .await
            .map_err(|e| e.to_string())?;
        let target = ping.echoed + 1;
        loop {
            match tokio::time::timeout(Duration::from_secs(5), ping.channel.wait()).await {
                Ok(Some(ChannelMsg::Data { data })) => {
                    ping.echoed += data.len();
                    if ping.echoed >= target {
                        break;
                    }
                }
                Ok(Some(_)) => continue,
                Ok(None) => return Err("latency probe channel closed".into()),
                Err(_) => return Err("latency probe timed out".into()),
            }
        }
        Ok(Some(t.elapsed().as_millis() as u64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh::keys::{Algorithm, EcdsaCurve, HashAlg};

    fn order_names(pinned: &[&str]) -> Vec<String> {
        let pinned: Vec<String> = pinned.iter().map(|s| s.to_string()).collect();
        host_key_order(&russh::Preferred::default().key, &pinned)
            .iter()
            .map(|a| a.as_str().to_string())
            .collect()
    }

    #[test]
    fn host_probe_reads_os_and_root_from_one_command() {
        assert_eq!(parse_host_probe("Linux\n0\n"), (Some(RemoteOs::Linux), true));
        assert_eq!(parse_host_probe("Darwin\n501\n"), (Some(RemoteOs::Darwin), false));
        // `id -u` alone, when the OS is already known.
        assert_eq!(parse_host_probe("0\n"), (None, true));
        // Noise from a shell startup file.
        assert_eq!(parse_host_probe("welcome 0\nLinux\n1000\n\n"), (Some(RemoteOs::Linux), false));
        // cmd.exe and PowerShell print nothing on stdout.
        assert_eq!(parse_host_probe(""), (None, false));
    }

    #[test]
    fn nothing_pinned_leaves_the_default_order() {
        let default: Vec<String> = russh::Preferred::default().key.iter().map(|a| a.as_str().to_string()).collect();
        assert_eq!(order_names(&[]), default);
        assert_eq!(default[0], "ssh-ed25519", "the premise: ed25519 is asked for first by default");
    }

    #[test]
    fn a_pinned_rsa_key_is_asked_for_first_in_every_signature_variant() {
        // The reported failure: only ssh-rsa on file, so ask for RSA before ed25519.
        assert_eq!(
            order_names(&["ssh-rsa"])[..3],
            ["rsa-sha2-512", "rsa-sha2-256", "ssh-rsa"],
        );
        assert!(order_names(&["ssh-rsa"]).contains(&"ssh-ed25519".to_string()), "the others are still offered");
    }

    #[test]
    fn pinned_types_keep_their_default_relative_order_and_nothing_is_dropped() {
        let all = order_names(&[]);
        let both = order_names(&["ssh-rsa", "ssh-ed25519"]);
        assert_eq!(both[0], "ssh-ed25519");
        assert_eq!(both[1..4], ["rsa-sha2-512", "rsa-sha2-256", "ssh-rsa"]);
        let (mut a, mut b) = (all.clone(), both.clone());
        a.sort();
        b.sort();
        assert_eq!(a, b);
    }

    #[test]
    fn a_pinned_ecdsa_curve_goes_first_and_an_unknown_type_changes_nothing() {
        assert_eq!(order_names(&["ecdsa-sha2-nistp384"])[0], "ecdsa-sha2-nistp384");
        assert_eq!(order_names(&["ssh-dss"]), order_names(&[]));
    }

    #[test]
    fn host_key_type_matches_what_known_hosts_stores() {
        assert_eq!(host_key_type(&Algorithm::Rsa { hash: None }), "ssh-rsa");
        assert_eq!(host_key_type(&Algorithm::Rsa { hash: Some(HashAlg::Sha512) }), "ssh-rsa");
        assert_eq!(host_key_type(&Algorithm::Ed25519), "ssh-ed25519");
        assert_eq!(host_key_type(&Algorithm::Ecdsa { curve: EcdsaCurve::NistP256 }), "ecdsa-sha2-nistp256");
    }

    #[test]
    fn loopback_exemption_covers_only_a_hop_this_machine_dials() {
        // Dialed from here: the WireGuard-forward/localhost exemption, as before.
        assert!(skips_host_key_check("127.0.0.1", false));
        assert!(skips_host_key_check("localhost", false));
        assert!(skips_host_key_check("::1", false));
        assert!(!skips_host_key_check("203.0.113.7", false));
        assert!(!skips_host_key_check("bastion.example", false));
        // Behind a jump host, loopback is that host's own sshd: always checked.
        assert!(!skips_host_key_check("127.0.0.1", true));
        assert!(!skips_host_key_check("localhost", true));
        assert!(!skips_host_key_check("::1", true));
        assert!(!skips_host_key_check("servera-russh-test", true));
    }

    #[test]
    fn proxy_jump_is_read_back_to_front_into_dial_order() {
        // The LAST entry of the string is dialed first, from this machine.
        let hops = parse_proxy_jump("alice@inner.lan:2201,bob@bastion.example:2222");
        let dial_order: Vec<_> = hops.iter().map(|h| (h.user.as_str(), h.host.as_str(), h.port)).collect();
        assert_eq!(
            dial_order,
            [("bob", "bastion.example", 2222), ("alice", "inner.lan", 2201)]
        );
        // Jump hops authenticate by agent or keyboard-interactive only.
        assert!(hops.iter().all(|h| h.password.is_none() && h.private_key.is_none()));
    }

    #[test]
    fn proxy_jump_defaults_user_and_port() {
        let hops = parse_proxy_jump("bastion.example");
        assert_eq!(hops.len(), 1);
        assert_eq!((hops[0].user.as_str(), hops[0].host.as_str(), hops[0].port), ("root", "bastion.example", 22));
        // An unparseable port is 22, as on the ssh2 path.
        assert_eq!(parse_proxy_jump("u@h:notaport")[0].port, 22);
        // Blank entries and surrounding whitespace do not become hops.
        assert!(parse_proxy_jump("").is_empty());
        assert_eq!(parse_proxy_jump(" a@b , ,c@d ").len(), 2);
    }

    #[test]
    fn hop_errors_name_the_hop_only_in_a_chain() {
        let hop = HopSpec {
            host: "10.0.0.5",
            port: 2222,
            user: "deploy",
            password: None,
            private_key: None,
        };
        assert_eq!(describe_hop_error(false, &hop, 1, 1, "boom"), "boom");
        assert_eq!(
            describe_hop_error(true, &hop, 2, 3, "boom"),
            "deploy@10.0.0.5:2222 (hop 2 of 3): boom"
        );
    }

    #[tokio::test]
    async fn chain_steps_fail_in_bounded_time() {
        let stalled = within(
            Some(Duration::from_millis(20)),
            "Opening the forwarding channel",
            std::future::pending::<Result<(), String>>(),
        );
        let err = tokio::time::timeout(Duration::from_secs(5), stalled)
            .await
            .expect("the bound itself must fire")
            .unwrap_err();
        assert!(err.starts_with("Opening the forwarding channel timed out"), "{err}");
        // Unbounded (a lone direct connection) passes the result straight through.
        assert_eq!(within(None, "x", async { Ok::<_, String>(7) }).await, Ok(7));
    }
}

#[cfg(test)]
#[path = "russh_client_live_test.rs"]
mod live_test;

#[cfg(test)]
#[path = "russh_client_features_live_test.rs"]
mod features_live_test;
