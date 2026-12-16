//! The Docker panel's commands that take something the host handed back (a
//! container id, a compose file path, a project name) and send it back to a
//! shell: live stats, `inspect`, log streams and Compose stacks. These run
//! through the auto-escalating exec path, which retries under sudo when the
//! docker socket refuses the login user, so every input is validated and
//! shell-escaped here first. The Compose tab used to `cd` into a path from
//! `find` unquoted.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::ssh_client::shell_escape;

// ── validation ──────────────────────────────────────────────────────────────

/// A container id or name as Docker allows them: `[a-zA-Z0-9][a-zA-Z0-9_.-]*`.
pub fn check_container(r: &str) -> Result<(), String> {
    let mut chars = r.chars();
    let ok = r.len() <= 128
        && chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    if ok {
        Ok(())
    } else {
        Err(format!("Invalid container reference: {r}"))
    }
}

/// A Compose project name as Compose normalizes them.
pub fn check_project(p: &str) -> Result<(), String> {
    let mut chars = p.chars();
    let ok = p.len() <= 128
        && chars.next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'));
    if ok {
        Ok(())
    } else {
        Err(format!("Invalid Compose project name: {p}"))
    }
}

fn check_compose_file(path: &str) -> Result<(), String> {
    if path.starts_with('/') && path.len() <= 4096 && !path.chars().any(|c| c.is_control()) {
        Ok(())
    } else {
        Err(format!("Invalid compose file path: {path}"))
    }
}

// ── stats ───────────────────────────────────────────────────────────────────

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct ContainerStats {
    /// The short id, as `docker ps` prints it.
    pub id: String,
    pub name: String,
    pub cpu: f32,
    pub mem_pct: f32,
    pub mem_used: String,
    pub mem_limit: String,
    pub net_io: String,
    pub block_io: String,
    pub pids: Option<u32>,
}

/// One sample of every running container. `--no-stream` still measures CPU
/// over about a second, so this takes that long to return.
pub fn stats_cmd() -> String {
    "docker stats --no-stream --format '{{.ID}}|{{.Name}}|{{.CPUPerc}}|{{.MemUsage}}|{{.MemPerc}}|{{.NetIO}}|{{.BlockIO}}|{{.PIDs}}'"
        .to_string()
}

pub fn parse_stats(output: &str) -> Vec<ContainerStats> {
    let pct = |s: &str| s.trim().trim_end_matches('%').parse::<f32>().unwrap_or(0.0);
    output
        .lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.trim().split('|').collect();
            if f.len() < 8 || f[0].is_empty() {
                return None;
            }
            let (used, limit) = f[3].split_once(" / ").unwrap_or((f[3], ""));
            Some(ContainerStats {
                id: f[0].trim().to_string(),
                name: f[1].trim().to_string(),
                cpu: pct(f[2]),
                mem_pct: pct(f[4]),
                mem_used: used.trim().to_string(),
                mem_limit: limit.trim().to_string(),
                net_io: f[5].trim().to_string(),
                block_io: f[6].trim().to_string(),
                pids: f[7].trim().parse().ok(),
            })
        })
        .collect()
}

// ── inspect / logs ──────────────────────────────────────────────────────────

pub fn inspect_cmd(container: &str) -> Result<String, String> {
    check_container(container)?;
    Ok(format!("docker inspect --type container {}", shell_escape(container)))
}

/// `docker inspect` prints an array; the panel wants its one element.
pub fn parse_inspect(output: &str) -> Result<serde_json::Value, String> {
    let v: serde_json::Value =
        serde_json::from_str(output.trim()).map_err(|e| format!("Unexpected output from docker inspect: {e}"))?;
    v.as_array()
        .and_then(|a| a.first())
        .cloned()
        .ok_or_else(|| "docker inspect returned nothing".to_string())
}

/// New log lines from now on; the panel has already shown the recent ones.
pub fn container_follow_cmd(container: &str) -> Result<String, String> {
    check_container(container)?;
    Ok(format!("docker logs -f --tail 0 {}", shell_escape(container)))
}

