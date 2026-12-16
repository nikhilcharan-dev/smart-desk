//! Firewall management for the hosts we can manage: ufw (Debian family, Arch,
//! Alpine) and firewalld (RHEL family, openSUSE). Every method here only
//! *builds* a command or *parses* output; running it (always elevated) is the
//! Tauri command's job.
//!
//! Everything that ends up in a root shell is validated first: ports against a
//! strict grammar, service names against a character allowlist, and the result
//! shell-escaped. The panel's free-text field used to be interpolated raw.

use serde::{Deserialize, Serialize};

use crate::ssh_client::shell_escape;

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    Ufw,
    Firewalld,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct FirewallRule {
    /// Stable handle used to delete the rule: a number for ufw, `port:80/tcp`,
    /// `service:ssh` or `rich:<rule>` for firewalld.
    pub id: String,
    pub target: String,
    pub action: String,
    pub from: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct FirewallStatus {
    pub active: bool,
    pub zone: Option<String>,
    pub rules: Vec<FirewallRule>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct FirewallInfo {
    /// The firewall to manage, if one is installed.
    pub backend: Option<Backend>,
    /// What the one-click install would add when nothing is installed.
    pub install_package: Option<String>,
}

// ── detection ───────────────────────────────────────────────────────────────

/// Prints `ufw:yes|`, `firewalld:yes|` and `firewalld_active:<systemctl word>`.
pub fn detect_cmd() -> String {
    let script = r#"u=$(command -v ufw 2>/dev/null); f=$(command -v firewall-cmd 2>/dev/null)
echo "ufw:${u:+yes}"; echo "firewalld:${f:+yes}"
echo "firewalld_active:$(systemctl is-active firewalld 2>/dev/null)""#;
    format!("sh -c {}", shell_escape(script))
}

/// An active firewalld wins; otherwise whichever is installed (ufw first).
pub fn choose_backend(output: &str) -> Option<Backend> {
    let has = |key: &str| output.lines().any(|l| l.trim() == format!("{key}:yes"));
    let fwd_active = output.lines().any(|l| l.trim() == "firewalld_active:active");
    if has("firewalld") && fwd_active {
        Some(Backend::Firewalld)
    } else if has("ufw") {
        Some(Backend::Ufw)
    } else if has("firewalld") {
        Some(Backend::Firewalld)
    } else {
        None
    }
}

/// The package to offer for a package manager (by `PackageManager::name`).
pub fn install_package(manager_name: &str) -> Option<&'static str> {
    let n = manager_name.to_lowercase();
    if n.contains("yum") || n.contains("dnf") || n.contains("zypper") {
        Some("firewalld")
    } else if n.contains("apt") || n.contains("pacman") || n.contains("apk") {
        Some("ufw")
    } else {
        None
    }
}

// ── input validation ────────────────────────────────────────────────────────

/// A port or range as `80`, `8000:8100` or `8000-8100`, returned as (from, to).
fn parse_port_spec(s: &str) -> Option<(u16, Option<u16>)> {
    let s = s.trim();
    let num = |p: &str| p.parse::<u16>().ok().filter(|n| *n > 0);
    match s.split_once(|c| c == ':' || c == '-') {
        None => Some((num(s)?, None)),
        Some((a, b)) => {
            let (a, b) = (num(a)?, num(b)?);
            (a < b).then_some((a, Some(b)))
        }
    }
}

fn valid_service(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 48
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | ' '))
        && !s.starts_with('-')
        && !s.trim().is_empty()
}

fn valid_proto(p: &str) -> bool {
    matches!(p, "tcp" | "udp" | "any")
}

enum Target {
    Port { spec: String, range: bool },
    Service(String),
}

fn parse_target(input: &str) -> Result<Target, String> {
    let input = input.trim();
    if input.chars().all(|c| c.is_ascii_digit() || c == ':' || c == '-') && input.chars().any(|c| c.is_ascii_digit()) {
        let (a, b) = parse_port_spec(input).ok_or_else(|| format!("Invalid port or range: {input}"))?;
        Ok(match b {
            None => Target::Port { spec: a.to_string(), range: false },
            Some(b) => Target::Port { spec: format!("{a}-{b}"), range: true },
        })
    } else if valid_service(input) {
        Ok(Target::Service(input.to_string()))
    } else {
        Err(format!("Invalid port or service name: {input}"))
    }
}

fn check_action(action: &str) -> Result<&str, String> {
    match action {
        "allow" | "deny" => Ok(action),
        _ => Err(format!("Unknown action: {action}")),
    }
}

