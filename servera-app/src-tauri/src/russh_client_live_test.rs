//! Live, end-to-end checks against a disposable Docker SSH rig. This file is
//! the ProxyJump half (`RusshExecConn::connect` / `connect_via_jumps`); the
//! rest of the backend - SFTP, sudo, key/agent/MFA auth, panes, log streams,
//! tunnels, the Tauri commands - is `russh_client_features_live_test.rs`, which
//! the single `live_rig` test below runs afterwards (a process can host only
//! one Tauri app). `#[ignore]`d, so a plain `cargo test` never needs the rig.
//! Run with:
//!
//!   cargo test live_rig -- --ignored --nocapture --test-threads=1
//!
//! `LIVE_ONLY=sftp,sudo,saves,stall,log,panes,tunnels,commands,key,agent,mfa,loss,wg` limits
//! the second half to those sections (this half always runs). The feature
//! half also needs `servera-russh-mfa` on 12224 (see its header).
//!
//! The rig is local throwaway containers only — never a real host or a real
//! credential:
//!
//!   docker network create servera-test-net
//!   docker network connect servera-test-net servera-russh-test
//!   docker run -d --name servera-russh-bastion --network servera-test-net \
//!     -e PUID=1000 -e PGID=1000 -e TZ=Etc/UTC -e PASSWORD_ACCESS=true \
//!     -e USER_NAME=bastion -e USER_PASSWORD=bastionpass -e SUDO_ACCESS=true \
//!     -p 12223:2222 linuxserver/openssh-server:latest
//!   # linuxserver/openssh-server ships `AllowTcpForwarding no`, which refuses
//!   # every direct-tcpip request, so the bastion needs it switched on:
//!   docker exec servera-russh-bastion sh -c \
//!     'sed -i "s/^AllowTcpForwarding no/AllowTcpForwarding yes/" /config/sshd/sshd_config'
//!   docker restart servera-russh-bastion
//!
//! `servera-russh-test` (testuser/testpass) is published on 127.0.0.1:12222
//! and is `servera-russh-test:2222` from inside the network; the bastion
//! (bastion/bastionpass) is published on 127.0.0.1:12223.
//!
//! This drives the real connect path — `ClientHandler` and
//! `known_hosts::verify_async` included — inside a window-less Tauri app whose
//! identifier is swapped, so the known_hosts.json it reads and writes lives in
//! a throwaway app-data directory (deleted afterwards), never the real app's.

use super::*;
use crate::known_hosts::{self, KnownHost};
use std::collections::HashMap;
use std::future::Future;
use tauri::{Listener, Manager};

const TEST_IDENTIFIER: &str = "com.servera.smartdesk.russh-livetest";
const TARGET: &str = "servera-russh-test"; // as the bastion's network names it
const BASTION_BY_NAME: &str = "servera-russh-bastion";

fn bastion(host: &str, port: u16) -> JumpHop {
    JumpHop {
        host: host.to_string(),
        port,
        user: "bastion".into(),
        password: Some("bastionpass".into()),
        private_key: None,
    }
}

/// An async SSH bug tends to hang silently instead of failing, so every await
/// in here carries its own bound.
pub(super) async fn bounded<T>(what: &str, fut: impl Future<Output = T>) -> T {
    match tokio::time::timeout(Duration::from_secs(60), fut).await {
        Ok(v) => v,
        Err(_) => panic!("{what}: still pending after 60s"),
    }
}

pub(super) async fn run(conn: &RusshExecConn, cmd: &str) -> String {
    bounded(cmd, conn.exec_command(cmd))
        .await
        .unwrap_or_else(|e| panic!("`{cmd}` failed: {e}"))
        .trim()
        .to_string()
}

/// `connect_via_jumps` to the target as testuser, through `jumps`.
async fn via(
    app: &AppHandle,
    jumps: &[JumpHop],
    port: u16,
    password: &str,
    session_id: &str,
) -> Result<RusshExecConn, String> {
    bounded(
        session_id,
        RusshExecConn::connect_via_jumps(
            jumps, TARGET, port, "testuser", Some(password), None, app, session_id, None,
        ),
    )
    .await
}

