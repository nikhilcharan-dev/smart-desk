//! Throwaway proof-of-concept, not part of the app. Validates the russh 0.63
//! client API against the disposable `servera-russh-test` container (see
//! docs/superpowers/plans/2026-09-26-russh-migration.md) before committing to
//! it in the real migration. Run with:
//!   cargo run --example russh_poc
//!
//! Host-key checking here accepts anything — fine for a throwaway test
//! target, never acceptable in the real client (that must reuse
//! known_hosts.rs's TOFU flow via `check_server_key`).

use russh::client::{self, Handle};
use russh::keys::PublicKeyOrCertificate;
use russh::ChannelMsg;
use std::sync::Arc;
use std::time::{Duration, Instant};

struct InsecureHandler;

impl client::Handler for InsecureHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        _server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        Ok(true) // POC ONLY. Real code must call known_hosts::verify here.
    }
}

async fn read_all(channel: &mut russh::Channel<client::Msg>) -> (Vec<u8>, Option<u32>) {
    let mut out = Vec::new();
    let mut code = None;
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Data { data }) => out.extend_from_slice(&data),
            Some(ChannelMsg::ExtendedData { data, .. }) => out.extend_from_slice(&data),
            Some(ChannelMsg::ExitStatus { exit_status }) => code = Some(exit_status),
            Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) => break,
            Some(_) => {}
            None => break,
        }
    }
    (out, code)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // A first run of this PoC hung for 43 minutes at ~0% CPU on a bug in this
    // file's own ping loop (see the fix below) — the process gave zero signal
    // that it was stuck rather than slow. Never trust an async SSH await to
    // fail loudly on its own; wrap the whole run so a real hang says so.
    match tokio::time::timeout(Duration::from_secs(30), run()).await {
        Ok(result) => result,
        Err(_) => {
            eprintln!("POC TIMED OUT after 30s — see which println was last printed above");
            std::process::exit(1);
        }
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let config = Arc::new(client::Config {
        ..Default::default()
    });

    let t0 = Instant::now();
    let mut handle: Handle<InsecureHandler> =
        client::connect(config, ("127.0.0.1", 12222), InsecureHandler).await?;
    println!("handshake: {:?}", t0.elapsed());

    let authed = handle
        .authenticate_password("testuser", "testpass")
        .await?;
    println!("authenticated: {:?}", authed);

    // ── 1. exec, matching SshExecConn::exec_command ────────────────────────
    let mut ch = handle.channel_open_session().await?;
    ch.exec(true, &b"echo hello && whoami"[..]).await?;
    let (out, code) = read_all(&mut ch).await;
    println!(
        "exec output: {:?} exit_code: {:?}",
        String::from_utf8_lossy(&out),
        code
    );

    // ── 2. concurrent exec on the SAME connection, no mutex queueing ───────
    let h2 = handle.channel_open_session().await?;
    let h3 = handle.channel_open_session().await?;
    let t_par = Instant::now();
    let (r2, r3) = tokio::join!(
        async move {
            let mut c = h2;
            c.exec(true, &b"sleep 1 && echo one"[..]).await.unwrap();
            read_all(&mut c).await
        },
        async move {
            let mut c = h3;
            c.exec(true, &b"sleep 1 && echo two"[..]).await.unwrap();
            read_all(&mut c).await
        }
    );
    println!(
        "two 1s execs ran in parallel: {:?} (should be ~1s, not ~2s) -> {:?} / {:?}",
        t_par.elapsed(),
        String::from_utf8_lossy(&r2.0).trim(),
        String::from_utf8_lossy(&r3.0).trim()
    );

    // ── 3. latency probe: persistent `cat` channel, one round-trip per ping ─
    // Non-Data messages (e.g. WindowAdjusted) can arrive interleaved with the
    // echo, and the echo itself can coalesce with a stale byte from a prior
    // ping if sent back-to-back — so accumulate and wait for byte *count*,
    // never assume one Data message == one ping.
    let mut ping = handle.channel_open_session().await?;
    ping.exec(false, &b"cat"[..]).await?;
    let mut echoed = 0usize;
    for i in 0..3 {
        let t = Instant::now();
        ping.data(&b"x"[..][..]).await?;
        let target = echoed + 1;
        loop {
            match tokio::time::timeout(Duration::from_secs(5), ping.wait()).await {
                Ok(Some(ChannelMsg::Data { data })) => {
                    echoed += data.len();
                    if echoed >= target {
                        break;
                    }
                }
                Ok(Some(_)) => continue,
                Ok(None) => {
                    println!("ping {i}: channel closed early");
                    break;
                }
                Err(_) => {
                    println!("ping {i}: TIMED OUT waiting for echo");
                    break;
                }
            }
        }
        println!("cat-channel round trip: {:?}", t.elapsed());
    }
    ping.close().await?;

    // ── 4. sudo write-then-EOF pattern, matching russh_client.rs's
    // exec_sudo_with_password: exec with a PTY-less channel, write the
    // password + newline, send EOF, then read to completion. This is the one
    // protocol pattern in that file the earlier exec/concurrency/ping checks
    // above don't cover — never exercised as running code until this run.
    {
        let wrapped = "sudo -S -p '' -- sh -c 'whoami && echo SUDO_OK'";
        let mut ch = handle.channel_open_session().await?;
        ch.exec(true, wrapped.as_bytes()).await?;
        ch.data_bytes(b"testpass\n".to_vec()).await?;
        ch.eof().await?;
        let (out, code) = read_all(&mut ch).await;
        let out = String::from_utf8_lossy(&out);
        println!("sudo exec output: {:?} exit_code: {:?}", out, code);
        if !out.contains("SUDO_OK") || !out.contains("root") {
            return Err(format!("sudo exec did not produce the expected output: {out:?}").into());
        }
    }

    // ── 5. same pattern with a WRONG password, matching the stderr sniffing
    // exec_sudo_with_password does for SUDO_PASSWORD_INCORRECT.
    {
        let wrapped = "sudo -S -p '' -- sh -c 'echo should-not-print'";
        let mut ch = handle.channel_open_session().await?;
        ch.exec(true, wrapped.as_bytes()).await?;
        ch.data_bytes(b"definitely-wrong\n".to_vec()).await?;
        ch.eof().await?;
        let (out, code) = read_all(&mut ch).await;
        let out = String::from_utf8_lossy(&out);
        println!("wrong-password exec output: {:?} exit_code: {:?}", out, code);
        let low = out.to_lowercase();
        let recognized = low.contains("try again") || low.contains("incorrect password") || low.contains("sorry");
        if !recognized {
            return Err(format!(
                "wrong-password output didn't match any of the sentinel strings exec_sudo_with_password checks for: {out:?}"
            )
            .into());
        }
    }

    // ── 6. PTY + shell, matching open_pty's request_pty/request_shell/select!
    // pattern — genuinely different from an exec channel: it echoes input
    // back (the pty layer, not the app), runs an interactive shell rather
    // than one command, and doesn't send ExitStatus until the shell exits.
    // Nothing above this point in the file exercises a PTY at all.
    {
        let mut pty = handle.channel_open_session().await?;
        pty.request_pty(false, "xterm-256color", 80, 24, 0, 0, &[]).await?;
        pty.request_shell(false).await?;

        // Give the shell a moment to print its prompt, then send a command
        // the same way RusshPtySession::send_input does: data_bytes, no PTY
        // signaling beyond the bytes themselves.
        let mut collected = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            match tokio::time::timeout_at(deadline, pty.wait()).await {
                Ok(Some(ChannelMsg::Data { data })) => collected.extend_from_slice(&data),
                Ok(Some(_)) => {}
                _ => break,
            }
        }
        println!("pty prompt so far: {:?}", String::from_utf8_lossy(&collected));

        pty.data_bytes(b"echo PTY_MARKER_$((21+21))\n".to_vec()).await?;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            match tokio::time::timeout_at(deadline, pty.wait()).await {
                Ok(Some(ChannelMsg::Data { data })) => collected.extend_from_slice(&data),
                Ok(Some(_)) => {}
                _ => break,
            }
        }
        let out = String::from_utf8_lossy(&collected);
        println!("pty output after command: {:?}", out);
        if !out.contains("PTY_MARKER_42") {
            return Err(format!("PTY channel did not echo the expected marker: {out:?}").into());
        }

        // Resize, matching RusshPtySession::resize.
        pty.window_change(120, 40, 0, 0).await?;
        pty.data_bytes(b"exit\n".to_vec()).await?;
        let mut saw_eof_or_close = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            match tokio::time::timeout_at(deadline, pty.wait()).await {
                Ok(Some(ChannelMsg::Eof)) | Ok(Some(ChannelMsg::Close)) => {
                    saw_eof_or_close = true;
                    break;
                }
                Ok(Some(_)) => {}
                _ => break,
            }
        }
        println!("pty closed cleanly after exit: {saw_eof_or_close}");
        if !saw_eof_or_close {
            return Err("PTY channel never sent Eof/Close after `exit`".into());
        }
    }

    handle
        .disconnect(russh::Disconnect::ByApplication, "", "")
        .await?;
    println!("ALL CHECKS PASSED");
    Ok(())
}

#[allow(dead_code)]
fn _unused(_: Duration) {}
