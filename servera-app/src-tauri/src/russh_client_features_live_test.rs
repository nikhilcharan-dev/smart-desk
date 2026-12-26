//! Live checks for everything the ssh2 -> russh cutover moved onto russh beyond
//! connecting and ProxyJump (those are in `russh_client_live_test.rs`): SFTP
//! browsing, transfers and the sudo fallbacks, key-file / agent / keyboard-
//! interactive authentication, split-pane PTYs, log streams, tunnels and what a
//! dropped connection looks like to the UI.
//!
//! Called from the one `live_rig` test (a process can only host one Tauri app),
//! against the same disposable Docker rig that file documents, plus one more
//! container for MFA:
//!
//!   docker run -d --name servera-russh-mfa \
//!     -e PUID=1000 -e PGID=1000 -e TZ=Etc/UTC -e PASSWORD_ACCESS=true \
//!     -e USER_NAME=mfauser -e USER_PASSWORD=mfapass -e SUDO_ACCESS=true \
//!     -p 12224:2222 linuxserver/openssh-server:latest
//!
//! The image leaves PAM off, which is what asks keyboard-interactive questions,
//! and refuses forwarding, which the tunnel checks need. Once, then restart both:
//!
//!   docker exec servera-russh-mfa sed -i '1i UsePAM yes' /config/sshd/sshd_config
//!   docker exec servera-russh-test sed -i \
//!     's/^AllowTcpForwarding no/AllowTcpForwarding yes/' /config/sshd/sshd_config
//!
//! `LIVE_ONLY=wg` (run only when named) also needs a WireGuard gateway on the
//! rig's network, in front of `servera-russh-test`; its section drops large
//! packets inside it with iptables and removes the rule afterwards:
//!
//!   docker run -d --name servera-wg-gw --cap-add=NET_ADMIN \
//!     --sysctl net.ipv4.conf.all.src_valid_mark=1 --sysctl net.ipv4.ip_forward=1 \
//!     -e PUID=1000 -e PGID=1000 -e TZ=Etc/UTC -e SERVERURL=127.0.0.1 -e SERVERPORT=12251 \
//!     -e PEERS=1 -e INTERNAL_SUBNET=10.13.13.0 -e ALLOWEDIPS=0.0.0.0/0 \
//!     -p 12251:51820/udp --network servera-test-net linuxserver/wireguard:latest
//!
//! `LIVE_ONLY=latency` (run only when named) counts round trips, so it slows
//! `servera-russh-test`'s network down while it runs. That needs `tc` in it:
//! create it with `--cap-add=NET_ADMIN`, then `apk add iproute2-tc`.
//!
//! `servera-russh-test` is where nearly everything runs: testuser/testpass,
//! which has sudo but only with its password. The tests put root-owned fixtures
//! under /opt/servera-live* in it and remove them afterwards; the MFA test
//! rewrites `servera-russh-mfa`'s sshd_config and signals its sshd.
//!
//! Nothing here reaches a real host: every address is a published port of a
//! local throwaway container.

use super::live_test::{bounded, run};
use super::*;
use crate::profile_manager::{Profile, ProfileManager};
use crate::russh_tunnel;
use crate::ssh_client::{SUDO_PASSWORD_INCORRECT, SUDO_PASSWORD_REQUIRED};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, VecDeque};
use std::fmt::Display;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use tauri::{Listener, Manager};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TEST: &str = "servera-russh-test";
const MFA: &str = "servera-russh-mfa";
const TEST_PORT: u16 = 12222;
const MFA_PORT: u16 = 12224;
const AUTH_FAILED: &str = "Authentication failed: No valid method succeeded.";

// ── Helpers ───────────────────────────────────────────────────────────────────

fn docker(args: &[&str]) -> (bool, String) {
    let out = Command::new("docker").args(args).output().expect("run `docker`");
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    (out.status.success(), text)
}

/// `sh -c script` inside `container`, as `user` (root when `None`).
fn sh_status(container: &str, user: Option<&str>, script: &str) -> (bool, String) {
    let mut args = vec!["exec"];
    if let Some(user) = user {
        args.extend(["-u", user]);
    }
    args.extend([container, "sh", "-c", script]);
    docker(&args)
}

fn sh(container: &str, user: Option<&str>, script: &str) -> String {
    sh_status(container, user, script).1.trim().to_string()
}

