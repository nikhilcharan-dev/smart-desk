//! Process listing and termination, per remote OS.
//!
//! Unix hosts (Linux, macOS, the BSDs) all take POSIX `ps -Ao`; the GNU-only
//! `ps aux --sort=-%cpu` it replaces fails outright on macOS and BSD. Windows
//! goes through PowerShell. The parser reads the header line, so it follows
//! whichever columns the local `ps` produced (busybox `ps` on Alpine has no
//! %CPU/%MEM, for instance) instead of assuming a fixed layout.

use serde::{Deserialize, Serialize};

use crate::ssh_client::{shell_escape, RemoteOs};

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct ProcessEntry {
    pub user: String,
    pub pid: u32,
    pub cpu: f32,
    pub mem: f32,
    pub command: String,
}

/// The command that lists processes on `os`.
pub fn list_cmd(os: RemoteOs) -> String {
    match os {
        RemoteOs::Windows => {
            // CPU% from the perf counters (summed over cores, so divide by the
            // core count); memory% of physical RAM. The owner is not available
            // from this class without elevation, so `user` is left empty.
            // No double quotes: this sits inside a quoted cmd.exe argument.
            r#"powershell -NoProfile -Command "$c=(Get-CimInstance Win32_ComputerSystem).NumberOfLogicalProcessors; $m=(Get-CimInstance Win32_OperatingSystem).TotalVisibleMemorySize*1KB; Get-CimInstance Win32_PerfFormattedData_PerfProc_Process | Where-Object { $_.IDProcess -ne 0 -and $_.Name -ne '_Total' } | ForEach-Object { '{0}|{1}|{2}|{3}' -f $_.IDProcess, [math]::Round($_.PercentProcessorTime/$c,1), [math]::Round(100*$_.WorkingSetPrivate/$m,1), $_.Name }""#.to_string()
        }
        // `-A`/`-o` are POSIX. Busybox (Alpine) rejects pcpu/pmem, so fall back
        // to the columns it does have.
        _ => {
            let script = "ps -Ao user,pid,pcpu,pmem,args 2>/dev/null || ps -o user,pid,vsz,args";
            format!("sh -c {}", shell_escape(script))
        }
    }
}

/// The command that force-kills `pid` on `os`.
pub fn kill_cmd(os: RemoteOs, pid: u32) -> String {
    match os {
        RemoteOs::Windows => format!("taskkill /F /PID {pid}"),
        _ => format!("kill -9 {pid}"),
    }
}

pub fn parse(os: RemoteOs, output: &str) -> Vec<ProcessEntry> {
    match os {
        RemoteOs::Windows => parse_windows(output),
        _ => parse_ps(output),
    }
}

fn parse_ps(output: &str) -> Vec<ProcessEntry> {
    let mut lines = output.lines().filter(|l| !l.trim().is_empty());
    let Some(header) = lines.next() else { return Vec::new() };
    let cols: Vec<String> = header.split_whitespace().map(|c| c.to_uppercase()).collect();
    // The last column (args/COMMAND) holds the rest of the line, spaces and all.
    let n = cols.len();
    if n < 2 {
        return Vec::new();
    }
    let idx = |names: &[&str]| cols[..n - 1].iter().position(|c| names.contains(&c.as_str()));
    let (i_user, i_pid) = (idx(&["USER", "UID"]), idx(&["PID"]));
    let (i_cpu, i_mem) = (idx(&["%CPU", "PCPU"]), idx(&["%MEM", "PMEM"]));
    let Some(i_pid) = i_pid else { return Vec::new() };

    lines
        .filter_map(|line| {
            let mut fields = Vec::with_capacity(n);
            let mut rest = line.trim_start();
            for _ in 0..n - 1 {
                let end = rest.find(char::is_whitespace)?;
                fields.push(&rest[..end]);
                rest = rest[end..].trim_start();
            }
            if rest.is_empty() {
                return None;
            }
            Some(ProcessEntry {
                user: i_user.map(|i| fields[i].to_string()).unwrap_or_default(),
                pid: fields[i_pid].parse().ok()?,
                cpu: i_cpu.and_then(|i| fields[i].parse().ok()).unwrap_or(0.0),
                mem: i_mem.and_then(|i| fields[i].parse().ok()).unwrap_or(0.0),
                command: rest.trim_end().to_string(),
            })
        })
        .collect()
}

fn parse_windows(output: &str) -> Vec<ProcessEntry> {
    output
        .lines()
        .filter_map(|line| {
            let mut p = line.trim().splitn(4, '|');
            let pid: u32 = p.next()?.trim().parse().ok()?;
            let cpu: f32 = p.next()?.trim().parse().unwrap_or(0.0);
            let mem: f32 = p.next()?.trim().parse().unwrap_or(0.0);
            let command = p.next()?.trim().to_string();
            if command.is_empty() {
                return None;
            }
            Some(ProcessEntry { user: String::new(), pid, cpu, mem, command })
        })
        .collect()
}
