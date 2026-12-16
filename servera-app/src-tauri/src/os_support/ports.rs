//! Listening TCP ports, per remote OS.
//!
//! One command per OS family. On Unix the command is a small `sh` script that
//! picks the right tool from `uname -s` and prints a `#fmt:` marker line first,
//! so the parser knows which output it is reading without the app having to
//! model every BSD as a distinct `RemoteOs`.

use serde::{Deserialize, Serialize};

use crate::ssh_client::{shell_escape, RemoteOs};

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct PortEntry {
    pub port: u16,
    pub address: String,
    pub state: String,
    pub pid: Option<u32>,
    pub process: String,
}

const UNIX_SCRIPT: &str = r##"case "$(uname -s)" in
Linux)
  if command -v ss >/dev/null 2>&1; then echo "#fmt:ss"; ss -tlnp;
  else echo "#fmt:netstat"; netstat -tlnp; fi ;;
FreeBSD|OpenBSD|NetBSD|DragonFly)
  echo "#fmt:sockstat"; sockstat -46l ;;
*)
  echo "#fmt:lsof"; lsof -nP -iTCP -sTCP:LISTEN ;;
esac"##;

/// The command that lists listening TCP sockets on `os`.
pub fn list_cmd(os: RemoteOs) -> String {
    match os {
        // One `address|port|pid|name` line per listener.
        RemoteOs::Windows => {
            r#"powershell -NoProfile -Command "Get-NetTCPConnection -State Listen | ForEach-Object { $n=(Get-Process -Id $_.OwningProcess -ErrorAction SilentlyContinue).ProcessName; '{0}|{1}|{2}|{3}' -f $_.LocalAddress, $_.LocalPort, $_.OwningProcess, $n }""#.to_string()
        }
        _ => format!("sh -c {}", shell_escape(UNIX_SCRIPT)),
    }
}

pub fn parse(os: RemoteOs, output: &str) -> Vec<PortEntry> {
    let mut entries = match os {
        RemoteOs::Windows => parse_windows(output),
        _ => {
            let fmt = output
                .lines()
                .find_map(|l| l.trim().strip_prefix("#fmt:"))
                .unwrap_or("ss");
            output
                .lines()
                .filter(|l| !l.trim().is_empty() && !l.starts_with("#fmt:"))
                .filter_map(|l| match fmt {
                    "netstat" => parse_netstat_line(l),
                    "lsof" => parse_lsof_line(l),
                    "sockstat" => parse_sockstat_line(l),
                    _ => parse_ss_line(l),
                })
                .collect()
        }
    };
    // One socket is often listed several times (IPv4 + IPv6 workers, lsof per
    // fd); the UI keys on address:port.
    entries.sort_by(|a, b| a.port.cmp(&b.port).then_with(|| a.address.cmp(&b.address)));
    entries.dedup_by(|a, b| a.port == b.port && a.address == b.address);
    entries
}

/// `0.0.0.0:22`, `[::]:22`, `:::22`, `*:22` -> (address, port).
fn split_addr(s: &str) -> Option<(String, u16)> {
    let i = s.rfind(':')?;
    let port: u16 = s[i + 1..].parse().ok()?;
    let addr = s[..i].trim_matches(|c| c == '[' || c == ']');
    Some((if addr.is_empty() { "*".to_string() } else { addr.to_string() }, port))
}

fn entry(addr: &str, pid: Option<u32>, process: &str) -> Option<PortEntry> {
    let (address, port) = split_addr(addr)?;
    Some(PortEntry { port, address, state: "LISTEN".to_string(), pid, process: process.to_string() })
}

// LISTEN 0 4096 0.0.0.0:22 0.0.0.0:* users:(("sshd",pid=801,fd=3))
fn parse_ss_line(line: &str) -> Option<PortEntry> {
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() < 5 || parts[0] == "State" {
        return None;
    }
    let tail = parts[5..].join(" ");
    let pid = tail
        .split("pid=")
        .nth(1)
        .and_then(|s| s.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|s| s.parse().ok());
    let process = tail
        .split('"')
        .nth(1)
        .unwrap_or("")
        .to_string();
    entry(parts[3], pid, &process)
}

// tcp  0  0 0.0.0.0:22  0.0.0.0:*  LISTEN  801/sshd     (PID/Program is "-" without privilege)
fn parse_netstat_line(line: &str) -> Option<PortEntry> {
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() < 6 || !parts[0].starts_with("tcp") || !parts.contains(&"LISTEN") {
        return None;
    }
    let (pid, process) = match parts.get(6).and_then(|s| s.split_once('/')) {
        Some((p, name)) => (p.parse().ok(), name),
        None => (None, ""),
    };
    entry(parts[3], pid, process)
}

// node  1234  me  20u  IPv4  0x1  0t0  TCP  *:3000 (LISTEN)
fn parse_lsof_line(line: &str) -> Option<PortEntry> {
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() < 3 || parts[0] == "COMMAND" || parts.last() != Some(&"(LISTEN)") {
        return None;
    }
    let addr = parts[parts.len().checked_sub(2)?];
    // lsof escapes spaces in names as \x20.
    entry(addr, parts[1].parse().ok(), &parts[0].replace("\\x20", " "))
}

// root  sshd  801  4  tcp6  *:22  *:*
fn parse_sockstat_line(line: &str) -> Option<PortEntry> {
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() < 6 || !parts[4].starts_with("tcp") {
        return None;
    }
    entry(parts[5], parts[2].parse().ok(), parts[1])
}

fn parse_windows(output: &str) -> Vec<PortEntry> {
    output
        .lines()
        .filter_map(|line| {
            let mut p = line.trim().splitn(4, '|');
            let address = p.next()?.trim().to_string();
            let port: u16 = p.next()?.trim().parse().ok()?;
            let pid: Option<u32> = p.next()?.trim().parse().ok();
            let process = p.next().unwrap_or("").trim().to_string();
            Some(PortEntry { port, address, state: "LISTEN".to_string(), pid, process })
        })
        .collect()
}
