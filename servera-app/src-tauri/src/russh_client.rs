//! russh-backed "fast" exec connection — additive, not a replacement.
//!
//! See docs/superpowers/plans/2026-09-26-russh-migration.md for the full
//! rationale. Short version: `exec_ssh_command`/`exec_ssh_command_sudo`/
//! `get_connection_latency` move here, as do -L/-D/-R tunnels opened for the
//! host this connection is already dialed to (channels on this connection,
//! see russh_tunnel.rs). SFTP and ProxyJump stay on the existing ssh2
//! `SshExecConn` — it shares one `ssh2::Session` across exec *and* SFTP, so
//! swapping only the exec half out from under it would take SFTP down too. A `RusshExecConn`
//! is a second, independent connection dialed alongside the ssh2 one; if it
//! fails to connect for any reason, the caller falls back to the ssh2 exec
//! path exactly as before — this module is never the only way to run a
//! command.
//!
//! Deliberately out of scope here (route through ssh2 instead until it
//! lands): ssh-agent/Pageant auth (`ssh_client.rs`'s `authenticate_session`
//! tries the agent before a key file or password — this module has no agent
//! client yet).
//!
//! ProxyJump (Phase 5) exists here as `RusshExecConn::connect_via_jumps`, but
//! nothing routes to it yet: `try_russh_primary_session` still sends every
//! proxy-jumped connection to ssh2 until a separate integration step switches
//! it over.

use crate::known_hosts;
use crate::russh_tunnel::RemoteForwards;
use crate::ssh_client::{
    classify_is_root, classify_os_from_uname, classify_os_from_ver, shell_escape, CmdOutput,
    RemoteOs, SshExecConn,
};
use russh::client::{self, Handle};
use russh::keys::{PrivateKey, PrivateKeyWithHashAlg};
use russh::ChannelMsg;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