fn sh_stdin(container: &str, script: &str, stdin: &str) {
    use std::io::Write;
    let mut child = Command::new("docker")
        .args(["exec", "-i", container, "sh", "-c", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run `docker exec -i`");
    child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{script}: {}", String::from_utf8_lossy(&out.stderr));
}

/// Await a fallible future under the usual bound and unwrap it with context.
async fn ok<T, E: Display>(what: &str, fut: impl Future<Output = Result<T, E>>) -> T {
    match bounded(what, fut).await {
        Ok(v) => v,
        Err(e) => panic!("{what}: {e}"),
    }
}

/// Await a future that must fail, returning the error text.
async fn err<T, E: Display>(what: &str, fut: impl Future<Output = Result<T, E>>) -> String {
    match bounded(what, fut).await {
        Ok(_) => panic!("{what}: expected an error, got success"),
        Err(e) => e.to_string(),
    }
}

async fn login(app: &AppHandle, session: &str) -> RusshExecConn {
    ok(
        session,
        RusshExecConn::connect("127.0.0.1", TEST_PORT, "testuser", Some("testpass"), None, app, session, None),
    )
    .await
}

async fn eventually(what: &str, secs: u64, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while !check() {
        assert!(Instant::now() < deadline, "{what}: not true after {secs}s");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The payloads of one event, collected while the guard lives.
struct Tap {
    app: AppHandle,
    id: tauri::EventId,
    seen: Arc<StdMutex<Vec<String>>>,
}

impl Tap {
    fn new(app: &AppHandle, event: &str) -> Self {
        let seen = Arc::new(StdMutex::new(Vec::new()));
        let sink = seen.clone();
        let id = app.listen_any(event, move |e| sink.lock().unwrap().push(e.payload().to_string()));
        Tap { app: app.clone(), id, seen }
    }

    /// String payloads joined, as a log or terminal pane would show them.
    fn text(&self) -> String {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .map(|p| serde_json::from_str::<String>(p).unwrap_or_else(|_| p.clone()))
            .collect()
    }

    fn json(&self) -> Vec<serde_json::Value> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter_map(|p| serde_json::from_str(p).ok())
            .collect()
    }

    async fn until_text(&self, needle: &str) {
        eventually(&format!("event text containing {needle:?}"), 20, || self.text().contains(needle)).await;
    }
}

impl Drop for Tap {
    fn drop(&mut self) {
        self.app.unlisten(self.id);
    }
}

fn sha_of(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn sha_file(path: &Path) -> String {
    sha_of(&std::fs::read(path).unwrap_or_else(|e| panic!("read {path:?}: {e}")))
}

fn write_random(path: &Path, len: usize) {
    use rand::RngCore;
    let mut bytes = vec![0u8; len];
    rand::thread_rng().fill_bytes(&mut bytes);
    std::fs::write(path, bytes).unwrap();
}

/// Relative path -> (is_dir, sha256 of a file) for everything under `root`.
fn tree_digest(root: &Path) -> BTreeMap<String, (bool, String)> {
    walkdir::WalkDir::new(root)
        .min_depth(1)
        .into_iter()
        .map(|e| e.unwrap())
        .map(|e| {
            let rel = e.path().strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            let is_dir = e.file_type().is_dir();
            (rel, (is_dir, if is_dir { String::new() } else { sha_file(e.path()) }))
        })
        .collect()
}

/// sshd's per-connection processes in `container` (everything but the listener).
fn sshd_sessions(container: &str) -> Vec<String> {
    sh(container, None, "ps -eo args")
        .lines()
        .filter(|l| l.contains("sshd") && !l.contains("[listener]"))
        .map(str::to_string)
        .collect()
}

/// Wait for the container to be down to `count` sshd session processes (or
/// fewer: a straggler from an earlier test may still be exiting).
async fn sessions_settle_at(container: &str, count: usize, what: &str) {
    eventually(what, 20, || sshd_sessions(container).len() <= count).await;
}

struct Key {
    path: PathBuf,
    public: String,
}

fn keygen(dir: &Path, name: &str, args: &[&str], passphrase: &str) -> Key {
    let path = dir.join(name);
    let _ = std::fs::remove_file(&path);
    let status = Command::new("ssh-keygen")
        .args(["-q", "-N", passphrase, "-C", "servera-livetest", "-f"])
        .arg(&path)
        .args(args)
        .status()
        .expect("run ssh-keygen");
    assert!(status.success(), "ssh-keygen {args:?}");
    let public = std::fs::read_to_string(path.with_extension("pub")).unwrap().trim().to_string();
    Key { path, public }
}

fn authorize(key: &Key) {
    sh_stdin(TEST, "cat >> /config/.ssh/authorized_keys", &format!("{}\n", key.public));
}

fn deauthorize_all() {
    sh(TEST, None, ": > /config/.ssh/authorized_keys");
}

async fn banner_of(port: u16) -> String {
    let mut sock = ok("tcp connect", tokio::net::TcpStream::connect(("127.0.0.1", port))).await;
    let mut buf = [0u8; 64];
    let n = ok("read banner", sock.read(&mut buf)).await;
    String::from_utf8_lossy(&buf[..n]).to_string()
}

/// Removes the remote and local scratch space even when an assertion fails.
struct Cleanup {
    work: String,
    local: PathBuf,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.local);
        sh(
            TEST,
            None,
            &format!(
                "rm -rf '{}' /opt/servera-live /opt/servera-live-w /tmp/servera_upload_* /tmp/servera_sudo_* /tmp/servera_dl_* /tmp/servera-save-* /tmp/servera-watch*; sed -i '/# servera-livetest/d' /etc/sudoers; : > /config/.ssh/authorized_keys",
                self.work
            ),
        );
    }
}

// ── Entry point ───────────────────────────────────────────────────────────────

/// Each section is boxed. They are still big in a debug build, where an async
/// fn's poll frame has a slot for every temporary in its whole body, which is
/// why `live_rig` runs all of this on a thread with a larger stack than
/// libtest's 2 MiB. The production futures are small (7-11 KB each).
pub(super) async fn scenarios(app: AppHandle) {
    let pid = std::process::id();
    let local = std::env::temp_dir().join(format!("servera-livetest-{pid}"));
    let _ = std::fs::remove_dir_all(&local);
    std::fs::create_dir_all(&local).unwrap();
    let work = format!("/config/servera-livetest-{pid}");
    let _cleanup = Cleanup { work: work.clone(), local: local.clone() };

    // Root-owned fixtures. testuser is in group `users`, which can read
    // /etc/shadow here, so a denied read needs a file of our own making.
    sh(
        TEST,
        None,
        "rm -rf /opt/servera-live /opt/servera-live-w; mkdir -p /opt/servera-live /opt/servera-live-w \
         && printf 'top-secret\\n' > /opt/servera-live/secret.txt \
         && chown -R root:root /opt/servera-live /opt/servera-live-w \
         && chmod 700 /opt/servera-live && chmod 600 /opt/servera-live/secret.txt && chmod 755 /opt/servera-live-w",
    );
    // The work dir belongs to the login user, as a real home directory would.
    sh(TEST, Some("testuser"), &format!("mkdir -p '{work}'"));
    let baseline = sshd_sessions(TEST).len();

    // `LIVE_ONLY=sftp,sudo,...` runs just those sections.
    let only = std::env::var("LIVE_ONLY").unwrap_or_default();
    let want = |name: &str| only.is_empty() || only.split(',').any(|s| s.trim() == name);

    if want("sftp") {
        Box::pin(sftp_basics(&app, &work)).await;
        Box::pin(sftp_transfers(&app, &work, &local)).await;
    }
    if want("sudo") {
        Box::pin(sudo_fallbacks(&app, &local)).await;
    }
    if want("saves") {
        Box::pin(editor_saves(&app, &work)).await;
    }
    if want("stall") {
        Box::pin(stalled_saves(&app, &work)).await;
    }
    if want("log") {
        Box::pin(log_streams(&app, &work)).await;
    }
    if want("panes") {
        Box::pin(split_panes(&app)).await;
    }
    if want("tunnels") {
        Box::pin(tunnels(&app)).await;
    }
    if want("commands") {
        Box::pin(commands(&app, &work, &local)).await;
    }
    sessions_settle_at(TEST, baseline, "every connection of the feature tests is gone").await;
    println!("[teardown] sshd sessions on {TEST}: {baseline} before, {} after", sshd_sessions(TEST).len());

    // Needs the WireGuard container, so only when asked for by name. After the
    // settle check: a stopped userspace tunnel never sends its FIN, so the
    // server keeps those sessions until they time out.
    if only.split(',').any(|s| s.trim() == "wg") {
        Box::pin(wireguard_gateway(&app, &work, &local)).await;
    }

    if only.split(',').any(|s| s.trim() == "latency") {
        Box::pin(round_trips(&app)).await;
        Box::pin(few_sessions(&app)).await;
    }

    if want("key") {
        Box::pin(key_auth(&app, &local)).await;
    }
    if want("agent") {
        Box::pin(agent_auth(&app, &local)).await;
    }
    if want("mfa") {
        Box::pin(mfa(&app)).await;
    }
    if want("loss") {
        Box::pin(connection_loss(&app)).await;
    }
    println!("ALL FEATURE CHECKS PASSED");
}

// ── Round trips ───────────────────────────────────────────────────────────────

/// Undoes what `round_trips` and `few_sessions` do to the container.
struct Restore(&'static str);

impl Drop for Restore {
    fn drop(&mut self) {
        sh(TEST, None, self.0);
    }
}

/// With 100 ms added to every reply, elapsed time counts round trips: a command
/// takes one, not the two that opening a channel for it costs, and everything
/// between logging in and a usable terminal takes about two.
async fn round_trips(app: &AppHandle) {
    let (added, out) = sh_status(TEST, None, "tc qdisc replace dev eth0 root netem delay 100ms");
    assert!(added, "slow the network down: {out}");
    let _restore = Restore("tc qdisc del dev eth0 root");

    // Logging in alone, to subtract from the whole connect.
    let target = DialTarget { ip: "127.0.0.1", port: TEST_PORT, user: "testuser", password: Some("testpass"), private_key: None, proxy_jump: None };
    let t = Instant::now();
    let bare = ok("bare dial", RusshExecConn::dial(&target, app, "live-rt-bare", None, false)).await;
    let login_only = t.elapsed();

    // What connecting did before: one step after another.
    let t = Instant::now();
    let _ = bounded("uname", run_probe(&bare.handle, "uname -s")).await;
    let _ = bounded("id", run_probe(&bare.handle, "id -u")).await;
    let _ping = bounded("ping", open_ping(&bare.handle)).await;
    let _pty = ok("pty channel", bare.handle.channel_open_session()).await;
    let before = t.elapsed();

    let t = Instant::now();
    let conn = login(app, "live-rt").await;
    let pty = ok("pty", conn.open_pty(app.clone(), "live-rt".into())).await;
    let after = t.elapsed().saturating_sub(login_only);
    let rtt = ok("latency", conn.latency()).await.expect("a primary connection has a latency channel");
    println!("[latency] rtt {rtt} ms; login {login_only:?}; login to usable terminal: {before:?} -> {after:?}");
    assert!(rtt >= 100, "the added delay is not in effect");

    // Commands one after another, on a fresh channel each and through the spares.
    let (mut fresh, mut spare) = (Duration::ZERO, Duration::ZERO);
    for _ in 0..5 {
        let t = Instant::now();
        assert_eq!(bounded("fresh", run_probe(&bare.handle, "echo hi")).await.as_deref(), Some("hi\n"));
        fresh += t.elapsed() / 5;
        let t = Instant::now();
        assert_eq!(run(&conn, "echo hi").await, "hi");
        spare += t.elapsed() / 5;
    }
    println!("[latency] one command: {fresh:?} -> {spare:?}");
    let rtt = Duration::from_millis(rtt);
    assert!(fresh > rtt * 17 / 10, "the premise: a fresh channel costs two round trips");
    assert!(spare < rtt * 17 / 10, "a command must take one round trip, not two");
    assert!(after * 3 < before * 2, "probing in parallel must beat probing in turn");
    drop(pty);
}

/// A server that allows few sessions per connection still gets everything it
/// got before: spares never take a slot something else then fails to get.
async fn few_sessions(app: &AppHandle) {
    let hup = "kill -HUP $(ps -o pid,args | grep '[l]istener' | awk '{print $1}' | head -1)";
    sh(TEST, None, "sed -i '/# servera-livetest-max/d' /config/sshd/sshd_config; printf 'MaxSessions 4 # servera-livetest-max\\n' >> /config/sshd/sshd_config");
    let (told, out) = sh_status(TEST, Some("testuser"), hup);
    assert!(told, "reload sshd: {out}");
    let _restore = Restore("sed -i '/# servera-livetest-max/d' /config/sshd/sshd_config; pkill -HUP -f '[l]istener'");
    tokio::time::sleep(Duration::from_secs(1)).await;

    let conn = login(app, "live-few").await;
    let _pty = ok("terminal", conn.open_pty(app.clone(), "live-few".into())).await; // ping + terminal: 2 of 4
    for i in 0..20 {
        assert_eq!(run(&conn, &format!("echo {i}")).await, i.to_string());
    }
    // Repeated: whether a slot is free again in time, or a refill wins it, is luck.
    for _ in 0..60 {
        let (a, b) = tokio::join!(run(&conn, "sleep 0.1; echo a"), run(&conn, "sleep 0.1; echo b"));
        assert_eq!((a.as_str(), b.as_str()), ("a", "b"), "both remaining sessions are usable at once");
    }
    println!("[latency] MaxSessions 4: terminal, 20 commands in turn and 60 pairs at once all ran");
}

// ── SFTP: browsing, small reads and writes ────────────────────────────────────

async fn sftp_basics(app: &AppHandle, work: &str) {
    let conn = login(app, "live-sftp").await;
    let work = &format!("{work}/basics");
    ok("create work dir", conn.sftp_create_dir(work)).await;
    ok("create nested dir", conn.sftp_create_dir(&format!("{work}/sub"))).await;
    ok("create empty file", conn.sftp_create_file(&format!("{work}/empty.txt"))).await;

    // Every byte value, so an encoding slip anywhere shows.
    let payload: Vec<u8> = (0..=255u8).cycle().take(300_000).collect();
    let blob = format!("{work}/Blob.bin");
    ok("write blob", conn.sftp_write(&blob, &payload)).await;
    assert_eq!(ok("read blob", conn.sftp_read(&blob)).await, payload, "binary content must round-trip");
    ok("overwrite blob", conn.sftp_write(&blob, b"short")).await;
    assert_eq!(
        ok("read blob again", conn.sftp_read(&blob)).await,
        b"short",
        "an overwrite must truncate, not leave the old tail behind"
    );
    ok("write blob again", conn.sftp_write(&blob, &payload)).await;

    let listing = ok("list", conn.sftp_list(work)).await;
    let shape: Vec<_> = listing.iter().map(|n| (n.name.as_str(), n.is_dir, n.size)).collect();
    println!("[sftp] list {work}: {shape:?}");
    assert_eq!(shape, [("sub", true, shape[0].2), ("Blob.bin", false, 300_000), ("empty.txt", false, 0)]);
    assert_eq!(listing[1].path, blob);

    assert!(conn.sftp_exists(&blob).await);
    assert!(!conn.sftp_exists(&format!("{work}/missing")).await);

    let found = ok("search", conn.sftp_search(work, "blob")).await;
    assert_eq!(found.len(), 1, "case-insensitive search: {found:?}");
    assert_eq!((found[0].path.as_str(), found[0].is_dir, found[0].size), (blob.as_str(), false, 300_000));

    // Eight reads in flight on the one cached SFTP channel.
    let started = Instant::now();
    let reads = futures::future::join_all((0..8).map(|_| conn.sftp_read(&blob))).await;
    assert!(reads.iter().all(|r| r.as_deref().ok() == Some(payload.as_slice())));
    println!("[sftp] 8 concurrent 300 KB reads on one channel: ok in {:?}", started.elapsed());

    let renamed = format!("{work}/renamed.bin");
    ok("rename", conn.sftp_rename(&blob, &renamed)).await;
    assert!(!conn.sftp_exists(&blob).await && conn.sftp_exists(&renamed).await);

    // A missing file is the server's verdict, not a privilege problem: it must
    // come back as itself, not as a sudo prompt.
    let missing = err("read missing", conn.sftp_read(&format!("{work}/nope"))).await;
    println!("[sftp] read of a missing file -> {missing:?}");
    assert!(missing.to_lowercase().contains("no such file"), "{missing}");
    assert_ne!(missing, SUDO_PASSWORD_REQUIRED);

    // The session survives the failure above.
    assert_eq!(ok("read after error", conn.sftp_read(&renamed)).await, payload);

    ok("mkdir deep", conn.sftp_create_dir(&format!("{work}/sub/a"))).await;
    ok("mkdir deeper", conn.sftp_create_dir(&format!("{work}/sub/a/b"))).await;
    ok("write deep", conn.sftp_write(&format!("{work}/sub/a/b/f.txt"), b"x")).await;
    ok("write mid", conn.sftp_write(&format!("{work}/sub/a/g.txt"), b"y")).await;
    ok("delete file", conn.sftp_delete(&renamed, false)).await;
    ok("delete tree", conn.sftp_delete(&format!("{work}/sub"), true)).await;
    assert!(!conn.sftp_exists(&renamed).await && !conn.sftp_exists(&format!("{work}/sub")).await);
    println!("[sftp] rename, delete file, recursive delete of a 3-level tree: ok");

    // Account and permission helpers (plain commands).
    assert!(ok("user info", conn.get_user_info()).await.contains("testuser"));
    assert!(ok("permissions", conn.sftp_get_permissions(work)).await.contains("testuser"));
    let probe = format!("{work}/chmodme");
    ok("touch", conn.sftp_create_file(&probe)).await;
    ok("chmod full", conn.upgrade_access(&probe, "full")).await;
    assert_eq!(run(&conn, &format!("stat -c %a {probe}")).await, "777");
    println!("[sftp] user info, permissions, upgrade_access(full): ok");
}

// ── SFTP: transfers ───────────────────────────────────────────────────────────

async fn sftp_transfers(app: &AppHandle, work: &str, local: &Path) {
    let conn = login(app, "live-xfer").await;
    let progress = Tap::new(app, "transfer-progress");

    let big = local.join("big.bin");
    write_random(&big, 40 * 1024 * 1024);
    let want = sha_file(&big);
    let remote_big = format!("{work}/big.bin");

    let t = Instant::now();
    ok("upload big", conn.sftp_upload(app, big.to_str().unwrap(), &remote_big)).await;
    let up = t.elapsed();
    assert_eq!(run(&conn, &format!("sha256sum {remote_big} | cut -d' ' -f1")).await, want, "uploaded bytes differ");
    let back = local.join("big-back.bin");
    let t = Instant::now();
    ok("download big", conn.sftp_download(app, &remote_big, back.to_str().unwrap())).await;
    let down = t.elapsed();
    assert_eq!(sha_file(&back), want, "downloaded bytes differ");
    println!(
        "[xfer] 40 MiB up in {up:?} ({:.0} MiB/s), down in {down:?} ({:.0} MiB/s), sha256 matches remote and local",
        40.0 / up.as_secs_f64(),
        40.0 / down.as_secs_f64()
    );

    let events = progress.json();
    let status = |s: &str, name: &str| events.iter().any(|e| e["status"] == s && e["filename"] == name);
    assert!(status("uploading", "big.bin") && status("finished", "big.bin"), "upload progress events");
    assert!(status("downloading", "big.bin"), "download progress events");
    assert!(events.iter().all(|e| e["progress"].as_f64().map_or(true, |p| (0.0..=1.0).contains(&p))));

    // A folder, empty and nested directories included.
    let tree = local.join("tree");
    std::fs::create_dir_all(tree.join("sub/deep")).unwrap();
    std::fs::create_dir_all(tree.join("empty_dir")).unwrap();
    std::fs::write(tree.join("a.txt"), "hello").unwrap();
    write_random(&tree.join("sub/b.bin"), 3 * 1024 * 1024);
    std::fs::write(tree.join("sub/deep/c.txt"), "deep").unwrap();
    let remote_tree = format!("{work}/tree-up");
    ok("upload tree", conn.sftp_upload(app, tree.to_str().unwrap(), &remote_tree)).await;
    let down_tree = local.join("tree-down");
    ok("download tree", conn.sftp_download(app, &remote_tree, down_tree.to_str().unwrap())).await;
    let (sent, got) = (tree_digest(&tree), tree_digest(&down_tree));
    println!("[xfer] folder round trip: {} entries, identical = {}", sent.len(), sent == got);
    assert_eq!(sent, got, "a folder must come back exactly as it went up");
    assert_eq!(
        run(&conn, &format!("cd {remote_tree} && find . -mindepth 1 | wc -l")).await,
        sent.len().to_string()
    );

    // Failures are reported, not swallowed, and tell the UI.
    let before = progress.json().len();
    let missing = local.join("does-not-exist.bin");
    let e = err("upload missing", conn.sftp_upload(app, missing.to_str().unwrap(), &format!("{work}/x"))).await;
    println!("[xfer] upload of a missing local file -> {e:?}");
    let e2 = err("download missing", conn.sftp_download(app, &format!("{work}/absent"), local.join("absent").to_str().unwrap())).await;
    println!("[xfer] download of a missing remote file -> {e2:?}");
    eventually("two error events", 5, || {
        progress.json()[before..].iter().filter(|e| e["status"] == "error").count() >= 2
    })
    .await;
}

// ── SFTP: refused operations fall back to sudo ────────────────────────────────

async fn sudo_fallbacks(app: &AppHandle, local: &Path) {
    let secret = "/opt/servera-live/secret.txt";
    let writable = "/opt/servera-live-w";

    // No sudo password stored: the refusal must turn into the sentinel the UI
    // reacts to, which proves the russh-sftp error text matched.
    let plain = login(app, "live-sudo-none").await;
    for (what, e) in [
        ("read", err("read secret", plain.sftp_read(secret)).await),
        ("list", err("list secret dir", plain.sftp_list("/opt/servera-live")).await),
        ("write", err("write protected", plain.sftp_write(&format!("{writable}/a.txt"), b"x")).await),
        ("mkdir", err("mkdir protected", plain.sftp_create_dir(&format!("{writable}/d"))).await),
        ("touch", err("touch protected", plain.sftp_create_file(&format!("{writable}/t"))).await),
        ("download", err("download secret", plain.sftp_download(app, secret, local.join("denied").to_str().unwrap())).await),
    ] {
        // The download wraps it in "Could not stage ...", which the UI matches
        // by substring; the others return it bare.
        assert!(e.contains(SUDO_PASSWORD_REQUIRED), "{what} without a sudo password: {e}");
    }
    println!("[sudo] six refused operations without a sudo password -> {SUDO_PASSWORD_REQUIRED}");

    let mut wrong = login(app, "live-sudo-wrong").await;
    wrong.set_sudo_password(Some("not-the-password".into()));
    assert_eq!(err("wrong pw", wrong.sftp_read(secret)).await, SUDO_PASSWORD_INCORRECT);
    println!("[sudo] wrong sudo password -> {SUDO_PASSWORD_INCORRECT}");

    let mut conn = login(app, "live-sudo").await;
    conn.set_sudo_password(Some("testpass".into()));
    assert_eq!(ok("read secret", conn.sftp_read(secret)).await, b"top-secret\n");
    let names: Vec<_> = ok("list secret dir", conn.sftp_list("/opt/servera-live")).await.into_iter().map(|n| n.name).collect();
    assert_eq!(names, ["secret.txt"]);
    assert!(conn.sftp_exists(secret).await, "a path inside a closed directory still exists");
    assert!(!conn.sftp_exists("/opt/servera-live/missing").await);

    let new = format!("{writable}/new.txt");
    ok("write protected", conn.sftp_write(&new, b"written as root")).await;
    assert_eq!(sh(TEST, None, &format!("cat {new}; stat -c ' %U' {new}")), "written as root root");
    ok("mkdir protected", conn.sftp_create_dir(&format!("{writable}/d1"))).await;
    ok("touch protected", conn.sftp_create_file(&format!("{writable}/d1/t"))).await;
    let renamed = format!("{writable}/renamed.txt");
    ok("rename protected", conn.sftp_rename(&new, &renamed)).await;
    assert!(conn.sftp_exists(&renamed).await && !conn.sftp_exists(&new).await);
    ok("delete protected file", conn.sftp_delete(&renamed, false)).await;
    ok("delete protected dir", conn.sftp_delete(&format!("{writable}/d1"), true)).await;
    assert_eq!(sh(TEST, None, &format!("ls -A {writable} | wc -l")), "0");
    println!("[sudo] read, list, exists, write, mkdir, touch, rename, delete in root-only paths: ok");

    // Transfers through staging.
    let up = local.join("up.bin");
    write_random(&up, 2 * 1024 * 1024);
    let remote_up = format!("{writable}/up.bin");
    ok("upload protected", conn.sftp_upload(app, up.to_str().unwrap(), &remote_up)).await;
    assert_eq!(sh(TEST, None, &format!("sha256sum {remote_up} | cut -d' ' -f1")), sha_file(&up));
    let tree = local.join("sudo-tree");
    std::fs::create_dir_all(tree.join("in")).unwrap();
    std::fs::write(tree.join("in/x.txt"), "x").unwrap();
    ok("upload tree protected", conn.sftp_upload(app, tree.to_str().unwrap(), &format!("{writable}/sudo-tree"))).await;
    assert_eq!(sh(TEST, None, &format!("cat {writable}/sudo-tree/in/x.txt")), "x");
    let got = local.join("secret-copy.txt");
    ok("download secret", conn.sftp_download(app, secret, got.to_str().unwrap())).await;
    assert_eq!(std::fs::read(&got).unwrap(), b"top-secret\n");
    let got_dir = local.join("secret-dir");
    ok("download secret dir", conn.sftp_download(app, "/opt/servera-live", got_dir.to_str().unwrap())).await;
    assert_eq!(std::fs::read(got_dir.join("secret.txt")).unwrap(), b"top-secret\n");
    let leftovers = sh(TEST, None, "ls /tmp | grep -c '^servera_' || true");
    assert_eq!(leftovers, "0", "staging files must be removed");
    println!("[sudo] upload file/folder and download file/folder through root staging; no staging left in /tmp");

    // Ownership change needs root outright; exec_command_auto escalates a refusal.
    sh(TEST, None, &format!("chown root:root {remote_up}"));
    ok("own", conn.upgrade_access(&remote_up, "own")).await;
    assert_eq!(sh(TEST, None, &format!("stat -c %U:%G {remote_up}")), "testuser:users");
    assert_eq!(ok("auto", conn.exec_command_auto("cat /opt/servera-live/secret.txt")).await.trim(), "top-secret");
    println!("[sudo] upgrade_access(own) chowned to the login user, not root; exec_command_auto escalated");
}

// ── The editor's save ─────────────────────────────────────────────────────────

/// `sftp_write` is the editor's save. It must never leave a file shorter than
/// either its old or its new contents, and it must change only the contents.
async fn editor_saves(app: &AppHandle, work: &str) {
    let conn = login(app, "live-save").await;
    let dir = format!("{work}/saves");
    ok("saves dir", conn.sftp_create_dir(&dir)).await;
    ok("saves subdir", conn.sftp_create_dir(&format!("{dir}/sub"))).await;
    let attrs = |path: &str| sh(TEST, None, &format!("stat -c '%i %a %h %U:%G' '{path}'"));

    // The connection drops mid-save. A watcher inside the container (so it
    // reacts in milliseconds, not a docker round trip) waits for the save to
    // start (a staging file appears, or the target itself changes size),
    // kills every sshd session process (this connection's is the only one
    // left, and this sshd serves SFTP in-process, so the whole connection
    // goes, as it would on a network drop), then records the staging file's
    // mode. By pid, not by open file: root here has no CAP_SYS_PTRACE and
    // sshd makes its sessions non-dumpable, so their /proc fds are unreadable.
    let victim = format!("{dir}/victim.bin");
    let original: Vec<u8> = (0..=255u8).cycle().take(1024 * 1024).collect();
    ok("seed victim", conn.sftp_write(&victim, &original)).await;
    let want_sha = sh(TEST, None, &format!("sha256sum '{victim}' | cut -d' ' -f1"));
    sh_stdin(
        TEST,
        "cat > /tmp/servera-watcher.sh",
        &format!(
            "rm -f /tmp/servera-watch\n\
             touch /tmp/servera-watch-ready\n\
             while [ \"$(stat -c %s '{victim}')\" = {size} ] && ! ls /tmp/servera-save-* >/dev/null 2>&1; do :; done\n\
             pids=$(ps -eo pid,args | awk '/sshd/ && !/listener/ && !/awk/ {{ print $1 }}')\n\
             kill -KILL $pids\n\
             stat -c %a /tmp/servera-save-* > /tmp/servera-watch 2>/dev/null\n\
             echo \"killed $pids\" >> /tmp/servera-watch\n",
            size = original.len()
        ),
    );
    sh(TEST, None, "rm -f /tmp/servera-watch-ready");
    let (started, out) = docker(&["exec", "-d", TEST, "timeout", "60", "sh", "/tmp/servera-watcher.sh"]);
    assert!(started, "start the watcher: {out}");
    eventually("the watcher is running", 10, || sh_status(TEST, None, "test -e /tmp/servera-watch-ready").0).await;
    let new_contents = vec![b'n'; 128 * 1024 * 1024];
    let t = Instant::now();
    let result = bounded("save cut off mid-transfer", conn.sftp_write(&victim, &new_contents)).await;
    let took = t.elapsed();
    drop(conn);
    let seen = sh(TEST, None, "cat /tmp/servera-watch");
    println!("[save] connection killed mid-save -> {result:?} after {took:?}; watcher saw {seen:?}");
    assert!(result.is_err(), "the save must have been cut off");
    assert!(seen.lines().any(|l| l.len() > "killed ".len() && l.starts_with("killed ")), "the watcher must have fired: {seen:?}");
    let (size_after, sha_after) = (
        sh(TEST, None, &format!("stat -c %s '{victim}'")),
        sh(TEST, None, &format!("sha256sum '{victim}' | cut -d' ' -f1")),
    );
    assert!(
        sha_after == want_sha,
        "an interrupted save must leave the old contents in full: the file is now {size_after} bytes, was {}",
        original.len()
    );
    assert_eq!(seen.lines().next(), Some("600"), "the staging file must be private");
    // The connection that would have removed the staging file is gone.
    let stranded = sh(TEST, None, "ls /tmp | grep -c '^servera-save-' || true");
    sh(TEST, None, "rm -f /tmp/servera-save-*");
    let conn = login(app, "live-save-again").await;
    ok("save after the failure", conn.sftp_write(&victim, b"recovered")).await;
    assert_eq!(sh(TEST, None, &format!("cat '{victim}'")), "recovered");
    assert_eq!(sh(TEST, None, "ls /tmp | grep -c '^servera-save-' || true"), "0", "staging file left behind");
    println!(
        "[save] connection killed mid-save: 1 MiB original intact, staging was 0600 ({stranded} stranded by the dead connection); next save ok"
    );

    // Through a symlink: the file it points at is rewritten in place, so its
    // inode, mode, owner and hard link survive, and the link stays a link.
    let target = format!("{dir}/target.conf");
    sh(
        TEST,
        Some("testuser"),
        &format!(
            "cd '{dir}' && printf 'old contents, longer than the new\\n' > target.conf && chmod 751 target.conf \
             && ln -s target.conf link.conf && ln target.conf hard.conf"
        ),
    );
    let before = attrs(&target);
    ok("save through a symlink", conn.sftp_write(&format!("{dir}/link.conf"), b"new\n")).await;
    assert_eq!(sh(TEST, None, &format!("cat '{target}'")), "new");
    assert_eq!(attrs(&target), before, "inode, mode, link count and owner must not change");
    assert_eq!(sh(TEST, None, &format!("readlink '{dir}/link.conf'")), "target.conf");
    assert_eq!(sh(TEST, None, &format!("cat '{dir}/hard.conf'")), "new");
    println!("[save] through a symlink: in place, {before} unchanged, link and hard link intact");

    // A new file, an emptied file, and a directory, which must be refused
    // without a copy appearing inside it.
    let fresh = format!("{dir}/fresh.txt");
    ok("save a new file", conn.sftp_write(&fresh, b"fresh")).await;
    assert_eq!(ok("read new", conn.sftp_read(&fresh)).await, b"fresh");
    ok("save empty", conn.sftp_write(&fresh, b"")).await;
    assert_eq!(ok("read emptied", conn.sftp_read(&fresh)).await, b"");
    let e = err("save onto a directory", conn.sftp_write(&format!("{dir}/sub"), b"x")).await;
    assert!(e.to_lowercase().contains("is a directory"), "{e}");
    assert_eq!(sh(TEST, None, &format!("ls -A '{dir}/sub' | wc -l")), "0");
    println!("[save] new file, empty save, directory refused -> {e:?}");

    // Elevated: a root-owned 0640 file in a directory the login user cannot
    // enter keeps its owner and mode.
    let mut su = login(app, "live-save-sudo").await;
    su.set_sudo_password(Some("testpass".into()));
    let root_file = "/opt/servera-live/root.conf";
    sh(TEST, None, &format!("printf 'root old contents\\n' > {root_file} && chmod 640 {root_file}"));
    ok("elevated save", su.sftp_write(root_file, b"root new\n")).await;
    assert_eq!(sh(TEST, None, &format!("cat {root_file}; stat -c ' %U:%G %a' {root_file}")), "root new\n root:root 640");
    assert_eq!(ok("elevated read", su.sftp_read(root_file)).await, b"root new\n");
    assert_eq!(sh(TEST, None, "ls /tmp | grep -c '^servera-save-' || true"), "0", "staging file left behind");
    println!("[save] elevated save kept root:root 640; no staging left in /tmp");
}

// ── A server that stops answering mid-save ────────────────────────────────────

/// Freeze the container `after` the call, for `for_secs`, on its own thread.
fn freeze(after: Duration, for_secs: u64) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        std::thread::sleep(after);
        let (paused, out) = docker(&["pause", TEST]);
        assert!(paused, "docker pause: {out}");
        std::thread::sleep(Duration::from_secs(for_secs));
        let (resumed, out) = docker(&["unpause", TEST]);
        assert!(resumed, "docker unpause: {out}");
    })
}