fn known_hosts(store: &std::path::Path) -> HashMap<String, KnownHost> {
    std::fs::read_to_string(store)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn short(fp: &str) -> String {
    format!("{}…", &fp[..fp.len().min(23)])
}

/// sshd processes on the bastion other than its listener — the per-connection
/// ones. The bastion container is this test's alone, so any left after
/// everything is dropped would be a jump session leaked by a chain.
pub(super) fn bastion_sshd_sessions() -> Vec<String> {
    let out = std::process::Command::new("docker")
        // `-e`: without a selector ps lists only the invoking user's processes on
        // its own tty, which never includes sshd's per-connection ones.
        .args(["exec", "servera-russh-bastion", "ps", "-eo", "args"])
        .output()
        .expect("run `docker exec` against the bastion");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.contains("sshd") && !l.contains("[listener]"))
        .map(str::to_string)
        .collect()
}

/// A non-loopback address of this machine that reaches the bastion's
/// published port, if there is one — to show a first hop that is NOT exempt
/// from the host-key check gets one.
fn lan_address_reaching(port: u16) -> Option<String> {
    let probe = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    probe.connect("192.0.2.1:9").ok()?; // route lookup only; UDP connect sends nothing
    let ip = probe.local_addr().ok()?.ip();
    if ip.is_loopback() || ip.is_unspecified() {
        return None;
    }
    std::net::TcpStream::connect_timeout(&std::net::SocketAddr::new(ip, port), Duration::from_secs(2)).ok()?;
    Some(ip.to_string())
}

