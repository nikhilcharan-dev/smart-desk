//! Throwaway e2e verification for russh_tunnel.rs, not part of the app.
//! Pulls in that exact source file (this crate has no [lib] target, so an
//! example can't `use crate::russh_tunnel` — see the module's own doc
//! comment) and drives it against the disposable `servera-russh-test`
//! container. Run with:
//!   cargo run --example russh_tunnel_e2e
//!
//! Host-key checking here accepts anything — fine for a throwaway test
//! target, never acceptable in the real client.

#[path = "../src/russh_tunnel.rs"]
mod russh_tunnel;

use russh::client::{self, Handle};
use russh::keys::PublicKeyOrCertificate;
use russh_tunnel::RemoteForwards;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

struct InsecureHandler {
    remote_forwards: RemoteForwards,
}

impl client::Handler for InsecureHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        _server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        Ok(true)
    }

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

async fn connect() -> Result<(Handle<InsecureHandler>, RemoteForwards), Box<dyn std::error::Error>> {
    let config = Arc::new(client::Config {
        nodelay: true,
        ..Default::default()
    });
    let remote_forwards = RemoteForwards::default();
    let handler = InsecureHandler {
        remote_forwards: remote_forwards.clone(),
    };
    let mut handle = client::connect(config, ("127.0.0.1", 12222), handler).await?;
    let authed = handle.authenticate_password("testuser", "testpass").await?;
    if !authed.success() {
        return Err("auth failed".into());
    }
    Ok((handle, remote_forwards))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    match tokio::time::timeout(Duration::from_secs(60), run()).await {
        Ok(result) => result,
        Err(_) => {
            eprintln!("E2E TIMED OUT after 60s — see which println was last printed above");
            std::process::exit(1);
        }
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let (handle, remote_forwards) = connect().await?;
    let handle = Arc::new(handle);
    println!("connected + authenticated");

    // ── 1. -L: forward a local port to the container's own sshd (2222 as
    // seen from inside the container). A real SSH banner coming back over
    // the forwarded connection proves channel_open_direct_tcpip + the
    // bidirectional pump actually carry bytes both ways. ──────────────────
    {
        let tunnel = russh_tunnel::start_local_forward(handle.clone(), 0, "127.0.0.1", 2222).await?;
        println!("-L bound to 127.0.0.1:{}", tunnel.local_port);
        let mut sock = TcpStream::connect(("127.0.0.1", tunnel.local_port)).await?;
        let mut buf = [0u8; 64];
        let n = tokio::time::timeout(Duration::from_secs(5), sock.read(&mut buf)).await??;
        let banner = String::from_utf8_lossy(&buf[..n]);
        println!("-L banner: {:?}", banner.trim());
        if !banner.starts_with("SSH-") {
            return Err(format!("-L did not carry a real SSH banner: {banner:?}").into());
        }
    }

    // ── 2. -R, the actual bug this phase fixes: a payload LARGER than one
    // transfer chunk (the old ssh2 path used 4MB chunks; russh's default max
    // packet size is far smaller) sent from inside the container back to a
    // listener on this machine, through the forwarded port, must arrive
    // byte-for-byte — not truncated at the first WouldBlock. ──────────────
    {
        let local_listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let local_port = local_listener.local_addr()?.port();

        let accept_task = tokio::spawn(async move {
            let (mut sock, _) = local_listener.accept().await?;
            let mut received = Vec::new();
            sock.read_to_end(&mut received).await?;
            Ok::<Vec<u8>, std::io::Error>(received)
        });

        let tunnel = russh_tunnel::start_remote_forward(
            handle.clone(),
            remote_forwards,
            0, // let the server pick the port
            "127.0.0.1",
            local_port,
        )
        .await?;
        println!("-R listening on the server's port {}", tunnel.remote_port);

        // 200KB: well over any single-packet or single-chunk boundary on
        // either side.
        const PAYLOAD_SIZE: usize = 200_000;
        let status = tokio::process::Command::new("docker")
            .args([
                "exec",
                "servera-russh-test",
                "sh",
                "-c",
                &format!(
                    "head -c {PAYLOAD_SIZE} /dev/urandom > /tmp/payload && \
                     nc -q1 127.0.0.1 {} < /tmp/payload && \
                     wc -c < /tmp/payload",
                    tunnel.remote_port
                ),
            ])
            .output()
            .await?;
        if !status.status.success() {
            return Err(format!(
                "docker exec nc failed: {}",
                String::from_utf8_lossy(&status.stderr)
            )
            .into());
        }
        let sent_size: usize = String::from_utf8_lossy(&status.stdout).trim().parse()?;
        println!("sent {sent_size} bytes from inside the container");

        let received = tokio::time::timeout(Duration::from_secs(10), accept_task).await???;
        println!(
            "received {} bytes on the local listener (expected {})",
            received.len(),
            PAYLOAD_SIZE
        );
        if received.len() != PAYLOAD_SIZE {
            return Err(format!(
                "-R TRUNCATED the payload: sent {PAYLOAD_SIZE}, received {} — this is the exact bug this phase exists to fix",
                received.len()
            )
            .into());
        }
        drop(tunnel);
    }

    // ── 3. -D: a real (minimal) SOCKS5 client through start_dynamic_forward,
    // proxying to the same sshd banner check as -L. Exercises the handshake
    // hand-off into the shared pump path live — the handshake's own wire
    // parsing already has unit-test coverage, this checks the integration. ──
    {
        let tunnel = russh_tunnel::start_dynamic_forward(handle.clone(), 0).await?;
        println!("-D SOCKS5 proxy on 127.0.0.1:{}", tunnel.local_port);
        let mut sock = TcpStream::connect(("127.0.0.1", tunnel.local_port)).await?;
        // Greeting: SOCKS5, 1 method, no-auth.
        sock.write_all(&[0x05, 0x01, 0x00]).await?;
        let mut greeting_reply = [0u8; 2];
        sock.read_exact(&mut greeting_reply).await?;
        if greeting_reply != [0x05, 0x00] {
            return Err(format!("-D SOCKS5 greeting rejected: {greeting_reply:?}").into());
        }
        // CONNECT to 127.0.0.1:2222 (IPv4).
        sock.write_all(&[0x05, 0x01, 0x00, 0x01, 127, 0, 0, 1, 0x08, 0xAE]).await?; // port 2222
        let mut connect_reply = [0u8; 10];
        sock.read_exact(&mut connect_reply).await?;
        if connect_reply[1] != 0x00 {
            return Err(format!("-D SOCKS5 CONNECT failed, reply code {}", connect_reply[1]).into());
        }
        let mut buf = [0u8; 64];
        let n = tokio::time::timeout(Duration::from_secs(5), sock.read(&mut buf)).await??;
        let banner = String::from_utf8_lossy(&buf[..n]);
        println!("-D banner via SOCKS5: {:?}", banner.trim());
        if !banner.starts_with("SSH-") {
            return Err(format!("-D did not carry a real SSH banner: {banner:?}").into());
        }
    }

    handle
        .disconnect(russh::Disconnect::ByApplication, "", "")
        .await?;
    println!("ALL CHECKS PASSED");
    Ok(())
}