// ── per-backend commands ────────────────────────────────────────────────────

impl Backend {
    pub fn status_cmd(&self) -> String {
        match self {
            Backend::Ufw => "ufw status numbered".to_string(),
            Backend::Firewalld => {
                // `--permanent --list-all` is the configuration we edit; the
                // runtime state is only needed to say active or not.
                let script = r##"s=$(firewall-cmd --state 2>&1); echo "#state:$s"
if [ "$s" = running ]; then firewall-cmd --permanent --list-all; fi"##;
                format!("sh -c {}", shell_escape(script))
            }
        }
    }

    pub fn toggle_cmd(&self, enable: bool) -> String {
        match (self, enable) {
            (Backend::Ufw, true) => "ufw --force enable".to_string(),
            (Backend::Ufw, false) => "ufw disable".to_string(),
            (Backend::Firewalld, true) => "systemctl enable --now firewalld".to_string(),
            (Backend::Firewalld, false) => "systemctl disable --now firewalld".to_string(),
        }
    }

    pub fn add_rule_cmd(&self, action: &str, target: &str, proto: &str) -> Result<String, String> {
        let action = check_action(action)?;
        if !valid_proto(proto) {
            return Err(format!("Unknown protocol: {proto}"));
        }
        let target = parse_target(target)?;
        match self {
            Backend::Ufw => Ok(match target {
                Target::Port { spec, range } => {
                    let spec = spec.replace('-', ":");
                    if proto == "any" {
                        if range {
                            return Err("A protocol (tcp or udp) is required for a port range".to_string());
                        }
                        format!("ufw {action} {spec}")
                    } else {
                        format!("ufw {action} {spec}/{proto}")
                    }
                }
                // Application profiles cannot take a protocol.
                Target::Service(name) => format!("ufw {action} {}", shell_escape(&name)),
            }),
            Backend::Firewalld => {
                let protos: Vec<&str> = if proto == "any" { vec!["tcp", "udp"] } else { vec![proto] };
                let mut cmds: Vec<String> = Vec::new();
                match (&target, action) {
                    (Target::Port { spec, .. }, "allow") => {
                        for p in &protos {
                            cmds.push(format!("firewall-cmd --permanent --add-port={spec}/{p}"));
                        }
                    }
                    (Target::Service(name), "allow") => {
                        cmds.push(format!("firewall-cmd --permanent --add-service={}", shell_escape(name)));
                    }
                    (Target::Port { spec, .. }, _) => {
                        for p in &protos {
                            let rule = format!("rule port port=\"{spec}\" protocol=\"{p}\" reject");
                            cmds.push(format!("firewall-cmd --permanent --add-rich-rule={}", shell_escape(&rule)));
                        }
                    }
                    (Target::Service(name), _) => {
                        let rule = format!("rule service name=\"{name}\" reject");
                        cmds.push(format!("firewall-cmd --permanent --add-rich-rule={}", shell_escape(&rule)));
                    }
                }
                cmds.push("firewall-cmd --reload".to_string());
                Ok(format!("sh -c {}", shell_escape(&cmds.join(" && "))))
            }
        }
    }

    pub fn delete_rule_cmd(&self, id: &str) -> Result<String, String> {
        match self {
            Backend::Ufw => {
                let n: u32 = id.trim().parse().map_err(|_| format!("Invalid rule number: {id}"))?;
                Ok(format!("ufw --force delete {n}"))
            }
            Backend::Firewalld => {
                let (kind, value) = id.split_once(':').ok_or_else(|| format!("Invalid rule id: {id}"))?;
                let flag = match kind {
                    "port" => {
                        let (spec, proto) = value.split_once('/').ok_or("Invalid port rule")?;
                        if parse_port_spec(spec).is_none() || !matches!(proto, "tcp" | "udp") {
                            return Err(format!("Invalid port rule: {value}"));
                        }
                        format!("--remove-port={value}")
                    }
                    "service" => {
                        if !valid_service(value) {
                            return Err(format!("Invalid service: {value}"));
                        }
                        format!("--remove-service={}", shell_escape(value))
                    }
                    // The text comes straight from firewalld's own listing and
                    // is passed back verbatim, so it is escaped, not re-parsed.
                    "rich" => format!("--remove-rich-rule={}", shell_escape(value)),
                    _ => return Err(format!("Invalid rule id: {id}")),
                };
                let script = format!("firewall-cmd --permanent {flag} && firewall-cmd --reload");
                Ok(format!("sh -c {}", shell_escape(&script)))
            }
        }
    }