/// What the ssh2 build showed as "Timed out waiting on socket" on a save and
/// then "[Session(-9)] Timed out waiting on socket" on every later open: the
/// server (or the network) stops answering in the middle of a save. A short
/// stall must only delay the save. One past the SFTP request timeout must
/// fail it without touching the file, and the next open on the same
/// connection must work.
async fn stalled_saves(app: &AppHandle, work: &str) {
    let conn = login(app, "live-stall").await;
    let file = format!("{work}/stall.env");
    let original = b"KEY=value\nOTHER=thing\n".repeat(1000);
    ok("seed", conn.sftp_write(&file, &original)).await;
    let payload = vec![b'x'; 64 * 1024 * 1024];

    let stall = freeze(Duration::from_millis(300), 10);
    let t = Instant::now();
    ok("save through a 10 s stall", conn.sftp_write(&file, &payload)).await;
    let took = t.elapsed();
    stall.join().unwrap();
    assert!(took >= Duration::from_secs(10), "the stall must have hit the save in flight ({took:?})");
    assert_eq!(sh(TEST, None, &format!("stat -c %s '{file}'")), payload.len().to_string());
    println!("[stall] server frozen 10 s mid-save: the save waited and completed in {took:?}");

    ok("reseed", conn.sftp_write(&file, &original)).await;
    let want = sh(TEST, None, &format!("sha256sum '{file}' | cut -d' ' -f1"));
    let stall = freeze(Duration::from_millis(300), 35);
    let t = Instant::now();
    let e = err("save through a 35 s stall", conn.sftp_write(&file, &payload)).await;
    let took = t.elapsed();
    stall.join().unwrap();
    println!("[stall] server frozen 35 s mid-save -> {e:?} after {took:?}");
    assert!(e.contains("the file was not changed"), "{e}");
    assert_eq!(sh(TEST, None, &format!("sha256sum '{file}' | cut -d' ' -f1")), want, "the file must be untouched");
    assert_eq!(ok("open after the failed save", conn.sftp_read(&file)).await, original);
    ok("save after the failed save", conn.sftp_write(&file, b"KEY=new\n")).await;
    assert_eq!(sh(TEST, None, &format!("cat '{file}'")), "KEY=new");
    assert_eq!(sh(TEST, None, "ls /tmp | grep -c '^servera-save-' || true"), "0", "staging file left behind");
    println!("[stall] file untouched; open and save on the same connection right after: ok");
}