/// `russh::client::Handler::Error` needs `From<russh::Error> + Send + Debug`.
/// A plain `String` doesn't implement `From<russh::Error>`, so this thin
/// wrapper exists only to carry the descriptive refusal text (in particular,
/// `known_hosts::verify_async`'s detailed TOFU-mismatch message) all the way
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

        known_hosts::verify_async(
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

#[derive(Clone)]
pub struct RusshExecConn {
    // `channel_open_session` etc. take `&self`, so an `Arc` is enough to share
    // this across clones without needing `&mut` — no lock required to open a
    // new channel, only the persistent ping channel below needs one.
    handle: Arc<Handle<ClientHandler>>,
    pub remote_os: RemoteOs,
    pub is_root: bool,
    pub sudo_password: Option<String>,
    pub host_key_fingerprint: Option<String>,
    ping: Arc<tokio::sync::Mutex<PingChannel>>,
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

/// Load a private key file the same way `ssh_client.rs`'s
/// `authenticate_session` does: no passphrase support (it calls
/// `userauth_pubkey_file(user, None, path, None)` — the last `None` is the
/// passphrase). An encrypted key fails to sign under either backend today;
/// this is an existing limitation carried over unchanged, not a new gap.
fn load_private_key(path: &str) -> Result<PrivateKey, String> {
    PrivateKey::read_openssh_file(Path::new(path)).map_err(|e| e.to_string())
}

// ── Dialing: one hop, or a ProxyJump chain of them ─────────────────────────

/// One jump host in a ProxyJump chain: where it is, who to log in as, and the
/// same password/key-file credentials `RusshExecConn::connect` takes for the
/// target (the key file is tried first, as there).
#[derive(Clone)]
#[allow(dead_code)] // Nothing routes to ProxyJump on russh yet — see `connect_via_jumps`.
pub struct JumpHop {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: Option<String>,
    /// Path to an OpenSSH private key file. No passphrase support — the same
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
/// the 120 s `known_hosts::verify_async` already gives the user to answer a
/// host-key prompt from inside `check_server_key`, so a slow answer is never
/// cut short.
const CHAIN_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30 + 120);

/// The russh client configuration every hop shares.
fn client_config() -> Arc<client::Config> {
    Arc::new(client::Config {
        nodelay: true,
        // Built into the transport, unlike ssh2's `spawn_exec_keepalive_thread` —
        // no extra thread needed to keep this connection alive until logout.
        // Every hop of a chain runs its own, the way ssh2 keeps a keepalive
        // thread per jump session.
        keepalive_interval: Some(Duration::from_secs(15)),
        ..Default::default()
    })
}

/// Key file first, then password — the order `connect` has always tried them
/// in, with the same failure message.
async fn authenticate(
    handle: &mut Handle<ClientHandler>,
    user: &str,
    password: Option<&str>,
    private_key: Option<&str>,
) -> Result<(), String> {
    if let Some(key_path) = private_key {
        if let Ok(key) = load_private_key(key_path) {
            let with_alg = PrivateKeyWithHashAlg::new(Arc::new(key), None);
            if matches!(
                handle.authenticate_publickey(user, with_alg).await,
                Ok(russh::client::AuthResult::Success)
            ) {
                return Ok(());
            }
        }
    }
    if let Some(pwd) = password {
        if matches!(
            handle.authenticate_password(user, pwd).await,
            Ok(russh::client::AuthResult::Success)
        ) {
            return Ok(());
        }
    }
    Err("Authentication failed: No valid method succeeded.".into())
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
        authenticate(&mut handle, hop.user, hop.password, hop.private_key),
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
    let config = client_config();
    let chained = !rest.is_empty();
    let total = hops.len();

    let (mut handle, mut host_key_fingerprint, mut remote_forwards) =
        open_hop(config.clone(), *first, HopTransport::Direct, chained, app, session_id)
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
            open_hop(config.clone(), *hop, HopTransport::Tunnel(channel), true, app, session_id).await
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

async fn detect_os(handle: &Handle<ClientHandler>) -> RemoteOs {
    if let Some(s) = run_probe(handle, "uname -s").await {
        if let Some(os) = classify_os_from_uname(&s) {
            return os;
        }
    }
    if let Some(s) = run_probe(handle, "ver").await {
        if let Some(os) = classify_os_from_ver(&s) {
            return os;
        }
    }
    RemoteOs::Linux
}

async fn detect_root(handle: &Handle<ClientHandler>, remote_os: RemoteOs) -> bool {
    if remote_os == RemoteOs::Windows {
        return false;
    }
    match run_probe(handle, "id -u").await {
        Some(s) => classify_is_root(&s),
        None => false,
    }
}

/// Read one exec channel to completion, matching ssh2's `exec_command_full`
/// shape (stdout, stderr, exit code) so the sudo-fallback logic above can be
/// shared verbatim between backends.
async fn read_command_channel(channel: &mut russh::Channel<client::Msg>) -> CmdOutput {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut code: i32 = -1;
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Data { data }) => stdout.extend_from_slice(&data),
            Some(ChannelMsg::ExtendedData { data, .. }) => stderr.extend_from_slice(&data),
            Some(ChannelMsg::ExitStatus { exit_status }) => code = exit_status as i32,
            Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => break,
            Some(_) => {}
        }
    }
    CmdOutput {
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        code,
    }
}