#[test]
#[ignore = "needs the disposable Docker SSH rig described in this file's docs"]
fn live_rig() {
    let mut ctx = tauri::generate_context!();
    ctx.config_mut().identifier = TEST_IDENTIFIER.into();
    ctx.config_mut().app.windows.clear();
    let app = tauri::Builder::default()
        .any_thread()
        .build(ctx)
        .expect("build the window-less test app");
    app.manage(crate::AppState::new());
    let handle = app.handle().clone();

    let data_dir = handle.path().app_data_dir().expect("app data dir");
    assert!(
        data_dir.ends_with(TEST_IDENTIFIER),
        "refusing to touch a store outside the throwaway dir: {data_dir:?}"
    );
    let _ = std::fs::remove_dir_all(&data_dir);
    struct RemoveOnDrop(std::path::PathBuf);
    impl Drop for RemoveOnDrop {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = RemoveOnDrop(data_dir.clone());

    // A debug build's async poll frames are large (every temporary of an async
    // fn body gets its own slot), and libtest's 2 MiB thread stack is not
    // enough for the longer scenarios. The code under test is not what needs it.
    let run = std::thread::Builder::new()
        .name("live-rig".into())
        .stack_size(64 * 1024 * 1024)
        .spawn(move || {
            tauri::async_runtime::block_on(async move {
                let store = data_dir.join("known_hosts.json");
                tokio::time::timeout(Duration::from_secs(600), scenarios(handle.clone(), store))
                    .await
                    .expect("the ProxyJump scenarios must finish within 10 minutes");
                tokio::time::timeout(Duration::from_secs(900), Box::pin(super::features_live_test::scenarios(handle)))
                    .await
                    .expect("the feature scenarios must finish within 15 minutes");
            })
        })
        .expect("spawn the live-rig thread");
    if let Err(panic) = run.join() {
        std::panic::resume_unwind(panic);
    }
}

async fn scenarios(app: AppHandle, store: std::path::PathBuf) {
    let state = app.state::<crate::AppState>();
    let bastion_baseline = bastion_sshd_sessions().len();

    // ── 1. Direct connections: the path try_russh_primary_session uses today,
    // now running through dial_chain with a single hop.
    let target_direct = bounded(
        "direct connect to the target",
        RusshExecConn::connect("127.0.0.1", 12222, "testuser", Some("testpass"), None, &app, "live-direct-target", None),
    )
    .await
    .expect("direct connect to the target");
    let bastion_direct = bounded(
        "direct connect to the bastion",
        RusshExecConn::connect("127.0.0.1", 12223, "bastion", Some("bastionpass"), None, &app, "live-direct-bastion", None),
    )
    .await
    .expect("direct connect to the bastion");
    let target_host = run(&target_direct, "hostname").await;
    let bastion_host = run(&bastion_direct, "hostname").await;
    let bastion_ips = run(&bastion_direct, "hostname -i").await;
    let target_fp = target_direct.host_key_fingerprint.clone().expect("target fingerprint");
    let bastion_fp = bastion_direct.host_key_fingerprint.clone().expect("bastion fingerprint");
    let direct_peer = run(&target_direct, "echo $SSH_CONNECTION").await;
    println!("[direct] target:  hostname={target_host}  host key {}  SSH_CONNECTION={direct_peer:?}", short(&target_fp));
    println!("[direct] bastion: hostname={bastion_host}  host key {}  ip(s)={bastion_ips}", short(&bastion_fp));
    assert_ne!(target_host, bastion_host);
    assert_ne!(target_fp, bastion_fp);
    assert!(
        known_hosts(&store).is_empty(),
        "direct loopback dials are exempt from TOFU and must not write the store"
    );
    let err = bounded(
        "direct connect, wrong password",
        RusshExecConn::connect("127.0.0.1", 12222, "testuser", Some("wrong"), None, &app, "live-direct-bad", None),
    )
    .await
    .err()
    .expect("a wrong password must fail");
    assert_eq!(err, "Authentication failed: No valid method succeeded.");
    println!("[direct] wrong password -> {err:?} (unchanged, no hop prefix)");
    drop(target_direct);

    // ── 2. Two hops, saved-profile semantics (auto-trust): bastion -> target.
    state.set_auto_trust("live-chain", true);
    let mut chain = via(&app, &[bastion("127.0.0.1", 12223)], 2222, "testpass", "live-chain")
        .await
        .expect("2-hop chain");
    let out = run(&chain, "hostname; whoami").await;
    println!("[2-hop] `hostname; whoami` through bastion@127.0.0.1:12223 -> {out:?}");
    assert_eq!(out, format!("{target_host}\ntestuser"), "the command must run on the target, not the bastion");
    assert_eq!(
        chain.host_key_fingerprint.as_deref(),
        Some(target_fp.as_str()),
        "the chain must end at the target's sshd"
    );
    let peer = run(&chain, "echo $SSH_CONNECTION").await;
    let peer_ip = peer.split_whitespace().next().unwrap_or_default().to_string();
    println!("[2-hop] target sees SSH_CONNECTION={peer:?} (bastion ip(s): {bastion_ips})");
    assert!(
        bastion_ips.split_whitespace().any(|ip| ip == peer_ip),
        "the target's TCP peer must be the bastion"
    );
    assert_eq!(chain.remote_os, RemoteOs::Linux);
    assert!(!chain.is_root);

    let ms = bounded("latency", chain.latency())
        .await
        .expect("latency probe")
        .expect("probe channel not busy");
    println!("[2-hop] latency probe round trip over the nested session: {ms} ms");

    chain.set_sudo_password(Some("testpass".into()));
    let sudo = bounded("sudo", chain.exec_command_sudo("whoami")).await.expect("sudo through the chain");
    assert_eq!(sudo.trim(), "root");
    println!("[2-hop] exec_command_sudo(\"whoami\") (password written + EOF through both layers) -> {:?}", sudo.trim());

    // Bulk data both ways, well past one 2 MiB channel window on each layer.
    let down = run(&chain, "head -c 4000000 /dev/zero | tr '\\0' x").await;
    assert_eq!(down.len(), 4_000_000);
    let mut up = bounded("open upload channel", chain.handle.channel_open_session()).await.expect("open channel");
    bounded("exec wc", up.exec(true, &b"wc -c"[..])).await.expect("exec wc");
    bounded("upload", up.data_bytes(vec![b'y'; 4_000_000])).await.expect("upload");
    bounded("eof", up.eof()).await.expect("eof");
    let counted = bounded("wc result", read_command_channel(&mut up)).await;
    assert_eq!(counted.stdout.trim(), "4000000");
    // A live channel pins its session (and so the jump session under it); this one
    // is no longer needed, and holding it to the end of the run would look like a leak.
    drop(up);
    println!("[2-hop] 4,000,000 bytes down and 4,000,000 bytes up through the chain: ok");

    // Concurrent both-ways transfer on two channels at once.
    let t = Instant::now();
    let (down2, up2) = bounded("concurrent transfer", async {
        tokio::join!(run(&chain, "head -c 8000000 /dev/zero | wc -c"), async {
            let mut ch = chain.handle.channel_open_session().await.expect("channel");
            ch.exec(true, &b"wc -c"[..]).await.expect("exec");
            ch.data_bytes(vec![b'z'; 8_000_000]).await.expect("upload");
            ch.eof().await.expect("eof");
            read_command_channel(&mut ch).await.stdout.trim().to_string()
        })
    })
    .await;
    assert_eq!((down2.as_str(), up2.as_str()), ("8000000", "8000000"));
    println!("[2-hop] concurrent 8 MB down (counted remotely) + 8 MB up on two channels: ok in {:?}", t.elapsed());

    let known = known_hosts(&store);
    let mut keys: Vec<_> = known.keys().cloned().collect();
    keys.sort();
    println!("[2-hop] known_hosts after the chain: {keys:?}");
    assert_eq!(
        known.get("servera-russh-test:2222#ssh-ed25519").map(|k| k.fingerprint.as_str()),
        Some(target_fp.as_str()),
        "the nested hop is checked and stored under its own chain name"
    );
    assert!(
        !known.contains_key("127.0.0.1:12223#ssh-ed25519"),
        "a first hop dialed at loopback keeps the existing WireGuard/localhost exemption"
    );

    // ── 3. The PTY, over the same chain.
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let listener = app.listen_any("ssh-output:live-chain", move |e| {
        let _ = tx.send(serde_json::from_str::<String>(e.payload()).unwrap_or_default());
    });
    let pty = bounded("open_pty", chain.open_pty(app.clone(), "live-chain".into()))
        .await
        .expect("open_pty through the chain");
    pty.send_input("echo PTY_$((6*7)) $(hostname)\n").expect("send_input");
    let marker = format!("PTY_42 {target_host}");
    let mut seen = String::new();
    bounded("PTY marker", async {
        while let Some(chunk) = rx.recv().await {
            seen.push_str(&chunk);
            if seen.contains(&marker) {
                break;
            }
        }
    })
    .await;
    println!("[2-hop] PTY through the chain printed {marker:?}");
    pty.resize(120, 40).expect("resize");
    app.unlisten(listener);
    drop(pty);
    drop(chain);

    // ── 4. A changed key on the nested hop is refused, not skipped.
    known_hosts::store(&app, TARGET, 2222, "de:ad:be:ef", "ssh-ed25519").unwrap();
    let err = via(&app, &[bastion("127.0.0.1", 12223)], 2222, "testpass", "live-changed")
        .await
        .err()
        .expect("a changed target key must be refused");
    println!("[tofu] changed target key -> {:?}", err.lines().next().unwrap_or_default());
    assert!(err.starts_with("testuser@servera-russh-test:2222 (hop 2 of 2): HOST KEY VERIFICATION FAILED for servera-russh-test:2222."));
    known_hosts::forget(&app, TARGET, 2222).unwrap();

    // ── 5. Unknown key, ad-hoc session (no auto-trust): the prompt names the
    // nested hop; rejecting cancels the chain, accepting stores the key.
    let (ptx, mut prx) = tokio::sync::mpsc::unbounded_channel::<serde_json::Value>();
    let prompts = app.listen_any("host-key-verify", move |e| {
        let _ = ptx.send(serde_json::from_str(e.payload()).unwrap_or_default());
    });
    let jumps = [bastion("127.0.0.1", 12223)];
    for accept in [false, true] {
        let session = if accept { "live-prompt-accept" } else { "live-prompt-reject" };
        let answer = async {
            let prompt = prx.recv().await.expect("a host-key prompt");
            assert!(state.resolve_host_key(session, accept), "a prompt must be pending for {session}");
            prompt
        };
        let (result, prompt) = bounded("prompted chain", async {
            tokio::join!(via(&app, &jumps, 2222, "testpass", session), answer)
        })
        .await;
        println!(
            "[tofu] prompt for session {} -> host={} port={}; answered accept={accept}",
            prompt["session_id"], prompt["host"], prompt["port"]
        );
        assert_eq!(prompt["session_id"], session);
        assert_eq!(prompt["host"], TARGET);
        assert_eq!(prompt["port"], 2222);
        assert_eq!(prompt["fingerprint"], target_fp.as_str());
        match (accept, result) {
            (false, Err(e)) => {
                println!("[tofu] rejected -> {e:?}");
                assert!(e.contains("was not accepted"));
                assert!(!known_hosts(&store).contains_key("servera-russh-test:2222#ssh-ed25519"));
            }
            (true, Ok(conn)) => {
                let out = run(&conn, "hostname").await;
                println!("[tofu] accepted -> connected, hostname={out}");
                assert_eq!(out, target_host);
                assert!(known_hosts(&store).contains_key("servera-russh-test:2222#ssh-ed25519"));
            }
            (accept, other) => panic!("accept={accept} gave {:?}", other.map(|_| "a connection")),
        }
    }
    assert!(prx.try_recv().is_err(), "exactly one prompt per attempt (the loopback first hop is exempt)");

    // ── 5b. A host pinned under another key type: the server presents ed25519,
    // an RSA key is what is on file. That is neither a refusal (the types
    // differ) nor something a saved profile may trust silently: it prompts,
    // naming the pinned type, and accepting adds the key without dropping the old one.
    known_hosts::forget(&app, TARGET, 2222).unwrap();
    known_hosts::store(&app, TARGET, 2222, "de:ad:be:ef", "ssh-dss").unwrap();
    for accept in [false, true] {
        let session = if accept { "live-newtype-accept" } else { "live-newtype-reject" };
        state.set_auto_trust(session, true);
        let answer = async {
            let prompt = prx.recv().await.expect("a new key type must prompt even with auto-trust");
            assert!(state.resolve_host_key(session, accept), "a prompt must be pending for {session}");
            prompt
        };
        let (result, prompt) = bounded("new key type chain", async {
            tokio::join!(via(&app, &jumps, 2222, "testpass", session), answer)
        })
        .await;
        println!("[tofu] new key type for {} -> key_type={} known_types={}; answered accept={accept}", prompt["host"], prompt["key_type"], prompt["known_types"]);
        assert_eq!(prompt["key_type"], "ssh-ed25519");
        assert_eq!(prompt["known_types"], serde_json::json!(["ssh-dss"]));
        assert_eq!(prompt["fingerprint"], target_fp.as_str());
        match (accept, result) {
            (false, Err(e)) => {
                assert!(e.contains("was not accepted"), "{e}");
                assert!(!known_hosts(&store).contains_key("servera-russh-test:2222#ssh-ed25519"));
            }
            (true, Ok(conn)) => {
                assert_eq!(run(&conn, "hostname").await, target_host);
                let kept = known_hosts(&store);
                assert!(kept.contains_key("servera-russh-test:2222#ssh-ed25519"));
                assert_eq!(
                    kept.get("servera-russh-test:2222#ssh-dss").map(|k| k.fingerprint.as_str()),
                    Some("de:ad:be:ef"),
                    "adding a key type must not disturb the one already pinned"
                );
            }
            (accept, other) => panic!("accept={accept} gave {:?}", other.map(|_| "a connection")),
        }
    }
    assert!(prx.try_recv().is_err(), "exactly one prompt per attempt");

    // ── 5c. A host pinned under RSA, which the server also has: the dial asks
    // for the pinned type first, so the server presents its RSA key instead of
    // the ed25519 one it would otherwise lead with. A wrong key on file is then
    // refused (not prompted for as a new type), and the right one connects with
    // no prompt at all, saved profile or not.
    known_hosts::forget(&app, TARGET, 2222).unwrap();
    known_hosts::store(&app, TARGET, 2222, "de:ad:be:ef", "ssh-rsa").unwrap();
    let err = via(&app, &jumps, 2222, "testpass", "live-rsa-wrong")
        .await
        .err()
        .expect("a different RSA key under a pinned ssh-rsa must be refused");
    println!("[tofu] pinned ssh-rsa, server asked for RSA -> {:?}", err.lines().find(|l| l.contains("Expected")).unwrap_or_default());
    assert!(err.contains("HOST KEY VERIFICATION FAILED"), "{err}");
    assert!(err.contains("Expected ssh-rsa fingerprint"), "the server must have presented an RSA key: {err}");
    // What it presented is the server's real RSA key; trust it the way the user would.
    let rsa_fp = err
        .split("Server presented:\n")
        .nth(1)
        .and_then(|rest| rest.lines().next())
        .map(|l| l.trim().to_string())
        .expect("the refusal names the presented fingerprint");
    assert_ne!(rsa_fp, target_fp, "an RSA key is not the ed25519 key");
    assert!(rsa_fp.starts_with("00:00:00:07:73:73:68:2d:72:73:61"), "that is an ssh-rsa blob: {rsa_fp}");
    known_hosts::store(&app, TARGET, 2222, &rsa_fp, "ssh-rsa").unwrap();
    for session in ["live-rsa-known", "live-rsa-known-trusting"] {
        state.set_auto_trust(session, session.ends_with("trusting"));
        let conn = via(&app, &jumps, 2222, "testpass", session).await.expect("a pinned RSA key must connect");
        assert_eq!(run(&conn, "hostname").await, target_host);
    }
    assert!(prx.try_recv().is_err(), "a key already on file never prompts");
    let kept = known_hosts(&store);
    assert!(!kept.contains_key("servera-russh-test:2222#ssh-ed25519"), "no ed25519 key was taken on");
    println!("[tofu] pinned ssh-rsa -> connected twice with no prompt, store holds only {:?}", kept.keys().filter(|k| k.starts_with("servera-russh-test:2222#")).collect::<Vec<_>>());
    known_hosts::forget(&app, TARGET, 2222).unwrap();
    app.unlisten(prompts);

    // ── 6. Three hops: bastion -> the bastion again, by container name and
    // dialed through itself -> target. The loop is the same one as above.
    state.set_auto_trust("live-3hop", true);
    let three = via(
        &app,
        &[bastion("127.0.0.1", 12223), bastion(BASTION_BY_NAME, 2222)],
        2222,
        "testpass",
        "live-3hop",
    )
    .await
    .expect("3-hop chain");
    let out = run(&three, "hostname; whoami").await;
    println!("[3-hop] `hostname; whoami` through bastion -> {BASTION_BY_NAME}:2222 -> target -> {out:?}");
    assert_eq!(out, format!("{target_host}\ntestuser"));
    assert_eq!(
        known_hosts(&store).get("servera-russh-bastion:2222#ssh-ed25519").map(|k| k.fingerprint.clone()),
        Some(bastion_fp.clone()),
        "the middle hop handshook with the bastion's own sshd and was checked under its chain name"
    );
    println!("[3-hop] middle hop stored as servera-russh-bastion:2222 with the bastion's key {}", short(&bastion_fp));
    drop(three);

    // ── 7. Failures name their hop, and leave nothing behind (checked at the end).
    let bad_jump = JumpHop { password: Some("wrong".into()), ..bastion("127.0.0.1", 12223) };
    let err = via(&app, &[bad_jump], 2222, "testpass", "live-bad-jump").await.err().expect("bad jump password");
    println!("[errors] wrong bastion password -> {err:?}");
    assert_eq!(err, "bastion@127.0.0.1:12223 (hop 1 of 2): Authentication failed: No valid method succeeded.");
    let err = via(&app, &[bastion("127.0.0.1", 12223)], 2222, "wrong", "live-bad-target").await.err().expect("bad target password");
    println!("[errors] wrong target password -> {err:?}");
    assert_eq!(err, "testuser@servera-russh-test:2222 (hop 2 of 2): Authentication failed: No valid method succeeded.");
    let err = via(&app, &[bastion("127.0.0.1", 12223)], 2299, "testpass", "live-closed-port").await.err().expect("closed port");
    println!("[errors] closed port behind the bastion -> {err:?}");
    assert!(err.starts_with("testuser@servera-russh-test:2299 (hop 2 of 2): the previous hop could not open a channel to it"));

    // ── 8. A first hop that is NOT loopback gets a real host-key check.
    match lan_address_reaching(12223) {
        None => println!("[tofu] non-loopback first hop: SKIPPED (no LAN address of this machine reaches the published port)"),
        Some(lan) => {
            state.set_auto_trust("live-lan", true);
            let conn = via(&app, &[bastion(&lan, 12223)], 2222, "testpass", "live-lan").await.expect("chain via LAN address");
            assert_eq!(run(&conn, "hostname").await, target_host);
            let stored = known_hosts(&store).get(&format!("{lan}:12223#ssh-ed25519")).map(|k| k.fingerprint.clone());
            assert_eq!(stored.as_deref(), Some(bastion_fp.as_str()), "the bastion hop must be checked and stored");
            drop(conn);
            known_hosts::store(&app, &lan, 12223, "de:ad:be:ef", "ssh-ed25519").unwrap();
            let err = via(&app, &[bastion(&lan, 12223)], 2222, "testpass", "live-lan").await.err().expect("changed bastion key");
            println!("[tofu] first hop at {lan}:12223 stored with the bastion's key; after tampering -> {:?}", err.lines().next().unwrap_or_default());
            assert!(err.starts_with(&format!("bastion@{lan}:12223 (hop 1 of 2): HOST KEY VERIFICATION FAILED for {lan}:12223.")));
        }
    }

    // ── 9. Teardown: every jump session is gone once its connections are.
    drop(bastion_direct);
    let mut left = bastion_sshd_sessions();
    for _ in 0..50 {
        if left.len() <= bastion_baseline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        left = bastion_sshd_sessions();
    }
    println!("[teardown] bastion sshd session processes: {} before, {} after: {left:?}", bastion_baseline, left.len());
    assert!(left.len() <= bastion_baseline, "leaked jump sessions on the bastion: {left:?}");
    println!("ALL LIVE CHECKS PASSED");
}