// ── Through a WireGuard gateway (onetun) ──────────────────────────────────────

const WG: &str = "servera-wg-gw";

/// onetun reports trouble only through the `log` facade, and the app installs
/// no logger, so its warnings and errors are collected here and printed.
static ONETUN_LOG: StdMutex<Vec<String>> = StdMutex::new(Vec::new());
struct OnetunLog;
impl log::Log for OnetunLog {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Warn
    }
    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) {
            ONETUN_LOG.lock().unwrap().push(format!("{} {}: {}", r.level(), r.target(), r.args()));
        }
    }
    fn flush(&self) {}
}
static ONETUN_LOGGER: OnetunLog = OnetunLog;

/// Bring up the gateway at `mtu` (None: the app default) and connect to the
/// target through it, as a profile behind the gateway does.
async fn through_gateway(
    app: &AppHandle,
    local: &Path,
    slot: &crate::wireguard::GatewaySlot,
    mtu: Option<u16>,
    session: &str,
) -> RusshExecConn {
    let conf = local.join("wg-peer1.conf");
    let (copied, out) = docker(&["cp", &format!("{WG}:/config/peer1/peer1.conf"), conf.to_str().unwrap()]);
    assert!(copied, "copy the peer config: {out}");
    let mut wg = crate::ssh_config::wireguard::parse_wireguard_config(&conf)
        .unwrap()
        .expect("a WireGuard config");
    wg.allowed_ips = "172.20.0.0/16".into();
    wg.mtu = mtu;
    let key = wg.private_key.clone().expect("a private key");
    ok("start the gateway", async {
        tokio::task::block_in_place(|| crate::wireguard::start_gateway(app, slot, None, &wg, &key, &[]))
    })
    .await;
    let (_, ip) = docker(&["inspect", "-f", "{{(index .NetworkSettings.Networks \"servera-test-net\").IPAddress}}", TEST]);
    let (host, port) = crate::wireguard::resolve_dial_target(app, slot, ip.trim(), 2222, None).unwrap();
    ok(
        "connect through the gateway",
        RusshExecConn::connect(&host, port, "testuser", Some("testpass"), None, app, session, None),
    )
    .await
}

/// Saving through the in-app WireGuard gateway (onetun). A path that cannot
/// carry full-size packets uphill (PPPoE, mobile, double NAT) used to let the
/// terminal and file opens through, as they send only small packets up, while
/// a save stalled until it timed out and wedged the connection behind it.
async fn wireguard_gateway(app: &AppHandle, work: &str, local: &Path) {
    let _ = log::set_logger(&ONETUN_LOGGER).map(|()| log::set_max_level(log::LevelFilter::Warn));
    let slot: crate::wireguard::GatewaySlot = StdMutex::new(None);
    let dir = format!("{work}/wg");
    sh(TEST, Some("testuser"), &format!("mkdir -p '{dir}' && head -c 2097152 /dev/urandom > '{dir}/2m.bin'"));
    let file = format!("{dir}/app.env");
    let small = b"KEY=value\n".repeat(400);

    let conn = through_gateway(app, local, &slot, None, "live-wg").await;
    ok("clean link: save 4 KB", conn.sftp_write(&file, &small)).await;
    let t = Instant::now();
    assert_eq!(ok("clean link: read 2 MiB", conn.sftp_read(&format!("{dir}/2m.bin"))).await.len(), 2 << 20);
    println!("[wg] clean link: save 4 KB ok, 2 MiB read in {:?}", t.elapsed());
    drop(conn);

    // Packets over 1400 bytes are dropped on the way to the server; the way
    // back is untouched.
    let rule = "INPUT -p udp --dport 51820 -m length --length 1401:65535 -j DROP";
    sh(WG, None, &format!("iptables -I {rule}"));

    let conn = through_gateway(app, local, &slot, Some(1420), "live-wg-1420").await;
    ok("MTU 1420: a command", conn.exec_command("echo alive")).await;
    ok("MTU 1420: open the file", conn.sftp_read(&file)).await;
    let stalled = tokio::time::timeout(Duration::from_secs(15), conn.sftp_write(&file, &small)).await;
    assert!(stalled.is_err(), "with MTU 1420 the save should stall on this path: {stalled:?}");
    println!("[wg] 1400-byte uplink, MTU 1420: command and open ok, save still stalled after 15 s");
    drop(conn);

    let conn = through_gateway(app, local, &slot, None, "live-wg-default").await;
    ok("default MTU: a command", conn.exec_command("echo alive")).await;
    ok("default MTU: open the file", conn.sftp_read(&file)).await;
    let t = Instant::now();
    ok("default MTU: save 4 KB", conn.sftp_write(&file, &small)).await;
    assert_eq!(ok("default MTU: read it back", conn.sftp_read(&file)).await, small);
    println!("[wg] 1400-byte uplink, default MTU: command, open and save ok (save in {:?})", t.elapsed());
    drop(conn);

    sh(WG, None, &format!("iptables -D {rule}"));
    for line in ONETUN_LOG.lock().unwrap().iter().take(10) {
        println!("[wg] onetun: {line}");
    }
    crate::wireguard::stop_gateway(app, &slot);
}