// ── Compose ─────────────────────────────────────────────────────────────────

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct ComposeStack {
    pub name: String,
    /// Compose's own summary, `running(2), exited(1)`; empty when not deployed.
    pub status: String,
    pub config_files: Vec<String>,
    /// Whether the project has containers, running or not.
    pub deployed: bool,
    pub running: u32,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ComposeAction {
    Up,
    Down,
    Restart,
    Stop,
    Pull,
    Logs,
}

/// Compose v2's own list of projects, stopped ones included.
pub const COMPOSE_LS_CMD: &str = "docker compose ls -a --format json";

/// Compose files on disk, for stacks that have never been brought up (or
/// whose containers are gone). Pseudo-filesystems, Docker's own storage and
/// dependency trees are pruned so this stays quick on a busy host.
pub fn compose_find_cmd() -> String {
    let script = r"find / -maxdepth 5 \( -path /proc -o -path /sys -o -path /dev -o -path /run -o -path /boot \
-o -path /snap -o -path /var/lib/docker -o -path /var/lib/containerd -o -path /var/cache -o -path /var/log \
-o -path /usr/share -o -path /usr/lib -o -path /usr/lib64 -o -path /usr/include -o -path /usr/src \
-o -name node_modules -o -name .git \) -prune -o -type f \( -name docker-compose.yml -o -name docker-compose.yaml \
-o -name compose.yml -o -name compose.yaml \) -print 2>/dev/null | head -n 100; true";
    format!("sh -c {}", shell_escape(script))
}

/// The project name Compose gives a directory: its base name, lowercased,
/// with everything but `[a-z0-9_-]` dropped and no leading `_` or `-`.
fn project_name_for(dir: &str) -> String {
    let base = dir.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    let name: String = base
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'))
        .collect();
    name.trim_start_matches(['_', '-']).to_string()
}

fn parent_dir(path: &str) -> &str {
    match path.rsplit_once('/') {
        Some(("", _)) | None => "/",
        Some((dir, _)) => dir,
    }
}

/// `running(2), exited(1)` → 2.
fn running_count(status: &str) -> u32 {
    status
        .split(',')
        .filter_map(|part| part.trim().strip_prefix("running(")?.strip_suffix(')')?.parse::<u32>().ok())
        .sum()
}

#[derive(Deserialize)]
struct LsEntry {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Status", default)]
    status: String,
    #[serde(rename = "ConfigFiles", default)]
    config_files: String,
}

/// Projects from `docker compose ls` (either may be empty: Compose v1 has no
/// `ls`), then every compose file found on disk that none of them uses.
pub fn merge_stacks(ls_json: &str, found: &str) -> Vec<ComposeStack> {
    let entries: Vec<LsEntry> = serde_json::from_str(ls_json.trim()).unwrap_or_default();
    let mut stacks: Vec<ComposeStack> = entries
        .into_iter()
        .map(|e| ComposeStack {
            running: running_count(&e.status),
            config_files: e
                .config_files
                .split(',')
                .map(str::trim)
                .filter(|f| !f.is_empty())
                .map(str::to_string)
                .collect(),
            name: e.name,
            status: e.status,
            deployed: true,
        })
        .collect();

    let mut known: HashSet<String> = stacks.iter().flat_map(|s| s.config_files.iter().cloned()).collect();
    for path in found.lines().map(str::trim).filter(|l| l.starts_with('/')) {
        if !known.insert(path.to_string()) {
            continue;
        }
        stacks.push(ComposeStack {
            name: project_name_for(parent_dir(path)),
            status: String::new(),
            config_files: vec![path.to_string()],
            deployed: false,
            running: 0,
        });
    }
    stacks
}

/// Picks `docker compose` (v2) or `docker-compose` (v1) into "$@", so a real
/// failure of the one that exists is not masked by retrying the other.
const COMPOSE_PICK: &str = "if docker compose version >/dev/null 2>&1; then set -- docker compose; \
elif command -v docker-compose >/dev/null 2>&1; then set -- docker-compose; \
else echo 'Docker Compose is not installed on this host' >&2; exit 127; fi";

fn compose_base(project: Option<&str>, files: &[String]) -> Result<(String, String), String> {
    if project.is_none() && files.is_empty() {
        return Err("A Compose project or compose file is required".to_string());
    }
    let mut args = String::new();
    if let Some(p) = project {
        check_project(p)?;
        args.push_str(&format!(" -p {}", shell_escape(p)));
    }
    for f in files {
        check_compose_file(f)?;
        args.push_str(&format!(" -f {}", shell_escape(f)));
    }
    // Relative paths in the file (build contexts, env_file, bind mounts) and
    // its .env resolve against its own directory.
    let cd = files
        .first()
        .map(|f| format!("cd {} && ", shell_escape(parent_dir(f))))
        .unwrap_or_default();
    Ok((cd, args))
}

pub fn compose_cmd(project: Option<&str>, files: &[String], action: ComposeAction) -> Result<String, String> {
    let (cd, args) = compose_base(project, files)?;
    let sub = match action {
        ComposeAction::Up => "up -d",
        ComposeAction::Down => "down",
        ComposeAction::Restart => "restart",
        ComposeAction::Stop => "stop",
        ComposeAction::Pull => "pull",
        ComposeAction::Logs => "logs --no-color --tail 200",
    };
    let script = format!("{COMPOSE_PICK}; {cd}\"$@\"{args} {sub}");
    Ok(format!("sh -c {}", shell_escape(&script)))
}

/// Follows a deployed project's logs from now on. Compose v2 finds the
/// project's containers by name alone, so no file is needed.
pub fn compose_follow_cmd(project: &str) -> Result<String, String> {
    let (cd, args) = compose_base(Some(project), &[])?;
    let script = format!("{COMPOSE_PICK}; {cd}\"$@\"{args} logs -f --tail 0 --no-color");
    Ok(format!("sh -c {}", shell_escape(&script)))
}