    pub fn parse_status(&self, output: &str) -> Result<FirewallStatus, String> {
        match self {
            Backend::Ufw => parse_ufw(output),
            Backend::Firewalld => Ok(parse_firewalld(output)),
        }
    }
}

// ── parsing ─────────────────────────────────────────────────────────────────

fn parse_ufw(output: &str) -> Result<FirewallStatus, String> {
    if output.contains("inactive") {
        return Ok(FirewallStatus { active: false, zone: None, rules: Vec::new() });
    }
    if !output.contains("Status: active") {
        return Err(format!("Unexpected output from ufw: {}", output.trim().chars().take(200).collect::<String>()));
    }
    // [ 1] 22/tcp                     ALLOW IN    Anywhere
    let actions = ["ALLOW IN", "DENY IN", "REJECT IN", "LIMIT IN", "ALLOW OUT", "DENY OUT", "REJECT OUT", "ALLOW FWD", "DENY FWD", "ALLOW", "DENY", "REJECT", "LIMIT"];
    let mut rules = Vec::new();
    for line in output.lines() {
        let line = line.trim_start();
        let Some(rest) = line.strip_prefix('[') else { continue };
        let Some((num, rest)) = rest.split_once(']') else { continue };
        let Ok(id) = num.trim().parse::<u32>() else { continue };
        let rest = rest.trim();
        // The action column starts after at least two spaces from the target.
        let found = actions.iter().find_map(|a| {
            rest.find(&format!("  {a}")).or_else(|| rest.find(&format!(" {a} "))).map(|i| (i, *a))
        });
        let Some((i, action)) = found else { continue };
        let target = rest[..i].trim().to_string();
        let from = rest[i..].trim()[action.len()..].trim().to_string();
        rules.push(FirewallRule { id: id.to_string(), target, action: action.to_string(), from });
    }
    Ok(FirewallStatus { active: true, zone: None, rules })
}

fn parse_firewalld(output: &str) -> FirewallStatus {
    let state = output
        .lines()
        .find_map(|l| l.trim().strip_prefix("#state:"))
        .unwrap_or("")
        .trim();
    if state != "running" {
        return FirewallStatus { active: false, zone: None, rules: Vec::new() };
    }

    let mut zone = None;
    let mut rules = Vec::new();
    let mut in_rich = false;
    for line in output.lines().filter(|l| !l.starts_with("#state:")) {
        if line.trim().is_empty() {
            continue;
        }
        // "public (active)" - the only line that is not indented or "key: value".
        if !line.starts_with(char::is_whitespace) && zone.is_none() {
            zone = line.split_whitespace().next().map(str::to_string);
            continue;
        }
        let t = line.trim();
        if in_rich && line.starts_with(char::is_whitespace) && !t.contains(": ") && !t.ends_with(':') {
            rules.push(rich_rule(t));
            continue;
        }
        in_rich = false;
        if let Some(v) = t.strip_prefix("services:") {
            for s in v.split_whitespace() {
                rules.push(FirewallRule { id: format!("service:{s}"), target: s.to_string(), action: "ALLOW".into(), from: "Anywhere".into() });
            }
        } else if let Some(v) = t.strip_prefix("ports:") {
            for p in v.split_whitespace() {
                rules.push(FirewallRule { id: format!("port:{p}"), target: p.to_string(), action: "ALLOW".into(), from: "Anywhere".into() });
            }
        } else if t.starts_with("rich rules:") {
            in_rich = true;
        }
    }
    FirewallStatus { active: true, zone, rules }
}

fn rich_rule(raw: &str) -> FirewallRule {
    let action = if raw.ends_with("accept") {
        "ALLOW"
    } else if raw.ends_with("drop") {
        "DROP"
    } else if raw.ends_with("reject") || raw.contains(" reject ") {
        "REJECT"
    } else {
        "RULE"
    };
    let quoted = |key: &str| {
        raw.split(&format!("{key}=\"")).nth(1).and_then(|s| s.split('"').next()).map(str::to_string)
    };
    let target = match (quoted("port port"), quoted("protocol"), quoted("service name")) {
        (Some(p), Some(proto), _) => format!("{p}/{proto}"),
        (_, _, Some(svc)) => svc,
        _ => raw.to_string(),
    };
    let from = quoted("source address").unwrap_or_else(|| "Anywhere".to_string());
    FirewallRule { id: format!("rich:{raw}"), target, action: action.to_string(), from }
}