// ── Log streams ───────────────────────────────────────────────────────────────

async fn log_streams(app: &AppHandle, work: &str) {
    let conn = login(app, "live-log").await;
    let file = format!("{work}/app.log");
    ok("seed log", conn.sftp_write(&file, b"old line\n")).await;

    // A running stream: new lines arrive, stopping it ends the remote tail.
    let ended = Arc::new(AtomicBool::new(false));
    let tap = Tap::new(app, "log-stream:live-log-1");
    let flag = ended.clone();
    let stream = ok(
        "open stream",
        conn.open_log_stream(app.clone(), "live-log-1".into(), &format!("tail -n 0 -f {file}"), false, None, move || {
            flag.store(true, Ordering::SeqCst)
        }),
    )
    .await;
    // `-n 0` only shows what is written after tail starts, and the exec reply
    // comes before the process does, so wait for it.
    let tails = || sh(TEST, None, "ps -eo args | grep -c '[t]ail -n 0 -f'").parse::<usize>().unwrap_or(0);
    eventually("the remote tail is running", 10, || tails() >= 1).await;
    run(&conn, &format!("echo line-one >> {file}; echo line-two >> {file}")).await;
    tap.until_text("line-two").await;
    assert!(tap.text().contains("line-one") && !tap.text().contains("old line"));
    drop(stream);
    eventually("on_end after the handle is dropped", 5, || ended.load(Ordering::SeqCst)).await;
    eventually("remote tail is gone", 10, || tails() == 0).await;
    assert!(!tap.text().contains("__EOF__"), "a stream the UI stopped must not report EOF");
    println!("[log] lines arrive, drop stops the remote tail and calls on_end, no EOF when the caller stopped it");

    // A stream that ends by itself tells the UI.
    let ended = Arc::new(AtomicBool::new(false));
    let tap = Tap::new(app, "log-stream:live-log-2");
    let flag = ended.clone();
    let _stream = ok(
        "open short stream",
        conn.open_log_stream(app.clone(), "live-log-2".into(), "printf 'a\\nb\\n'", false, None, move || {
            flag.store(true, Ordering::SeqCst)
        }),
    )
    .await;
    tap.until_text("__EOF__").await;
    eventually("on_end after the command ends", 5, || ended.load(Ordering::SeqCst)).await;
    assert!(tap.text().contains('a') && tap.text().contains('b'));
    println!("[log] a command that ends -> output then __EOF__, on_end called");

    // Elevated: a root-only file, with and without a password to give sudo.
    let tap = Tap::new(app, "log-stream:live-log-3");
    let _s = ok(
        "open elevated stream",
        conn.open_log_stream(app.clone(), "live-log-3".into(), "cat /opt/servera-live/secret.txt", true, Some("testpass"), || {}),
    )
    .await;
    tap.until_text("top-secret").await;
    tap.until_text("__EOF__").await;
    let tap = Tap::new(app, "log-stream:live-log-4");
    let _s = ok(
        "open elevated stream, no password",
        conn.open_log_stream(app.clone(), "live-log-4".into(), "cat /opt/servera-live/secret.txt", true, None, || {}),
    )
    .await;
    tap.until_text("__EOF__").await;
    assert!(!tap.text().contains("top-secret"), "no password and no passwordless sudo: nothing must leak");
    println!("[log] elevated stream with the sudo password shows the root-only file; without it, EOF and no content");

    // An elevated stream that keeps running, given the sudo password: it must
    // not leave its remote command behind when the stream stops or the
    // connection goes, and the password must never reach the log. GNU `tail -f`
    // notices a closed output pipe by itself, so the command here is one that
    // only ends when told to, as `journalctl -f` does.
    //
    // Older sudo (Ubuntu 20.04/22.04) does not give the command a pty of its own,
    // and so has no hangup to pass on when the channel goes; the rig's newer
    // sudo masks the leak unless that is switched off.
    sh(TEST, None, "printf 'Defaults !use_pty # servera-livetest\\n' >> /etc/sudoers");
    let idle_cmd = "echo elevated-ready; sleep 3607";
    let idle = || sh(TEST, None, "ps -eo args | grep -c '[s]leep 3607'").parse::<usize>().unwrap_or(0);
    let tap = Tap::new(app, "log-stream:live-log-6");
    let stream = ok(
        "open long-running elevated stream",
        conn.open_log_stream(app.clone(), "live-log-6".into(), idle_cmd, true, Some("testpass"), || {}),
    )
    .await;
    tap.until_text("elevated-ready").await;
    eventually("the elevated remote command is running", 10, || idle() >= 1).await;
    assert!(!tap.text().contains("testpass"), "the sudo password must never be echoed into the log: {:?}", tap.text());
    drop(stream);
    eventually("stopping an elevated stream ends its remote command", 10, || idle() == 0).await;

    // The connection going away (what closing the app does) must end it too.
    let target = DialTarget {
        ip: "127.0.0.1",
        port: TEST_PORT,
        user: "testuser",
        password: Some("testpass"),
        private_key: None,
        proxy_jump: None,
    };
    let doomed = ok("dial for disconnect", RusshExecConn::dial(&target, app, "live-log-doomed", Some(RemoteOs::Linux), false)).await;
    let tap = Tap::new(app, "log-stream:live-log-7");
    let _kept = ok(
        "open elevated stream on it",
        doomed.open_log_stream(app.clone(), "live-log-7".into(), idle_cmd, true, Some("testpass"), || {}),
    )
    .await;
    tap.until_text("elevated-ready").await;
    eventually("the elevated remote command is running again", 10, || idle() >= 1).await;
    doomed.disconnect().await;
    eventually("disconnecting ends the elevated remote command", 10, || idle() == 0).await;
    sh(TEST, None, "sed -i '/# servera-livetest/d' /etc/sudoers");
    println!("[log] elevated stream with a password (sudo without use_pty): nothing echoed, remote command ends on stop and on disconnect");

    // A stream on a connection of its own keeps that connection alive.
    let before = sshd_sessions(TEST).len();
    let target = DialTarget {
        ip: "127.0.0.1",
        port: TEST_PORT,
        user: "testuser",
        password: Some("testpass"),
        private_key: None,
        proxy_jump: None,
    };
    let own = ok("dial lean", RusshExecConn::dial(&target, app, "live-log-own", Some(RemoteOs::Linux), false)).await;
    let with_own = sshd_sessions(TEST).len();
    assert!(with_own > before, "the lean connection is a session of its own");
    assert!(own.latency().await.unwrap().is_none(), "a lean connection has no ping channel");
    let tap = Tap::new(app, "log-stream:live-log-5");
    let stream = ok(
        "stream on own connection",
        own.open_log_stream(app.clone(), "live-log-5".into(), &format!("tail -n 0 -f {file}"), false, None, || {}),
    )
    .await;
    drop(own);
    eventually("the remote tail is running", 10, || tails() >= 1).await;
    run(&conn, &format!("echo still-alive >> {file}")).await;
    tap.until_text("still-alive").await;
    assert_eq!(sshd_sessions(TEST).len(), with_own, "the stream keeps its connection open after the dialer let go");
    drop(stream);
    sessions_settle_at(TEST, before, "the stream's own connection closes with it").await;
    println!("[log] a stream on its own connection outlives the handle that dialed it, and takes it down when stopped");
}

// ── Split panes ───────────────────────────────────────────────────────────────

async fn split_panes(app: &AppHandle) {
    let conn = login(app, "live-pane").await;
    assert!(conn.dial_matches("127.0.0.1", TEST_PORT, "testuser"));
    assert!(!conn.dial_matches("127.0.0.1", TEST_PORT + 1, "testuser"));
    assert!(!conn.dial_matches("127.0.0.1", TEST_PORT, "other"));

    let sessions = sshd_sessions(TEST).len();
    let (a, b) = (Tap::new(app, "ssh-output:live-pane-a"), Tap::new(app, "ssh-output:live-pane-b"));
    let pty_a = ok("pane a", conn.open_pty(app.clone(), "live-pane-a".into())).await;
    let pty_b = ok("pane b", conn.open_pty(app.clone(), "live-pane-b".into())).await;
    assert_eq!(sshd_sessions(TEST).len(), sessions, "two panes must not dial two more connections");
    pty_a.send_input("echo AAA_$((20+1))\n").unwrap();
    pty_b.send_input("echo BBB_$((40+2))\n").unwrap();
    a.until_text("AAA_21").await;
    b.until_text("BBB_42").await;
    assert!(!a.text().contains("BBB_42") && !b.text().contains("AAA_21"), "pane output must not cross");
    println!("[panes] two PTYs on one connection: separate output, no extra sshd session");
}

// ── Tunnels ───────────────────────────────────────────────────────────────────