impl RusshExecConn {
    /// Dial and authenticate a second, independent connection alongside the
    /// caller's existing ssh2 session. `ip`/`port` are the already-resolved
    /// dial target (post-WireGuard-rewrite), matching `SshExecConn::connect`.
    ///
    /// Deliberately narrower than `SshExecConn::connect`: no `proxy_jump`
    /// parameter (`connect_via_jumps` is the ProxyJump variant, not routed to
    /// yet), and no ssh-agent attempt (route agent-only auth through ssh2
    /// until an agent client is added here) — both are the caller's
    /// responsibility to gate on before calling this at all.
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
        Self::from_chain(dial_chain(&[target], app, session_id).await?, fixed_os).await
    }

    /// `connect`, but reaching the target through `jump_chain` — ProxyJump on
    /// russh. `jump_chain` is in dial order: its first hop is dialed directly
    /// from this machine (so it is the hop `wireguard::resolve_first_hop`
    /// would rewrite), each later hop through a `direct-tcpip` channel on the
    /// one before it, and the target through the last. Each such channel is
    /// handed to `russh::client::connect_stream` as the next session's
    /// transport — the loopback listener and piping threads
    /// `establish_session` needs for ssh2 have no equivalent here.
    ///
    /// Every hop, jump hosts included, goes through `ClientHandler`'s host-key
    /// check under its own host:port before any credential is sent to it; see
    /// `skips_host_key_check` for the one exemption, which only the first hop
    /// can qualify for. `host_key_fingerprint` is the target's. The jump
    /// sessions live exactly as long as the returned connection. An empty
    /// `jump_chain` is exactly `connect`.
    ///
    /// Not routed to yet: `try_russh_primary_session` still sends every
    /// proxy-jumped connection to ssh2. When it is, note that
    /// `establish_session` reads a `proxy_jump` string back to front — the
    /// LAST entry is dialed first — so reproducing ssh2's hop order from the
    /// same string means reversing the parsed list before passing it here.
    #[allow(dead_code)] // Nothing routes to ProxyJump on russh yet — see above.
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
        Self::from_chain(dial_chain(&hops, app, session_id).await?, fixed_os).await
    }

    /// Everything after authentication — the OS/root probes and the
    /// persistent latency channel — done the same way whether the session
    /// was dialed directly or through jump hosts.
    async fn from_chain(chain: DialedChain, fixed_os: Option<RemoteOs>) -> Result<Self, String> {
        let handle = Arc::new(chain.handle);
        let remote_os = match fixed_os {
            Some(os) => os,
            None => detect_os(&handle).await,
        };
        let is_root = detect_root(&handle, remote_os).await;

        let ping_channel = handle
            .channel_open_session()
            .await
            .map_err(|e| e.to_string())?;
        ping_channel
            .exec(false, &b"cat"[..])
            .await
            .map_err(|e| e.to_string())?;

        Ok(Self {
            handle,
            remote_os,
            is_root,
            sudo_password: None,
            host_key_fingerprint: chain.host_key_fingerprint,
            ping: Arc::new(tokio::sync::Mutex::new(PingChannel {
                channel: ping_channel,
                echoed: 0,
            })),
            remote_forwards: chain.remote_forwards,
            dial_host: chain.dial_host,
            dial_port: chain.dial_port,
            user: chain.user,
            _jumps: Arc::new(chain.jumps),
        })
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
        let mut channel = self
            .handle
            .channel_open_session()
            .await
            .map_err(|e| e.to_string())?;
        channel
            .request_pty(false, "xterm-256color", 80, 24, 0, 0, &[])
            .await
            .map_err(|e| e.to_string())?;
        channel.request_shell(false).await.map_err(|e| e.to_string())?;

        let (input_tx, mut input_rx) = tokio::sync::mpsc::unbounded_channel::<PtyCommand>();

        tokio::spawn(async move {
            let event_name = format!("ssh-output:{}", session_id);
            // Bytes of a UTF-8 sequence split across two `Data` messages are
            // carried over rather than decoded into replacement characters —
            // the same fix already made for the ssh2 reader, and needed here
            // for the same reason: the transport chunks bytes with no regard
            // for character boundaries.
            let mut pending: Vec<u8> = Vec::new();
            loop {
                tokio::select! {
                    cmd = input_rx.recv() => {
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
                    msg = channel.wait() => {
                        match msg {
                            Some(ChannelMsg::Data { data })
                            | Some(ChannelMsg::ExtendedData { data, .. }) => {
                                pending.extend_from_slice(&data);
                                let complete = crate::ssh_client::utf8_complete_len(&pending);
                                if complete > 0 {
                                    let chunk = String::from_utf8_lossy(&pending[..complete]).into_owned();
                                    pending.drain(..complete);
                                    let _ = app_handle.emit(&event_name, chunk);
                                }
                            }
                            // Quiet on a clean close — matches the ssh2 reader's
                            // `Ok(0) => break`, no error event for a shell exit.
                            Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => {
                                if !pending.is_empty() {
                                    let _ = app_handle.emit(&event_name, String::from_utf8_lossy(&pending).into_owned());
                                }
                                break;
                            }
                            Some(_) => {}
                        }
                    }
                }
            }
        });

        Ok(RusshPtySession { input_tx })
    }

    /// Mirrors `SshExecConn::set_sudo_password` — called on the freshly
    /// connected, not-yet-shared value, before it's stored for the session.
    pub fn set_sudo_password(&mut self, pw: Option<String>) {
        self.sudo_password = pw;
    }

    /// This connection's handle and remote-forward dispatch table, for
    /// `russh_tunnel.rs` to open an additional tunnel channel on the SAME
    /// dial rather than a new one — exec, PTY, and now tunnels are all just
    /// more channels on one connection. `russh_tunnel`'s functions are generic
    /// over `client::Handler`, so they take this exact type without needing
    /// to know anything about `ClientHandler` beyond its existing bound.
    pub fn tunnel_handle(&self) -> (Arc<Handle<ClientHandler>>, RemoteForwards) {
        (self.handle.clone(), self.remote_forwards.clone())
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
        let mut channel = self
            .handle
            .channel_open_session()
            .await
            .map_err(|e| e.to_string())?;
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

    /// Same `sudo -S -p '' -- sh -c …` shape as
    /// `SshExecConn::exec_sudo_with_password`, including the "no PTY" choice
    /// (so the password isn't echoed into captured output) and the same
    /// stderr sniffing for a rejected password.
    async fn exec_sudo_with_password(&self, command: &str, pw: &str) -> Result<CmdOutput, String> {
        let wrapped = format!("sudo -S -p '' -- sh -c {}", shell_escape(command));
        let mut channel = self
            .handle
            .channel_open_session()
            .await
            .map_err(|e| e.to_string())?;
        channel
            .exec(true, wrapped.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        channel
            .data_bytes(format!("{}\n", pw).into_bytes())
            .await
            .map_err(|e| e.to_string())?;
        channel.eof().await.map_err(|e| e.to_string())?;

        let out = read_command_channel(&mut channel).await;
        let low = out.stderr.to_lowercase();
        if out.code != 0
            && (low.contains("try again")
                || low.contains("incorrect password")
                || low.contains("sorry"))
        {
            return Err(SshExecConn::SUDO_PASSWORD_INCORRECT.to_string());
        }
        Ok(out)
    }

    async fn run_sudo(&self, command: &str) -> Result<CmdOutput, String> {
        let noninteractive = format!("sudo -n -- sh -c {}", shell_escape(command));
        let np = self.exec_command_full(&noninteractive).await?;
        if np.code == 0 {
            return Ok(np);
        }
        if let Some(pw) = &self.sudo_password {
            return self.exec_sudo_with_password(command, pw).await;
        }
        Err(SshExecConn::SUDO_PASSWORD_REQUIRED.to_string())
    }

    pub async fn exec_elevated(&self, command: &str) -> Result<CmdOutput, String> {
        if self.remote_os == RemoteOs::Windows || self.is_root {
            return self.exec_command_full(command).await;
        }
        let plain = self.exec_command_full(command).await?;
        if !SshExecConn::looks_like_permission_failure(&plain) {
            return Ok(plain);
        }
        self.run_sudo(command).await
    }

    pub async fn exec_command_auto(&self, command: &str) -> Result<String, String> {
        Self::lenient(self.exec_elevated(command).await?)
    }

    pub async fn exec_command_sudo(&self, command: &str) -> Result<String, String> {
        if self.remote_os == RemoteOs::Windows || self.is_root {
            return self.exec_command(command).await;
        }
        Self::lenient(self.run_sudo(command).await?)
    }

    /// One real round trip: write a byte to the persistent `cat` channel and
    /// time its echo. `None` (rather than an error) when the probe channel is
    /// already in use — the TopBar treats that as "keep the last reading",
    /// the same skip-if-busy behavior `get_connection_latency` already has
    /// for the ssh2 path.
    pub async fn latency(&self) -> Result<Option<u64>, String> {
        let mut ping = match self.ping.try_lock() {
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
