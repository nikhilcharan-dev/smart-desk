//! Service (daemon) management per init system: systemd on Linux, launchd on
//! macOS and the Service Control Manager on Windows. Like the rest of
//! `os_support`, this only builds commands and parses their output; running
//! them (elevated where it matters) is the Tauri command's job.
//!
//! The service name is the one thing a caller supplies, and it ends up in a
//! root shell, so every builder checks it against a character allowlist and
//! escapes it (for `sh`, or for PowerShell on Windows).

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use crate::ssh_client::{ps_escape, shell_escape, RemoteOs};

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum InitSystem {
    Systemd,
    Launchd,
    Windows,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct ServicesInfo {
    /// The init system to manage, if the host runs one we support.
    pub init: Option<InitSystem>,
    /// Why there is nothing to manage, when `init` is `None`.
    pub reason: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct ServiceEntry {
    /// The handle every action takes: unit name, launchd label or service name.
    pub name: String,
    pub description: String,
    /// `active`, `inactive`, `failed`, `activating`, `deactivating` or
    /// `reloading`: systemd's ActiveState, which the other two are mapped onto.
    pub state: String,
    /// The init system's own word for it: `running`, `exited`, `dead`, `stopped`...
    pub sub: String,
    /// The start-on-boot setting as the init system words it (`enabled`,
    /// `static`, `masked`, `auto`, `manual`...), when it has one.
    pub boot: Option<String>,
    /// Whether that setting means "starts on boot".
    pub on_boot: Option<bool>,
    /// Whether enable/disable applies. Not to static, masked, generated or
    /// transient units, nor to Windows boot/system drivers.
    pub boot_toggle: bool,
    pub pid: Option<u32>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct ServiceField {
    pub label: String,
    pub value: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ServiceAction {
    Start,
    Stop,
    Restart,
    Enable,
    Disable,
}

// ── detection ───────────────────────────────────────────────────────────────

/// Linux only. `/run/systemd/system` is how sd_booted(3) tells that systemd is
/// PID 1: a container usually ships `systemctl` without running systemd, and
/// every systemctl call there fails.
pub fn detect_cmd() -> String {
    let script = "if [ -d /run/systemd/system ] && command -v systemctl >/dev/null 2>&1; then echo systemd; \
elif command -v rc-service >/dev/null 2>&1; then echo openrc; \
elif command -v systemctl >/dev/null 2>&1; then echo systemd-offline; \
else echo none; fi";
    format!("sh -c {}", shell_escape(script))
}

/// `probe` is `detect_cmd`'s output; it is only read for Linux.
pub fn detect(os: RemoteOs, probe: &str) -> ServicesInfo {
    let found = |init| ServicesInfo { init: Some(init), reason: None };
    let none = |reason: &str| ServicesInfo { init: None, reason: Some(reason.to_string()) };
    match os {
        RemoteOs::Darwin => found(InitSystem::Launchd),
        RemoteOs::Windows => found(InitSystem::Windows),
        RemoteOs::Linux => match probe.trim() {
            "systemd" => found(InitSystem::Systemd),
            "openrc" => none("This host uses OpenRC, which the Service Manager does not handle yet. Use rc-service and rc-update from the terminal."),
            "systemd-offline" => none("systemctl is installed but systemd is not running as PID 1 (common inside containers), so there are no services to manage."),
            _ => none("No supported service manager was found on this host (systemd, launchd or Windows services)."),
        },
    }
}

// ── input validation ────────────────────────────────────────────────────────

/// Unit names (`getty@tty1.service`, `dev-disk-by\x2duuid-….swap`), launchd
/// labels (`com.openssh.sshd`) and Windows service names (`MSSQL$SQLEXPRESS`)
/// all fit this set. A leading `-` would read as an option.
pub fn check_name(name: &str) -> Result<(), String> {
    let ok = !name.is_empty()
        && name.len() <= 256
        && !name.starts_with('-')
        && name.trim() == name
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '.' | '@' | '-' | '\\' | '$' | ' '));
    if ok {
        Ok(())
    } else {
        Err(format!("Invalid service name: {name}"))
    }
}

// ── listing ─────────────────────────────────────────────────────────────────

/// Windows commands are a `powershell -Command "…"` that cmd.exe receives as
/// one quoted argument, so the script itself carries no double quotes.
fn powershell(script: &str) -> String {
    format!("powershell -NoProfile -NonInteractive -Command \"{script}\"")
}

pub fn list_cmd(init: InitSystem) -> String {
    match init {
        // Loaded units carry the live state; unit files add the boot setting
        // and the services that are installed but not loaded (disabled ones).
        InitSystem::Systemd => {
            let script = "echo '#units'; systemctl list-units --type=service --all --no-legend --no-pager --plain 2>/dev/null; \
echo '#files'; systemctl list-unit-files --type=service --no-legend --no-pager 2>/dev/null; true";
            format!("sh -c {}", shell_escape(script))
        }
        InitSystem::Launchd => {
            let script = "launchctl list; echo '#disabled'; launchctl print-disabled system 2>/dev/null; true";
            format!("sh -c {}", shell_escape(script))
        }
        InitSystem::Windows => powershell(
            "Get-CimInstance Win32_Service | ForEach-Object { '{0}|{1}|{2}|{3}|{4}' -f $_.Name, $_.State, $_.StartMode, $_.ProcessId, $_.DisplayName }",
        ),
    }
}

pub fn parse_list(init: InitSystem, output: &str) -> Vec<ServiceEntry> {
    let mut list = match init {
        InitSystem::Systemd => parse_systemd(output),
        InitSystem::Launchd => parse_launchd(output),
        InitSystem::Windows => parse_windows(output),
    };
    list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    list
}

/// The first `n` whitespace-separated fields of `line`, and the rest of it.
fn split_fields(line: &str, n: usize) -> Option<(Vec<&str>, &str)> {
    let mut fields = Vec::with_capacity(n);
    let mut rest = line.trim_start();
    for _ in 0..n {
        if rest.is_empty() {
            return None;
        }
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        fields.push(&rest[..end]);
        rest = rest[end..].trim_start();
    }
    Some((fields, rest.trim_end()))
}

/// systemd's unit-file states that `enable`/`disable` act on.
fn systemd_boot(state: &str) -> (Option<bool>, bool) {
    match state {
        "enabled" | "enabled-runtime" => (Some(true), true),
        "disabled" => (Some(false), true),
        "static" | "indirect" | "generated" | "transient" | "alias" => (None, false),
        "masked" | "masked-runtime" => (Some(false), false),
        _ => (None, false),
    }
}

fn parse_systemd(output: &str) -> Vec<ServiceEntry> {
    let mut section = "";
    let mut units: BTreeMap<String, ServiceEntry> = BTreeMap::new();
    let mut files: HashMap<String, String> = HashMap::new();
    for line in output.lines() {
        let t = line.trim();
        if t == "#units" || t == "#files" {
            section = if t == "#units" { "units" } else { "files" };
            continue;
        }
        // Without --plain (older systemd), a failed unit is flagged with a
        // leading bullet.
        let t = t.trim_start_matches(['●', '*', '×']).trim_start();
        if t.is_empty() {
            continue;
        }
        match section {
            "units" => {
                let Some((f, desc)) = split_fields(t, 4) else { continue };
                let (unit, load, active, sub) = (f[0], f[1], f[2], f[3]);
                // `not-found` is a unit something refers to that is not installed.
                if !unit.ends_with(".service") || load == "not-found" {
                    continue;
                }
                units.insert(
                    unit.to_string(),
                    ServiceEntry {
                        name: unit.to_string(),
                        description: desc.to_string(),
                        state: active.to_string(),
                        sub: sub.to_string(),
                        boot: if load == "masked" { Some("masked".into()) } else { None },
                        on_boot: None,
                        boot_toggle: false,
                        pid: None,
                    },
                );
            }
            "files" => {
                let mut it = t.split_whitespace();
                if let (Some(unit), Some(state)) = (it.next(), it.next()) {
                    if unit.ends_with(".service") {
                        files.insert(unit.to_string(), state.to_string());
                    }
                }
            }
            _ => {}
        }
    }

    // An instance (`getty@tty1.service`) takes its template's file state.
    let file_state = |unit: &str| -> Option<&String> {
        files.get(unit).or_else(|| {
            let (head, _) = unit.split_once('@')?;
            files.get(&format!("{head}@.service"))
        })
    };
    for entry in units.values_mut() {
        if let Some(state) = file_state(&entry.name) {
            let (on_boot, toggle) = systemd_boot(state);
            entry.boot = Some(state.clone());
            entry.on_boot = on_boot;
            entry.boot_toggle = toggle;
        }
    }
    // Installed but not loaded: typically disabled services that are not
    // running. A template (`foo@.service`) cannot be started as it is, and an
    // alias (`sshd.service` for `ssh.service`) would show as a stopped twin
    // of a running service.
    for (unit, state) in &files {
        if units.contains_key(unit) || unit.contains("@.") || state == "alias" {
            continue;
        }
        let (on_boot, toggle) = systemd_boot(state);
        units.insert(
            unit.clone(),
            ServiceEntry {
                name: unit.clone(),
                description: String::new(),
                state: "inactive".into(),
                sub: "dead".into(),
                boot: Some(state.clone()),
                on_boot,
                boot_toggle: toggle,
                pid: None,
            },
        );
    }
    units.into_values().collect()
}

fn parse_launchd(output: &str) -> Vec<ServiceEntry> {
    let (list, disabled_part) = output.split_once("#disabled").unwrap_or((output, ""));

    // `"com.example.job" => disabled` (`=> true` before macOS 11), inside
    // the `disabled services = { … }` block.
    let mut disabled: HashMap<String, bool> = HashMap::new();
    for line in disabled_part.lines() {
        let t = line.trim();
        if t == "}" {
            break;
        }
        let Some((label, value)) = t.split_once("=>") else { continue };
        let label = label.trim().trim_matches('"');
        let value = value.trim();
        disabled.insert(label.to_string(), value == "disabled" || value == "true");
    }

    list.lines()
        .filter_map(|line| {
            // PID  Status  Label
            let mut it = line.split_whitespace();
            let (pid, status, label) = (it.next()?, it.next()?, it.next()?);
            if pid == "PID" {
                return None;
            }
            let pid: Option<u32> = pid.parse().ok();
            let failed = pid.is_none() && status != "0" && status != "-";
            let (state, sub) = if pid.is_some() {
                ("active", "running".to_string())
            } else if failed {
                ("failed", format!("exited {status}"))
            } else {
                ("inactive", "stopped".to_string())
            };
            let is_disabled = disabled.get(label).copied().unwrap_or(false);
            Some(ServiceEntry {
                name: label.to_string(),
                description: String::new(),
                state: state.into(),
                sub,
                boot: Some(if is_disabled { "disabled" } else { "enabled" }.into()),
                on_boot: Some(!is_disabled),
                boot_toggle: true,
                pid,
            })
        })
        .collect()
}

fn parse_windows(output: &str) -> Vec<ServiceEntry> {
    output
        .lines()
        .filter_map(|line| {
            let mut p = line.trim().splitn(5, '|');
            let name = p.next()?.trim();
            let state = p.next()?.trim();
            let mode = p.next()?.trim();
            let pid: Option<u32> = p.next()?.trim().parse().ok().filter(|n| *n != 0);
            let display = p.next().unwrap_or("").trim();
            if name.is_empty() {
                return None;
            }
            let mapped = match state {
                "Running" => "active",
                "Start Pending" | "Continue Pending" => "activating",
                "Stop Pending" | "Pause Pending" => "deactivating",
                _ => "inactive",
            };
            let (on_boot, toggle) = match mode {
                "Auto" => (Some(true), true),
                "Manual" | "Disabled" => (Some(false), true),
                // Boot and System are drivers the kernel loads itself.
                _ => (None, false),
            };
            Some(ServiceEntry {
                name: name.to_string(),
                description: display.to_string(),
                state: mapped.into(),
                sub: state.to_lowercase(),
                boot: Some(mode.to_lowercase()),
                on_boot,
                boot_toggle: toggle,
                pid,
            })
        })
        .collect()
}

// ── actions ─────────────────────────────────────────────────────────────────

pub fn action_cmd(init: InitSystem, name: &str, action: ServiceAction) -> Result<String, String> {
    check_name(name)?;
    Ok(match init {
        InitSystem::Systemd => {
            let verb = match action {
                ServiceAction::Start => "start",
                ServiceAction::Stop => "stop",
                ServiceAction::Restart => "restart",
                ServiceAction::Enable => "enable",
                ServiceAction::Disable => "disable",
            };
            format!("systemctl {verb} {}", shell_escape(name))
        }
        // Daemons in the system domain. A job with KeepAlive is restarted by
        // launchd after a stop; disabling it as well keeps it down from the
        // next boot.
        InitSystem::Launchd => {
            let target = shell_escape(&format!("system/{name}"));
            match action {
                ServiceAction::Start => format!("launchctl kickstart {target}"),
                ServiceAction::Stop => format!("launchctl kill SIGTERM {target}"),
                ServiceAction::Restart => format!("launchctl kickstart -k {target}"),
                ServiceAction::Enable => format!("launchctl enable {target}"),
                ServiceAction::Disable => format!("launchctl disable {target}"),
            }
        }
        // "Disable on boot" is Manual, as `systemctl disable` is: the service
        // can still be started by hand or by a dependent.
        InitSystem::Windows => {
            let n = ps_escape(name);
            let cmd = match action {
                ServiceAction::Start => format!("Start-Service -Name {n}"),
                ServiceAction::Stop => format!("Stop-Service -Name {n} -Force"),
                ServiceAction::Restart => format!("Restart-Service -Name {n} -Force"),
                ServiceAction::Enable => format!("Set-Service -Name {n} -StartupType Automatic"),
                ServiceAction::Disable => format!("Set-Service -Name {n} -StartupType Manual"),
            };
            powershell(&format!("{cmd} -ErrorAction Stop"))
        }
    })
}

/// The SSH server this app is most likely connected through.
fn is_ssh_server(name: &str) -> bool {
    let base = name.trim_end_matches(".service").to_lowercase();
    matches!(base.as_str(), "ssh" | "sshd" | "openssh" | "openssh-server" | "com.openssh.sshd")
}

/// What the sudo confirmation dialog says is about to happen.
pub fn action_label(name: &str, action: ServiceAction) -> String {
    let what = match action {
        ServiceAction::Start => format!("Start service {name}"),
        ServiceAction::Stop => format!("Stop service {name}"),
        ServiceAction::Restart => format!("Restart service {name}"),
        ServiceAction::Enable => format!("Start {name} on boot"),
        ServiceAction::Disable => format!("Stop starting {name} on boot"),
    };
    let risky = matches!(action, ServiceAction::Stop | ServiceAction::Restart | ServiceAction::Disable);
    if risky && is_ssh_server(name) {
        format!("{what}. This is the SSH server: new connections, including this app's reconnects, may be refused.")
    } else {
        what
    }
}

// ── details ─────────────────────────────────────────────────────────────────

const SYSTEMD_PROPS: &[&str] = &[
    "Description",
    "ActiveState",
    "SubState",
    "UnitFileState",
    "MainPID",
    "ActiveEnterTimestamp",
    "ExecMainStatus",
    "MemoryCurrent",
    "TasksCurrent",
    "Restart",
    "User",
    "FragmentPath",
];

pub fn detail_cmd(init: InitSystem, name: &str) -> Result<String, String> {
    check_name(name)?;
    Ok(match init {
        // Repeated --property rather than a comma list, which old systemd lacks.
        InitSystem::Systemd => {
            let props: Vec<String> = SYSTEMD_PROPS.iter().map(|p| format!("--property={p}")).collect();
            format!("systemctl show {} --no-pager {}", shell_escape(name), props.join(" "))
        }
        InitSystem::Launchd => format!("launchctl print {}", shell_escape(&format!("system/{name}"))),
        InitSystem::Windows => powershell(&format!(
            "$s = Get-CimInstance Win32_Service | Where-Object {{ $_.Name -eq {} }}; if ($s) {{ 'Display name|' + $s.DisplayName; 'Description|' + $s.Description; 'Main PID|' + $s.ProcessId; 'Run as|' + $s.StartName; 'Start mode|' + $s.StartMode; 'Binary|' + $s.PathName }}",
            ps_escape(name)
        )),
    })
}

fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

pub fn parse_detail(init: InitSystem, output: &str) -> Vec<ServiceField> {
    let field = |label: &str, value: String| ServiceField { label: label.to_string(), value };
    match init {
        InitSystem::Systemd => {
            let props: HashMap<&str, &str> = output
                .lines()
                .filter_map(|l| l.split_once('='))
                .map(|(k, v)| (k.trim(), v.trim()))
                .collect();
            let get = |k: &str| props.get(k).copied().filter(|v| !v.is_empty() && *v != "[not set]");
            // systemd prints u64::MAX for "not tracked".
            let counter = |k: &str| get(k).and_then(|v| v.parse::<u64>().ok()).filter(|n| *n != u64::MAX);
            let mut out = Vec::new();
            if let Some(d) = get("Description") {
                out.push(field("Description", d.to_string()));
            }
            if let Some(a) = get("ActiveState") {
                let sub = get("SubState").map(|s| format!(" ({s})")).unwrap_or_default();
                out.push(field("State", format!("{a}{sub}")));
            }
            if let Some(s) = get("UnitFileState") {
                out.push(field("On boot", s.to_string()));
            }
            if let Some(p) = get("MainPID").filter(|p| *p != "0") {
                out.push(field("Main PID", p.to_string()));
            }
            if get("ActiveState") == Some("active") {
                if let Some(t) = get("ActiveEnterTimestamp") {
                    out.push(field("Active since", t.to_string()));
                }
            }
            if let Some(s) = get("ExecMainStatus").filter(|s| *s != "0") {
                out.push(field("Last exit status", s.to_string()));
            }
            if let Some(m) = counter("MemoryCurrent") {
                out.push(field("Memory", human_bytes(m)));
            }
            if let Some(t) = counter("TasksCurrent") {
                out.push(field("Tasks", t.to_string()));
            }
            if let Some(r) = get("Restart") {
                out.push(field("Restart policy", r.to_string()));
            }
            if let Some(u) = get("User") {
                out.push(field("Runs as", u.to_string()));
            }
            if let Some(f) = get("FragmentPath") {
                out.push(field("Unit file", f.to_string()));
            }
            out
        }
        // Top-level `key = value` lines of `launchctl print`, one tab deep;
        // nested blocks (`arguments = {`) are skipped.
        InitSystem::Launchd => {
            let wanted = [
                ("state", "State"),
                ("pid", "PID"),
                ("last exit code", "Last exit"),
                ("runs", "Runs"),
                ("program", "Program"),
                ("path", "Plist"),
            ];
            let mut found: HashMap<&str, String> = HashMap::new();
            for line in output.lines() {
                if !line.starts_with('\t') || line.starts_with("\t\t") {
                    continue;
                }
                let Some((k, v)) = line.trim().split_once(" = ") else { continue };
                if v.ends_with('{') {
                    continue;
                }
                if let Some((key, _)) = wanted.iter().find(|(key, _)| *key == k) {
                    found.entry(key).or_insert_with(|| v.trim().to_string());
                }
            }
            wanted
                .iter()
                .filter_map(|(key, label)| found.remove(key).map(|v| field(label, v)))
                .collect()
        }
        InitSystem::Windows => output
            .lines()
            .filter_map(|l| l.trim().split_once('|'))
            .filter(|(k, v)| !v.trim().is_empty() && !(*k == "Main PID" && v.trim() == "0"))
            .map(|(k, v)| field(k, v.trim().to_string()))
            .collect(),
    }
}

// ── logs ────────────────────────────────────────────────────────────────────

/// launchd has no per-job log: the unified log is searched for the label as
/// a subsystem, or for the job's process, taken as the label's last part
/// (`com.openssh.sshd` → `sshd`).
fn launchd_predicate(name: &str) -> String {
    let process = name.rsplit('.').next().unwrap_or(name);
    format!("subsystem == \"{name}\" OR process == \"{process}\"")
}

/// The last `lines` lines of the service's log.
pub fn logs_cmd(init: InitSystem, name: &str, lines: u32) -> Result<String, String> {
    check_name(name)?;
    let lines = lines.clamp(10, 5000);
    Ok(match init {
        InitSystem::Systemd => format!(
            "journalctl -u {} -n {lines} --no-pager -o short-iso 2>&1",
            shell_escape(name)
        ),
        InitSystem::Launchd => {
            let script = format!(
                "log show --style syslog --last 2h --predicate {} | tail -n {lines}",
                shell_escape(&launchd_predicate(name))
            );
            format!("sh -c {}", shell_escape(&script))
        }
        // Service Control Manager events name the service by its display
        // name; a service that writes its own events uses its name as the
        // provider.
        InitSystem::Windows => powershell(&format!(
            "$n = {n}; $d = (Get-Service -Name $n -ErrorAction SilentlyContinue).DisplayName; \
$a = @(Get-WinEvent -FilterHashtable @{{LogName='System'; ProviderName='Service Control Manager'}} -MaxEvents 2000 -ErrorAction SilentlyContinue | Where-Object {{ $d -and $_.Message -like ('*' + $d + '*') }}); \
$b = @(Get-WinEvent -FilterHashtable @{{LogName='Application'; ProviderName=$n}} -MaxEvents {lines} -ErrorAction SilentlyContinue); \
($a + $b) | Sort-Object TimeCreated | Select-Object -Last {lines} | ForEach-Object {{ $_.TimeCreated.ToString('s') + ' ' + $_.ProviderName + ': ' + ($_.Message -replace '\\s+', ' ') }}",
            n = ps_escape(name)
        )),
    })
}

/// A command that follows the service's log from now on, for a log stream.
pub fn follow_cmd(init: InitSystem, name: &str) -> Result<String, String> {
    check_name(name)?;
    match init {
        InitSystem::Systemd => Ok(format!(
            "journalctl -u {} -f -n 0 --no-pager -o short-iso",
            shell_escape(name)
        )),
        InitSystem::Launchd => Ok(format!(
            "log stream --style syslog --predicate {}",
            shell_escape(&launchd_predicate(name))
        )),
        InitSystem::Windows => Err("Live logs are not available for Windows services; use Refresh.".to_string()),
    }
}