async fn tunnels(app: &AppHandle) {
    // The previous section's connections close a moment after they are dropped.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let idle = sshd_sessions(TEST).len();
    let conn = login(app, "live-tun").await;
    let with_conn = sshd_sessions(TEST).len();
    assert!(with_conn > idle);
    let (handle, forwards, owner) = conn.tunnel_handle();

    // -L to the container's own sshd: a banner proves the path.
    let mut local = ok("start -L", russh_tunnel::start_local_forward(handle.clone(), 0, "127.0.0.1", 2222)).await;
    local.keep_alive(owner.clone());
    let banner = banner_of(local.local_port).await;
    println!("[tunnel] -L 127.0.0.1:{} -> container sshd: {:?}", local.local_port, banner.trim());
    assert!(banner.starts_with("SSH-2.0-"));

    // -D: a SOCKS5 CONNECT to 127.0.0.1:2222 as the server sees it.
    let socks = ok("start -D", russh_tunnel::start_dynamic_forward(handle.clone(), 0)).await;
    let mut sock = ok("socks connect", tokio::net::TcpStream::connect(("127.0.0.1", socks.local_port))).await;
    sock.write_all(&[5, 1, 0]).await.unwrap();
    let mut greeting = [0u8; 2];
    sock.read_exact(&mut greeting).await.unwrap();
    assert_eq!(greeting, [5, 0]);
    sock.write_all(&[5, 1, 0, 1, 127, 0, 0, 1, (2222u16 >> 8) as u8, (2222u16 & 0xff) as u8]).await.unwrap();
    let mut reply = [0u8; 10];
    sock.read_exact(&mut reply).await.unwrap();
    assert_eq!((reply[0], reply[1]), (5, 0), "SOCKS CONNECT must succeed: {reply:?}");
    let mut buf = [0u8; 16];
    let n = ok("socks banner", sock.read(&mut buf)).await;
    assert!(buf[..n].starts_with(b"SSH-2.0-"));
    println!("[tunnel] -D SOCKS5 CONNECT 127.0.0.1:2222 -> {:?}", String::from_utf8_lossy(&buf[..n]).trim());

    // -R: the server listens on 18081 and hands connections to a listener here.
    let here = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let here_port = here.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = here.accept().await {
            let _ = s.write_all(b"from-the-local-side\n").await;
        }
    });
    let remote = ok("start -R", russh_tunnel::start_remote_forward(handle.clone(), forwards, 18081, "127.0.0.1", here_port)).await;
    let reach = "timeout 10 bash -c 'exec 3<>/dev/tcp/127.0.0.1/18081; head -n1 <&3'";
    let (reached, out) = sh_status(TEST, Some("testuser"), reach);
    println!("[tunnel] -R :18081 on the server -> local listener: {:?}", out.trim());
    assert!(reached && out.contains("from-the-local-side"), "{out}");
    drop(remote);
    eventually("the server stops listening on 18081", 10, || !sh_status(TEST, Some("testuser"), reach).0).await;
    println!("[tunnel] dropping the -R tunnel cancelled the server-side listener");

    // The tunnel holds the connection: closing the session's own handle
    // (what closing a terminal does) must not break it.
    drop(conn);
    drop(handle);
    drop(socks);
    assert!(banner_of(local.local_port).await.starts_with("SSH-2.0-"), "-L must outlive the session that made it");
    assert_eq!(sshd_sessions(TEST).len(), with_conn, "the -L tunnel keeps the connection open");
    let port = local.local_port;
    drop(local);
    drop(owner);
    eventually("the -L port is closed", 10, || std::net::TcpStream::connect(("127.0.0.1", port)).is_err()).await;
    sessions_settle_at(TEST, idle, "the connection closes with its last tunnel").await;
    println!("[tunnel] -L outlived the session that made it, kept its connection open, and closed both when dropped");

    // Through a jump host: the tunnel must keep the jump session alive too,
    // which the target session it holds does not (that is what `owner` is for).
    app.state::<crate::AppState>().set_auto_trust("live-tun-chain", true);
    let jump_idle = super::live_test::bastion_sshd_sessions().len();
    let hop = JumpHop {
        host: "127.0.0.1".into(),
        port: 12223,
        user: "bastion".into(),
        password: Some("bastionpass".into()),
        private_key: None,
    };
    let chained = ok(
        "chain for a tunnel",
        RusshExecConn::connect_via_jumps(
            &[hop], "servera-russh-test", 2222, "testuser", Some("testpass"), None, app, "live-tun-chain", None,
        ),
    )
    .await;
    let (handle, _forwards, owner) = chained.tunnel_handle();
    let mut tunnel = ok("-L through a jump", russh_tunnel::start_local_forward(handle.clone(), 0, "127.0.0.1", 2222)).await;
    tunnel.keep_alive(owner);
    drop(handle);
    drop(chained);
    let jump_busy = super::live_test::bastion_sshd_sessions().len();
    assert!(jump_busy > jump_idle, "the jump session is open");
    assert!(banner_of(tunnel.local_port).await.starts_with("SSH-2.0-"), "a tunnel over a jump host outlives its session");
    assert_eq!(super::live_test::bastion_sshd_sessions().len(), jump_busy, "the jump session stays up under the tunnel");
    drop(tunnel);
    eventually("the jump session closes with the tunnel", 20, || {
        super::live_test::bastion_sshd_sessions().len() <= jump_idle
    })
    .await;
    println!("[tunnel] -L through a jump host kept the jump session alive after its session closed, and released it when dropped");
}

// ── The Tauri commands, called the way the UI calls them ──────────────────────
//
// The sections above drive `RusshExecConn`. This one drives `main.rs` on top of
// it: the session registry, split panes, the log-stream registry, tunnel reuse,
// saved-profile connects, fleet, and teardown. The app-data dir is the
// throwaway one the harness swapped in, so the profile store used here is not
// the user's. Credentials are never taken from the OS keyring: the profile
// authenticates with a key file.

async fn commands(app: &AppHandle, work: &str, local: &Path) {
    let st = || app.state::<crate::AppState>();
    let main = "cmd-main";
    let ip = || "127.0.0.1".to_string();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let idle = sshd_sessions(TEST).len();

    // A primary session: connection, PTY, probes.
    let fingerprint = ok(
        "start_ssh_session",
        crate::start_ssh_session(
            app.clone(), st(), main.into(), ip(), "testuser".into(), TEST_PORT, Some("testpass".into()), None, None, None,
        ),
    )
    .await;
    assert!(fingerprint.len() > 10, "{fingerprint:?}");
    assert!(st().get_conn(main).is_some() && st().get_russh_pty(main).is_some());

    let main_out = Tap::new(app, "ssh-output:cmd-main");
    crate::send_ssh_input(st(), main.into(), "echo CMD_$((6*7))\n".into()).unwrap();
    main_out.until_text("CMD_42").await;
    crate::resize_terminal(st(), main.into(), 100, 30).unwrap();
    assert_eq!(ok("exec", crate::exec_ssh_command(st(), main.into(), "whoami".into(), None)).await.trim(), "testuser");
    // The sudo dialog, answered from here the way the UI would: each request
    // takes the next queued answer, and "no" once the queue is empty.
    let answers: Arc<StdMutex<VecDeque<(bool, Option<String>)>>> = Arc::default();
    let dialogs: Arc<StdMutex<Vec<serde_json::Value>>> = Arc::default();
    let listener = {
        let (app_in, answers, dialogs) = (app.clone(), answers.clone(), dialogs.clone());
        app.listen("sudo-request", move |e| {
            let request: serde_json::Value = serde_json::from_str(e.payload()).unwrap();
            let id = request["request_id"].as_str().unwrap().to_string();
            dialogs.lock().unwrap().push(request);
            let (approved, password) = answers.lock().unwrap().pop_front().unwrap_or((false, None));
            crate::resolve_sudo_request(app_in.state::<crate::AppState>(), id, approved, password, false);
        })
    };
    assert_eq!(
        err("sudo exec, no password", crate::exec_ssh_command_sudo(st(), main.into(), "whoami".into(), Some(true))).await,
        SUDO_PASSWORD_REQUIRED
    );
    {
        let asked = || dialogs.lock().unwrap().len();
        let last = |key: &str| dialogs.lock().unwrap().last().unwrap()[key].clone();
        let marker = "/opt/servera-live-w/gate";
        let touch = format!("touch {marker}");
        let exists = || sh_status(TEST, None, &format!("test -e {marker}")).0;
        // The read above asked for the password only, and was dismissed.
        assert_eq!((asked(), last("confirm"), last("needs_password")), (1, false.into(), true.into()));

        // A change that is declined never runs.
        let e = err("declined", crate::exec_ssh_command_sudo(st(), main.into(), touch.clone(), None)).await;
        assert!(e.starts_with(crate::sudo_gate::SUDO_CANCELLED), "{e}");
        assert!(!exists(), "a declined command must not run");
        assert_eq!((last("confirm"), last("needs_password")), (true.into(), true.into()));

        // Approved with a wrong password: asked again, then it runs.
        answers.lock().unwrap().extend([(true, Some("wrong".to_string())), (true, Some("testpass".to_string()))]);
        ok("approved", crate::exec_ssh_command_sudo(st(), main.into(), touch.clone(), None)).await;
        assert!(exists(), "the approved command ran");
        assert_eq!((last("confirm"), last("wrong_password")), (false.into(), true.into()));

        // The password is kept for the session: the next change only confirms,
        // and a read asks nothing at all.
        let before = asked();
        answers.lock().unwrap().push_back((true, None));
        ok("remove", crate::exec_ssh_command_sudo(st(), main.into(), format!("rm {marker}"), None)).await;
        assert_eq!((asked() - before, last("confirm"), last("needs_password")), (1, true.into(), false.into()));
        let who = ok("read", crate::exec_ssh_command_sudo(st(), main.into(), "whoami".into(), Some(true))).await;
        assert_eq!((who.trim(), asked() - before), ("root", 1));

        // The auto path confirms too, only when it actually has to escalate.
        let before = asked();
        ok("plain change", crate::exec_ssh_command(st(), main.into(), "true".into(), None)).await;
        assert_eq!(asked(), before, "no root needed, no dialog");
        let e = err("escalating", crate::exec_ssh_command(st(), main.into(), touch.clone(), None)).await;
        assert!(e.starts_with(crate::sudo_gate::SUDO_CANCELLED), "{e}");
        assert!(!exists());
        app.unlisten(listener);
        println!("[cmd] sudo dialog: declined commands did not run; wrong password re-asked; reads never confirmed");
    }
    let latency = ok("latency", crate::get_connection_latency(st(), main.into())).await;
    assert!(latency.is_some(), "a primary connection has a latency channel");
    let meta = ok("metadata", crate::get_system_metadata(st(), main.into())).await;
    let metrics = ok("metrics", crate::get_standard_metrics(st(), main.into())).await;
    println!("[cmd] session: fingerprint {}, latency {:?} ms, package manager {}, metrics {}", short_fp(&fingerprint), latency, meta["manager"], serde_json::to_string(&metrics).unwrap_or_default());
    assert_eq!(err("unknown session", crate::exec_ssh_command(st(), "nope".into(), "id".into(), None)).await, "No exec session found");

    // SFTP commands over that session.
    let dir = format!("{work}/cmd");
    ok("mkdir", crate::sftp_create_dir(st(), main.into(), dir.clone())).await;
    ok("write", crate::sftp_write(st(), main.into(), format!("{dir}/a.txt"), b"hello".to_vec())).await;
    let read = ok("read", crate::sftp_read(st(), main.into(), format!("{dir}/a.txt"))).await;
    match tauri::ipc::IpcResponse::body(read) {
        Ok(tauri::ipc::InvokeResponseBody::Raw(bytes)) => assert_eq!(bytes, b"hello"),
        _ => panic!("sftp_read must answer with raw bytes, not JSON"),
    }
    ok("rename", crate::sftp_rename(st(), main.into(), format!("{dir}/a.txt"), format!("{dir}/b.txt"))).await;
    let names: Vec<_> = ok("list", crate::sftp_list(st(), main.into(), dir.clone())).await.into_iter().map(|n| n.name).collect();
    assert_eq!(names, ["b.txt"]);
    let exists = |path: String| async move {
        ok("exists", crate::check_path_exists(app.state(), Some(main.into()), "remote".into(), path)).await
    };
    assert!(exists(format!("{dir}/b.txt")).await && !exists(format!("{dir}/a.txt")).await);
    assert!(ok("exists, local", crate::check_path_exists(st(), None, "local".into(), local.to_str().unwrap().into())).await);
    let up = local.join("cmd-up.txt");
    std::fs::write(&up, "uploaded").unwrap();
    ok("upload", crate::sftp_upload(app.clone(), st(), main.into(), up.to_str().unwrap().into(), format!("{dir}/up.txt"))).await;
    let down = local.join("cmd-down.txt");
    ok("download", crate::sftp_download(app.clone(), st(), main.into(), format!("{dir}/up.txt"), down.to_str().unwrap().into())).await;
    assert_eq!(std::fs::read_to_string(&down).unwrap(), "uploaded");
    assert_eq!(ok("search", crate::sftp_search(st(), main.into(), dir.clone(), "UP".into())).await.len(), 1);
    assert!(ok("user info", crate::get_remote_user_info(st(), main.into())).await.contains("testuser"));
    assert!(ok("permissions", crate::sftp_get_permissions(st(), main.into(), dir.clone())).await.contains("testuser"));
    ok("exec bit", crate::upgrade_remote_access(st(), main.into(), format!("{dir}/b.txt"), "exec".into())).await;
    ok("delete", crate::sftp_delete(st(), main.into(), dir.clone(), true)).await;
    assert!(!exists(dir.clone()).await);
    println!("[cmd] sftp commands: mkdir, write, read, rename, list, exists, upload, download, search, info, permissions, chmod, delete: ok");

    // A split pane: a terminal on the host's own connection.
    let shells = || {
        sh(TEST, None, "ps -eo user,args | awk '$1==\"testuser\" && $2 !~ /sshd/' | wc -l").parse::<usize>().unwrap_or(0)
    };
    let (sessions0, shells0) = (sshd_sessions(TEST).len(), shells());
    let pane_out = Tap::new(app, "ssh-output:cmd-pane");
    let pane_fp = ok(
        "pane",
        crate::start_ssh_session(
            app.clone(), st(), "cmd-pane".into(), ip(), "testuser".into(), TEST_PORT, Some("testpass".into()), None, None, Some(false),
        ),
    )
    .await;
    assert_eq!(pane_fp, fingerprint, "a pane reports the host's key");
    assert_eq!(sshd_sessions(TEST).len(), sessions0, "a pane must not dial a second connection");
    assert!(st().get_conn("cmd-pane").is_none() && st().get_russh_pty("cmd-pane").is_some());
    crate::send_ssh_input(st(), "cmd-pane".into(), "echo PANE_$((5*5))\n".into()).unwrap();
    pane_out.until_text("PANE_25").await;
    assert!(!main_out.text().contains("PANE_25"), "pane output stays in the pane");
    eventually("the pane's shell is running", 10, || shells() == shells0 + 1).await;
    crate::close_ssh_session(st(), "cmd-pane".into());
    eventually("closing the pane ends its shell on the server", 10, || shells() == shells0).await;
    assert_eq!(ok("exec after pane closed", crate::exec_ssh_command(st(), main.into(), "echo alive".into(), None)).await.trim(), "alive");
    println!("[cmd] split pane: shares the connection, output separate, closing it ends its remote shell, host unaffected");

    // Tunnels: reuse the session's connection, or dial one that the tunnel owns.
    let tunnel = |id: &'static str, session: &'static str| {
        crate::create_tunnel(
            app.clone(), app.state(), session.into(), id.into(), "local".into(), 0, Some("127.0.0.1".into()), Some(2222),
            "127.0.0.1".into(), "testuser".into(), TEST_PORT, Some("testpass".into()), None, None, None,
        )
    };
    let reused = ok("tunnel on the session", tunnel("cmd-t1", main)).await;
    assert!(banner_of(reused.local_port).await.starts_with("SSH-2.0-"));
    assert_eq!(sshd_sessions(TEST).len(), sessions0, "a tunnel on a session rides its connection");
    assert!(crate::get_active_tunnels(st()).iter().any(|t| t.id == "cmd-t1" && t.local_port == reused.local_port));
    let own = ok("tunnel with no session", tunnel("cmd-t2", "cmd-no-such-session")).await;
    assert!(banner_of(own.local_port).await.starts_with("SSH-2.0-"));
    assert!(sshd_sessions(TEST).len() > sessions0, "a tunnel with no session dials its own connection");
    crate::close_tunnel(st(), "cmd-t2".into()).unwrap();
    sessions_settle_at(TEST, sessions0, "the tunnel's own connection closes with it").await;
    crate::close_tunnel(st(), "cmd-t1".into()).unwrap();
    assert_eq!(err("close twice", async { crate::close_tunnel(st(), "cmd-t1".into()) }).await, "Tunnel not found");
    let port = reused.local_port;
    eventually("the closed tunnel's port is shut", 10, || std::net::TcpStream::connect(("127.0.0.1", port)).is_err()).await;
    println!("[cmd] tunnels: reuse the session connection; a session-less one dials and releases its own; close_tunnel is exact");

    // Log streams, with passwordless sudo so the elevated stream can read.
    // The rig's own `testuser ALL=(ALL) ALL` sits after the @includedir line in
    // /etc/sudoers, so a drop-in would lose; the last matching rule wins.
    sh(TEST, None, "printf 'testuser ALL=(ALL) NOPASSWD:ALL # servera-livetest\n' >> /etc/sudoers");
    assert!(sh_status(TEST, Some("testuser"), "sudo -n true").0, "passwordless sudo for the log test");
    let log = format!("{work}/cmd.log");
    ok("seed log", crate::sftp_write(st(), main.into(), log.clone(), b"seed\n".to_vec())).await;
    let tap = Tap::new(app, "log-stream:cmd-ls");
    ok(
        "start_log_stream",
        crate::start_log_stream(
            app.clone(), st(), main.into(), "cmd-ls".into(), log.clone(), String::new(), String::new(), 0, None, None, None, None,
        ),
    )
    .await;
    assert!(st().log_streams.lock().unwrap().contains_key("cmd-ls"));
    tap.until_text("seed").await;
    ok("append", crate::exec_ssh_command(st(), main.into(), format!("echo more >> {log}"), None)).await;
    tap.until_text("more").await;
    let tails = || sh(TEST, None, "ps -eo args | grep -c '[t]ail -f'").parse::<usize>().unwrap_or(0);
    assert!(tails() >= 1);
    crate::stop_log_stream(st(), "cmd-ls".into());
    assert!(!st().log_streams.lock().unwrap().contains_key("cmd-ls"));
    eventually("stopping the stream ends the remote tail", 10, || tails() == 0).await;

    // A stream that ends by itself must not leave its entry behind, however
    // quickly it ends.
    for round in 0..5 {
        let id = format!("cmd-ls-short-{round}");
        let tap = Tap::new(app, &format!("log-stream:{id}"));
        ok(
            "short log stream",
            crate::start_log_stream(
                app.clone(), st(), main.into(), id.clone(), "/nonexistent/servera.log".into(), String::new(), String::new(), 0, None, None, None, None,
            ),
        )
        .await;
        tap.until_text("__EOF__").await;
        eventually(&format!("registry entry of {id} removed"), 5, || !st().log_streams.lock().unwrap().contains_key(&id)).await;
    }
    println!("[cmd] log streams: elevated tail streams and stops (remote tail gone); five instantly-ending streams leave no registry entries");

    // A saved profile (key file, no password), the way the UI connects.
    let key = keygen(local, "id_profile", &["-t", "ed25519"], "");
    authorize(&key);
    let profile = Profile {
        id: format!("livetest-{}", std::process::id()),
        name: "live".into(),
        ip: ip(),
        user: "testuser".into(),
        port: TEST_PORT,
        private_key_path: Some(key.path.to_str().unwrap().into()),
        tags: vec![],
        color: None,
        last_connected: None,
        proxy_jump: None,
        remote_os: None,
        tunnels: None,
        wg_config: None,
        wg_mode: None,
        default_local_path: None,
        default_remote_path: None,
    };
    ProfileManager::new(app).save(vec![profile.clone()]).unwrap();
    let prof_fp = ok("connect_to_profile", crate::connect_to_profile(app.clone(), st(), profile.id.clone(), "cmd-prof".into(), None)).await;
    assert_eq!(prof_fp, fingerprint);
    assert_eq!(ok("exec on profile", crate::exec_ssh_command(st(), "cmd-prof".into(), "whoami".into(), None)).await.trim(), "testuser");
    let remembered = ProfileManager::new(app).load().unwrap().remove(0).remote_os;
    assert!(remembered.is_some(), "the detected OS is written back to the profile");
    assert!(!st().auto_trust_sessions.lock().unwrap().contains("cmd-prof"), "the auto-trust flag is cleared after the dial");
    assert_eq!(
        err("unknown profile", crate::connect_to_profile(app.clone(), st(), "no-such-profile".into(), "cmd-x".into(), None)).await,
        "Profile not found"
    );
    println!("[cmd] connect_to_profile with a key file: connects, remembers the OS ({remembered:?}), clears auto-trust; unknown profile refused");

    // Fleet: one command on one host over a connection dialed for it.
    let fleet = crate::fleet_run_one(app.clone(), profile.clone(), "echo fleet-ok; whoami".into()).await;
    assert!(fleet.success && fleet.output.contains("fleet-ok") && fleet.output.contains("testuser"), "{}", fleet.output);
    let failing = crate::fleet_run_one(app.clone(), profile.clone(), "exit 3".into()).await;
    assert!(!failing.success, "a command that fails shows as failed, not as success: {}", failing.output);
    let unreachable = crate::fleet_run_one(app.clone(), Profile { port: 1, ..profile.clone() }, "true".into()).await;
    assert!(!unreachable.success && unreachable.output.starts_with("Connection failed"), "{}", unreachable.output);
    println!("[cmd] fleet: success {:?}; `exit 3` -> {:?}; unreachable -> {:?}", fleet.output.trim(), failing.output, unreachable.output);

    // Teardown: closing a session closes its connection; disconnect_all clears every registry.
    crate::close_ssh_session(st(), "cmd-prof".into());
    assert!(st().get_conn("cmd-prof").is_none());
    let t = ok("tunnel before logout", tunnel("cmd-t3", main)).await;
    ok(
        "stream before logout",
        crate::start_log_stream(
            app.clone(), st(), main.into(), "cmd-ls-last".into(), log.clone(), String::new(), String::new(), 0, None, None, None, None,
        ),
    )
    .await;
    eventually("the last stream's tail is running", 10, || tails() >= 1).await;
    crate::disconnect_all(st());
    assert!(
        st().conns.lock().unwrap().is_empty()
            && st().log_streams.lock().unwrap().is_empty()
            && st().russh_tunnels.lock().unwrap().is_empty()
            && st().russh_ptys.lock().unwrap().is_empty()
    );
    assert_eq!(err("exec after logout", crate::exec_ssh_command(st(), main.into(), "id".into(), None)).await, "No exec session found");
    let port = t.local_port;
    eventually("the logout closed the tunnel", 10, || std::net::TcpStream::connect(("127.0.0.1", port)).is_err()).await;
    eventually("the logout ended the remote tail", 10, || tails() == 0).await;
    sessions_settle_at(TEST, idle, "disconnect_all leaves no connection behind").await;
    println!("[cmd] disconnect_all: sessions, streams, tunnels and ptys cleared; remote tail ended; no sshd session left");
    sh(TEST, None, "sed -i '/# servera-livetest/d' /etc/sudoers");
    deauthorize_all();
}

fn short_fp(fp: &str) -> String {
    format!("{}...", &fp[..fp.len().min(20)])
}

// ── Key-file authentication ───────────────────────────────────────────────────

async fn key_auth(app: &AppHandle, local: &Path) {
    let prompts = Tap::new(app, "mfa-requested");
    let connect_key = |key: &Key, password: Option<&'static str>, id: &'static str| {
        let path = key.path.to_str().unwrap().to_string();
        let app = app.clone();
        async move {
            RusshExecConn::connect("127.0.0.1", TEST_PORT, "testuser", password, Some(&path), &app, id, None).await
        }
    };

    let ed = keygen(local, "id_ed25519", &["-t", "ed25519"], "");
    let rsa = keygen(local, "id_rsa", &["-t", "rsa", "-b", "3072"], "");
    // PKCS#1 PEM, what cloud consoles hand out and what saved profiles point at.
    let pem = keygen(local, "id_rsa_pem", &["-t", "rsa", "-b", "3072", "-m", "PEM"], "");
    let stranger = keygen(local, "id_stranger", &["-t", "ed25519"], "");
    let locked = keygen(local, "id_locked", &["-t", "ed25519"], "a-passphrase");
    authorize(&ed);
    authorize(&rsa);
    authorize(&pem);
    authorize(&locked);

    let conn = ok("ed25519 key", connect_key(&ed, None, "live-key-ed")).await;
    assert_eq!(run(&conn, "whoami").await, "testuser");
    let conn = ok("rsa key", connect_key(&rsa, None, "live-key-rsa")).await;
    assert_eq!(run(&conn, "whoami").await, "testuser");
    let conn = ok("PEM rsa key", connect_key(&pem, None, "live-key-pem")).await;
    assert_eq!(run(&conn, "whoami").await, "testuser");
    println!("[key] ed25519, RSA-3072 and PKCS#1 PEM RSA key files authenticate with no password (RSA signs with rsa-sha2)");

    let e = err("unauthorised key", connect_key(&stranger, None, "live-key-no")).await;
    assert_eq!(e, AUTH_FAILED);
    let e = err("passphrase key", connect_key(&locked, None, "live-key-locked")).await;
    // An encrypted key cannot sign, as on ssh2, which never passed a passphrase;
    // the error says why the key was never offered.
    assert!(e.starts_with(AUTH_FAILED) && e.to_lowercase().contains("encrypted"), "{e}");
    // A key the server will not take must not stop the password from being tried.
    let conn = ok("bad key then password", connect_key(&stranger, Some("testpass"), "live-key-pw")).await;
    assert_eq!(run(&conn, "whoami").await, "testuser");
    assert!(prompts.json().is_empty(), "key failures must not raise an MFA prompt on a host that offers none");
    println!("[key] unauthorised key and passphrase-protected key fail cleanly; password still tried after a refused key");
    deauthorize_all();
}

// ── ssh-agent authentication ──────────────────────────────────────────────────

#[cfg(windows)]
async fn agent_auth(app: &AppHandle, local: &Path) {
    use russh::keys::agent::client::AgentClient;
    use tokio::net::windows::named_pipe::ServerOptions;

    let key = keygen(local, "id_agent", &["-t", "ed25519"], "");
    authorize(&key);

    // An ssh-agent of our own on a named pipe, which `SSH_AUTH_SOCK` points at,
    // exactly as Win32-OpenSSH's own tools are pointed at one.
    let pipe = format!(r"\\.\pipe\servera-livetest-agent-{}", std::process::id());
    let first = ServerOptions::new().first_pipe_instance(true).create(&pipe).expect("create the agent pipe");
    let connections = Box::pin(futures::stream::unfold((pipe.clone(), Some(first)), |(name, next)| async move {
        let server = next?;
        if let Err(e) = server.connect().await {
            return Some((Err(e), (name, None)));
        }
        let following = ServerOptions::new().create(&name).ok();
        Some((Ok(server), (name, following)))
    }));
    let agent = tokio::spawn(russh::keys::agent::server::serve(connections, ()));

    let private = russh::keys::PrivateKey::read_openssh_file(&key.path).unwrap();
    let mut client = ok("reach the test agent", AgentClient::connect_named_pipe(&pipe)).await;
    ok("load the key into the agent", client.add_identity(&private, &[])).await;
    assert_eq!(ok("list identities", client.request_identities()).await.len(), 1);
    drop(client);

    std::env::set_var("SSH_AUTH_SOCK", &pipe);
    let conn = ok(
        "connect through the agent",
        RusshExecConn::connect("127.0.0.1", TEST_PORT, "testuser", None, None, app, "live-agent", None),
    )
    .await;
    assert_eq!(run(&conn, "whoami").await, "testuser");
    println!("[agent] a key held only by an ssh-agent on {pipe} authenticated (no password, no key file)");

    // The server no longer knows the agent's key.
    deauthorize_all();
    let e = err(
        "agent key refused",
        RusshExecConn::connect("127.0.0.1", TEST_PORT, "testuser", None, None, app, "live-agent-refused", None),
    )
    .await;
    assert_eq!(e, AUTH_FAILED);

    // An agent that is not there is not an error in itself.
    std::env::set_var("SSH_AUTH_SOCK", r"\\.\pipe\servera-livetest-no-such-agent");
    let started = Instant::now();
    let conn = ok(
        "no agent, password",
        RusshExecConn::connect("127.0.0.1", TEST_PORT, "testuser", Some("testpass"), None, app, "live-agent-gone", None),
    )
    .await;
    assert_eq!(run(&conn, "whoami").await, "testuser");
    assert!(started.elapsed() < Duration::from_secs(10), "a missing agent must not stall the connect");
    std::env::remove_var("SSH_AUTH_SOCK");
    agent.abort();
    println!("[agent] refused agent key -> auth failure; missing agent -> falls through to the password in {:?}", started.elapsed());
}

#[cfg(not(windows))]
async fn agent_auth(_app: &AppHandle, _local: &Path) {
    println!("[agent] SKIPPED: the in-process agent test uses a Windows named pipe");
}

// ── Keyboard-interactive (MFA) ────────────────────────────────────────────────

struct Responder {
    app: AppHandle,
    id: tauri::EventId,
    seen: Arc<StdMutex<Vec<serde_json::Value>>>,
}

impl Drop for Responder {
    fn drop(&mut self) {
        self.app.unlisten(self.id);
    }
}

/// Answer `mfa-requested` prompts the way the UI would: each prompt round
/// takes the next list of answers.
fn answer_mfa(app: &AppHandle, rounds: &[&[&str]]) -> Responder {
    let queue: VecDeque<Vec<String>> =
        rounds.iter().map(|r| r.iter().map(|s| s.to_string()).collect()).collect();
    let queue = Arc::new(StdMutex::new(queue));
    let seen = Arc::new(StdMutex::new(Vec::new()));
    let (sink, handle) = (seen.clone(), app.clone());
    let id = app.listen_any("mfa-requested", move |e| {
        let prompt: serde_json::Value = serde_json::from_str(e.payload()).unwrap_or_default();
        let session = prompt["session_id"].as_str().unwrap_or_default().to_string();
        sink.lock().unwrap().push(prompt);
        let answers = queue.lock().unwrap().pop_front().unwrap_or_else(|| vec![String::new()]);
        handle.state::<crate::AppState>().resolve_mfa(&session, answers);
    });
    Responder { app: app.clone(), id, seen }
}

fn mfa_sshd(password_auth: bool, methods: &str) {
    let script = format!(
        "sed -i -e '/^AuthenticationMethods/d' -e 's/^PasswordAuthentication .*/PasswordAuthentication {}/' /config/sshd/sshd_config \
         && echo 'AuthenticationMethods {methods}' >> /config/sshd/sshd_config",
        if password_auth { "yes" } else { "no" }
    );
    let (done, out) = sh_status(MFA, None, &script);
    assert!(done, "rewrite sshd_config: {out}");
    // sshd runs as mfauser here, so only mfauser may signal it. HUP re-reads the config.
    let (done, out) = sh_status(
        MFA,
        Some("mfauser"),
        "kill -HUP $(ps -o pid,args | grep '[l]istener' | awk '{print $1}' | head -1)",
    );
    assert!(done, "signal sshd: {out}");
}

async fn mfa_sshd_ready() {
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if let Ok(Ok(mut s)) =
            tokio::time::timeout(Duration::from_secs(2), tokio::net::TcpStream::connect(("127.0.0.1", MFA_PORT))).await
        {
            let mut b = [0u8; 8];
            if matches!(tokio::time::timeout(Duration::from_secs(2), s.read(&mut b)).await, Ok(Ok(n)) if n > 0) {
                return;
            }
        }
    }
    panic!("{MFA}'s sshd did not come back after the config change");
}

async fn mfa_connect(app: &AppHandle, password: Option<&str>, session: &str) -> Result<RusshExecConn, String> {
    bounded(
        session,
        RusshExecConn::connect("127.0.0.1", MFA_PORT, "mfauser", password, None, app, session, None),
    )
    .await
}

async fn mfa(app: &AppHandle) {
    if !docker(&["inspect", "-f", "{{.State.Running}}", MFA]).1.contains("true") {
        println!("[mfa] SKIPPED: container {MFA} is not running (see this file's header)");
        return;
    }

    // Keyboard-interactive is the only way in: no password step, no key.
    mfa_sshd(false, "keyboard-interactive");
    mfa_sshd_ready().await;
    {
        let ui = answer_mfa(app, &[&["mfapass"]]);
        let conn = ok("mfa connect", mfa_connect(app, None, "live-mfa-a")).await;
        assert_eq!(run(&conn, "whoami").await, "mfauser");
        let seen = ui.seen.lock().unwrap().clone();
        println!("[mfa] kbd-int only: one prompt shown -> {}", seen[0]);
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0]["session_id"], "live-mfa-a");
        assert!(seen[0]["prompts"][0]["text"].as_str().unwrap().to_lowercase().contains("password"));
        assert_eq!(seen[0]["prompts"][0]["echo"], false, "a password prompt must not echo");
    }
    {
        let ui = answer_mfa(app, &[&["wrong-answer"]]);
        let e = err("mfa wrong answer", mfa_connect(app, None, "live-mfa-b")).await;
        assert_eq!(e, AUTH_FAILED);
        assert_eq!(ui.seen.lock().unwrap().len(), 1);
    }
    {
        // A saved password does not get in on a host that only does kbd-int,
        // and must not stop the prompt from being shown afterwards.
        let ui = answer_mfa(app, &[&["mfapass"]]);
        let conn = ok("mfa with saved password", mfa_connect(app, Some("mfapass"), "live-mfa-c")).await;
        assert_eq!(run(&conn, "whoami").await, "mfauser");
        assert_eq!(ui.seen.lock().unwrap().len(), 1);
    }
    println!("[mfa] right answer connects; wrong answer fails after exactly one prompt; saved password falls through to the prompt");

    // Password first, then the keyboard-interactive round: the common 2FA shape.
    mfa_sshd(true, "password,keyboard-interactive");
    mfa_sshd_ready().await;
    {
        let ui = answer_mfa(app, &[&["mfapass"]]);
        let conn = ok("password then kbd-int", mfa_connect(app, Some("mfapass"), "live-mfa-d")).await;
        assert_eq!(run(&conn, "whoami").await, "mfauser");
        assert_eq!(ui.seen.lock().unwrap().len(), 1, "the password step is not a prompt; the second factor is");
    }
    println!("[mfa] password followed by a keyboard-interactive second step: ok");
}

// ── A connection that dies ────────────────────────────────────────────────────

async fn connection_loss(app: &AppHandle) {
    let conn = login(app, "live-loss").await;
    let errors = Tap::new(app, "ssh-error:live-loss");
    let _pty = ok("pty", conn.open_pty(app.clone(), "live-loss".into())).await;
    assert_eq!(run(&conn, "echo up").await, "up");

    // Kill this connection's server-side sessions (not the listener).
    sh(TEST, None, "pkill -f '[s]shd.*testuser' || true");
    eventually("the UI is told the connection was lost", 30, || errors.text().contains("Connection lost")).await;
    println!("[loss] sshd session killed -> ssh-error:live-loss {:?}", errors.text());

    // Further use fails; it must not hang.
    let e = err("exec on a dead connection", conn.exec_command("echo still-here")).await;
    println!("[loss] exec on the dead connection -> {e:?}");
    let e = err("sftp on a dead connection", conn.sftp_list("/config")).await;
    println!("[loss] sftp on the dead connection -> {e:?}");
}
