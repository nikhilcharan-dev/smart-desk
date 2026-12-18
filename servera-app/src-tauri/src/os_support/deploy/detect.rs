//! Turns `scripts/scan.sh` output into a list of apps: the projects on disk,
//! the processes that run them (PM2, systemd, Docker or nothing), and the
//! domains nginx points at them.
//!
//! PM2 and Docker both report whole environments. Only variable *names* leave
//! this module: values are secrets and the UI has no use for them.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::Serialize;
use serde_json::Value;

use super::pipeline::DeployConfig;
use super::{bash_cmd, key_values, sections, APPS_DIR};

pub fn scan_cmd() -> String {
    bash_cmd(include_str!("scripts/scan.sh"), &[])
}

#[derive(Serialize, Debug, Default, Clone, PartialEq)]
pub struct ScanResult {
    pub user: String,
    pub apps: Vec<App>,
    /// What this scan could not see, in words.
    pub notes: Vec<String>,
}

#[derive(Serialize, Debug, Default, Clone, PartialEq)]
pub struct App {
    /// Stable across scans: the project directory, or `docker:<container>`.
    pub key: String,
    pub name: String,
    pub root: String,
    /// Deployed from this view, so it can be redeployed and rolled back.
    pub managed: bool,
    pub mongo: bool,
    pub express: bool,
    pub react: bool,
    pub parts: Vec<Part>,
    pub procs: Vec<Proc>,
    pub env_files: Vec<String>,
    pub domains: Vec<Domain>,
    pub git: Option<Git>,
    /// `running`, `partial`, `stopped` or `idle` (on disk, nothing runs it).
    pub status: String,
}

#[derive(Serialize, Debug, Default, Clone, PartialEq)]
pub struct Part {
    pub dir: String,
    pub name: String,
    /// `api`, `web` or `node`.
    pub role: String,
    pub framework: String,
    /// The `npm start` script exists.
    pub has_start: bool,
}

#[derive(Serialize, Debug, Default, Clone, PartialEq)]
pub struct Proc {
    /// `pm2`, `systemd`, `docker` or `process` (nothing supervises it).
    pub supervisor: String,
    pub name: String,
    pub status: String,
    pub online: bool,
    pub pid: Option<u32>,
    pub uptime_secs: Option<u64>,
    pub restarts: Option<u64>,
    pub cpu: Option<f64>,
    pub memory: Option<u64>,
    pub ports: Vec<u16>,
    pub cwd: String,
    /// Set when another account owns it, so control has to switch to them.
    pub user: String,
    pub env_keys: Vec<String>,
    pub compose_project: Option<String>,
    pub compose_files: Vec<String>,
    /// The script or command line, for adopting an unsupervised process.
    pub entry: String,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Domain {
    pub name: String,
    pub listen: u16,
}

#[derive(Serialize, Debug, Default, Clone, PartialEq)]
pub struct Git {
    pub branch: String,
    pub sha: String,
    pub remote: String,
    pub dirty: bool,
    /// Has workflows that may deploy it too.
    pub ci: bool,
}

const PART_DIRS: &[&str] = &[
    "client", "server", "frontend", "backend", "web", "api", "admin", "ui", "app-client", "app-server",
];

fn base_name(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or("")
}

fn parent(path: &str) -> &str {
    match path.trim_end_matches('/').rsplit_once('/') {
        Some(("", _)) | None => "/",
        Some((dir, _)) => dir,
    }
}

/// `/`, `/root`, `/home/x`: a git repo there is not an app.
fn is_home_like(dir: &str) -> bool {
    matches!(dir, "/" | "" | "/root" | "/home" | "/srv" | "/opt" | "/var" | "/var/www") || parent(dir) == "/home"
}

pub fn under(path: &str, root: &str) -> bool {
    path == root || path.strip_prefix(root).is_some_and(|r| r.starts_with('/'))
}

/// The project a `package.json` directory belongs to.
fn root_of(dir: &str, git_top: Option<&str>, pkg_dirs: &HashSet<&str>) -> String {
    if let Some(top) = git_top.filter(|t| !is_home_like(t)) {
        return top.to_string();
    }
    let up = parent(dir);
    if PART_DIRS.contains(&base_name(dir)) && !is_home_like(up) {
        return up.to_string();
    }
    if matches!(base_name(up), "apps" | "packages") && !is_home_like(parent(up)) {
        return parent(up).to_string();
    }
    if pkg_dirs.contains(up) && !is_home_like(up) {
        return up.to_string();
    }
    dir.to_string()
}

struct Pkg {
    part: Part,
    mongo: bool,
    express: bool,
    react: bool,
}

/// `None` when the package is not part of a web app.
fn read_package(dir: &str, json: &str) -> Option<Pkg> {
    let v: Value = serde_json::from_str(json.trim()).ok()?;
    let has = |name: &str| {
        ["dependencies", "devDependencies"]
            .iter()
            .any(|k| v.get(k).and_then(|d| d.get(name)).is_some())
    };
    let next = has("next");
    let server = [("@nestjs/core", "NestJS"), ("express", "Express"), ("fastify", "Fastify"), ("koa", "Koa")]
        .into_iter()
        .find(|(dep, _)| has(dep))
        .map(|(_, label)| label);
    let react = has("react") || next;
    let mongo = has("mongoose") || has("mongodb");
    if server.is_none() && !react && !mongo {
        return None;
    }
    let (role, framework) = if next {
        ("node", "Next.js".to_string())
    } else if let Some(s) = server {
        ("api", if react { format!("{s} + React") } else { s.to_string() })
    } else if react {
        let tool = if has("vite") { "Vite React" } else if has("react-scripts") { "Create React App" } else { "React" };
        ("web", tool.to_string())
    } else {
        ("node", "Node".to_string())
    };
    let name = v.get("name").and_then(Value::as_str).filter(|n| !n.is_empty()).unwrap_or(base_name(dir));
    Some(Pkg {
        part: Part {
            dir: dir.to_string(),
            name: name.to_string(),
            role: role.to_string(),
            framework,
            has_start: v.get("scripts").and_then(|s| s.get("start")).is_some(),
        },
        mongo,
        express: server.is_some(),
        react,
    })
}

/// Seconds since the Unix epoch of `2026-01-31T10:20:30(.frac)Z`, which is how
/// Docker writes times (always UTC).
fn rfc3339_secs(s: &str) -> Option<u64> {
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, sec) = (num(11..13)?, num(14..16)?, num(17..19)?);
    // Howard Hinnant's days-from-civil.
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + h * 3600 + mi * 60 + sec).ok()
}

/// Shell and login variables that say nothing about the app.
fn app_env_key(key: &str) -> bool {
    const NOISE: &[&str] = &[
        "PATH", "HOME", "USER", "LOGNAME", "SHELL", "TERM", "PWD", "OLDPWD", "SHLVL", "LANG", "LANGUAGE",
        "MAIL", "LS_COLORS", "HOSTNAME", "HOSTTYPE", "OSTYPE", "MACHTYPE", "INVOCATION_ID", "JOURNAL_STREAM",
        "SYSTEMD_EXEC_PID", "NODE_APP_INSTANCE", "MOTD_SHOWN", "NODE_VERSION", "YARN_VERSION",
    ];
    !key.starts_with('_')
        && !["XDG_", "SSH_", "LC_", "NVM_", "PM2_", "npm_", "DBUS_", "LESS"].iter().any(|p| key.starts_with(p))
        && !NOISE.contains(&key)
        && key.chars().next().is_some_and(|c| c.is_ascii_uppercase())
}

fn env_names<'a>(keys: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = keys.filter(|k| app_env_key(k)).map(str::to_string).collect();
    out.sort();
    out.dedup();
    out
}

/// `git remote get-url` may carry a token in the URL.
pub fn strip_credentials(url: &str) -> String {
    for scheme in ["https://", "http://"] {
        if let Some(rest) = url.strip_prefix(scheme) {
            let (host, path) = rest.split_once('/').map_or((rest, None), |(h, p)| (h, Some(p)));
            let host = host.rsplit('@').next().unwrap_or(host);
            return match path {
                Some(p) => format!("{scheme}{host}/{p}"),
                None => format!("{scheme}{host}"),
            };
        }
    }
    url.to_string()
}

struct Tree {
    parent: HashMap<u32, u32>,
    children: HashMap<u32, Vec<u32>>,
    ports: HashMap<u32, Vec<u16>>,
}

impl Tree {
    /// Ports of `pid` and everything it started.
    fn ports_under(&self, pid: u32) -> Vec<u16> {
        let mut out = Vec::new();
        let mut queue = vec![pid];
        let mut seen = HashSet::new();
        while let Some(p) = queue.pop() {
            if !seen.insert(p) {
                continue;
            }
            out.extend(self.ports.get(&p).into_iter().flatten().copied());
            queue.extend(self.children.get(&p).into_iter().flatten().copied());
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    fn has_ancestor_in(&self, pid: u32, set: &HashSet<u32>) -> bool {
        let mut p = pid;
        for _ in 0..64 {
            match self.parent.get(&p) {
                Some(&up) if up > 1 => {
                    if set.contains(&up) {
                        return true;
                    }
                    p = up;
                }
                _ => break,
            }
        }
        false
    }
}

fn parse_tree(tree: &str, ss: &str) -> Tree {
    let mut t = Tree { parent: HashMap::new(), children: HashMap::new(), ports: HashMap::new() };
    for line in tree.lines() {
        let mut it = line.split_whitespace().map(str::parse::<u32>);
        if let (Some(Ok(pid)), Some(Ok(ppid))) = (it.next(), it.next()) {
            t.parent.insert(pid, ppid);
            t.children.entry(ppid).or_default().push(pid);
        }
    }
    for line in ss.lines() {
        let Some(port) = line.split_whitespace().nth(3).and_then(|a| a.rsplit(':').next()?.parse::<u16>().ok()) else {
            continue;
        };
        for chunk in line.split("pid=").skip(1) {
            let digits: String = chunk.chars().take_while(char::is_ascii_digit).collect();
            if let Ok(pid) = digits.parse() {
                t.ports.entry(pid).or_default().push(port);
            }
        }
    }
    t
}

fn pm2_procs(owner: &str, me: &str, body: &str, now_ms: u64, tree: &Tree) -> Vec<Proc> {
    // PM2 may print notices around the JSON, which is one line.
    let Some(list) = body
        .lines()
        .rev()
        .map(str::trim)
        .filter(|l| l.starts_with('['))
        .find_map(|l| serde_json::from_str::<Vec<Value>>(l).ok())
    else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|p| {
            let env = p.get("pm2_env")?;
            let text = |k: &str| env.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            let status = text("status");
            let online = status == "online";
            let pid = p.get("pid").and_then(Value::as_u64).filter(|&n| n > 0).map(|n| n as u32);
            let since = env.get("pm_uptime").and_then(Value::as_u64);
            let keys = env.get("env").and_then(Value::as_object);
            Some(Proc {
                supervisor: "pm2".into(),
                name: p.get("name")?.as_str()?.to_string(),
                online,
                pid,
                uptime_secs: since.filter(|_| online).map(|s| now_ms.saturating_sub(s) / 1000),
                restarts: env.get("restart_time").and_then(Value::as_u64),
                cpu: p.pointer("/monit/cpu").and_then(Value::as_f64),
                memory: p.pointer("/monit/memory").and_then(Value::as_u64),
                ports: pid.map(|p| tree.ports_under(p)).unwrap_or_default(),
                cwd: text("pm_cwd"),
                user: if owner == me { String::new() } else { owner.to_string() },
                env_keys: keys.map(|m| env_names(m.keys().map(String::as_str))).unwrap_or_default(),
                entry: text("pm_exec_path"),
                status,
                ..Proc::default()
            })
        })
        .collect()
}

fn systemd_proc(body: &str, uptime_secs: f64, tree: &Tree) -> Option<Proc> {
    let kv = key_values(body);
    let get = |k: &str| kv.get(k).copied().unwrap_or("");
    let name = get("Id");
    if name.is_empty() {
        return None;
    }
    let online = get("ActiveState") == "active";
    let pid = get("MainPID").parse::<u32>().ok().filter(|&p| p > 0);
    let since = get("ActiveEnterTimestampMonotonic").parse::<u64>().ok().filter(|&t| t > 0);
    Some(Proc {
        supervisor: "systemd".into(),
        name: name.to_string(),
        status: get("ActiveState").to_string(),
        online,
        pid,
        uptime_secs: since.filter(|_| online).map(|t| (uptime_secs as u64).saturating_sub(t / 1_000_000)),
        restarts: get("NRestarts").parse().ok(),
        // `[not set]` and u64::MAX both mean "no accounting".
        memory: get("MemoryCurrent").parse::<u64>().ok().filter(|&m| m < u64::MAX),
        ports: pid.map(|p| tree.ports_under(p)).unwrap_or_default(),
        cwd: get("WorkingDirectory").trim_start_matches(['!', '-']).to_string(),
        entry: get("ExecStart").to_string(),
        ..Proc::default()
    })
}

struct Container {
    proc_: Proc,
    image: String,
    working_dir: String,
    host_pid: Option<u32>,
}

fn docker_containers(body: &str, now: u64) -> Vec<Container> {
    body.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
        .map(|c| {
            let text = |p: &str| c.pointer(p).and_then(Value::as_str).unwrap_or("").to_string();
            let label = |k: &str| {
                c.pointer("/Config/Labels")
                    .and_then(|l| l.get(k))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string()
            };
            let status = text("/State/Status");
            let online = status == "running";
            let mut ports: Vec<u16> = c
                .pointer("/NetworkSettings/Ports")
                .and_then(Value::as_object)
                .into_iter()
                .flat_map(|m| m.values())
                .filter_map(Value::as_array)
                .flatten()
                .filter_map(|b| b.get("HostPort")?.as_str()?.parse().ok())
                .collect();
            ports.sort_unstable();
            ports.dedup();
            let env_keys = c
                .pointer("/Config/Env")
                .and_then(Value::as_array)
                .map(|a| env_names(a.iter().filter_map(|e| e.as_str()?.split_once('=').map(|(k, _)| k))))
                .unwrap_or_default();
            let project = label("com.docker.compose.project");
            Container {
                image: text("/Config/Image"),
                working_dir: label("com.docker.compose.project.working_dir"),
                host_pid: c.pointer("/State/Pid").and_then(Value::as_u64).filter(|&p| p > 0).map(|p| p as u32),
                proc_: Proc {
                    supervisor: "docker".into(),
                    name: text("/Name").trim_start_matches('/').to_string(),
                    status,
                    online,
                    uptime_secs: rfc3339_secs(&text("/State/StartedAt"))
                        .filter(|_| online)
                        .map(|t| now.saturating_sub(t)),
                    restarts: c.get("RestartCount").and_then(Value::as_u64),
                    ports,
                    env_keys,
                    compose_project: Some(project).filter(|p| !p.is_empty()),
                    compose_files: label("com.docker.compose.project.config_files")
                        .split(',')
                        .filter(|f| !f.is_empty())
                        .map(str::to_string)
                        .collect(),
                    ..Proc::default()
                },
            }
        })
        .collect()
}

/// Node processes nothing supervises, one per tree.
fn loose_procs(body: &str, me: &str, supervised: &HashSet<u32>, tree: &Tree) -> Vec<Proc> {
    let rows: Vec<Vec<&str>> = body.lines().map(|l| l.splitn(6, '\t').collect()).filter(|c: &Vec<&str>| c.len() == 6).collect();
    let listed: HashSet<u32> = rows.iter().filter_map(|c| c[0].parse().ok()).collect();
    rows.iter()
        .filter_map(|c| {
            let pid: u32 = c[0].parse().ok()?;
            let args = c[5].trim();
            let tooling = ["vscode-server", "cursor-server", "God Daemon", "/pm2/", "tsserver", "eslint"];
            if supervised.contains(&pid)
                || tree.has_ancestor_in(pid, supervised)
                || tree.has_ancestor_in(pid, &listed)
                || tooling.iter().any(|t| args.contains(t))
            {
                return None;
            }
            Some(Proc {
                supervisor: "process".into(),
                name: format!("pid {pid}"),
                status: "running".into(),
                online: true,
                pid: Some(pid),
                uptime_secs: c[1].parse().ok(),
                memory: c[2].parse::<u64>().ok().map(|kb| kb * 1024),
                ports: tree.ports_under(pid),
                cwd: c[4].to_string(),
                user: if c[3] == me { String::new() } else { c[3].to_string() },
                entry: args.to_string(),
                ..Proc::default()
            })
        })
        .collect()
}

struct Vhost {
    file: String,
    domains: Vec<String>,
    listen: u16,
    proxy_ports: Vec<u16>,
    roots: Vec<String>,
}

/// Just enough of nginx's syntax: the directives of each `server { }` block.
fn parse_nginx(file: &str, text: &str) -> Vec<Vhost> {
    let clean: String = text.lines().map(|l| l.split('#').next().unwrap_or("")).collect::<Vec<_>>().join("\n");
    let mut out = Vec::new();
    let mut depth = 0u32;
    let mut server_at: Option<u32> = None;
    let mut vhost: Option<Vhost> = None;
    let mut stmt = String::new();
    for ch in clean.chars() {
        match ch {
            '{' => {
                depth += 1;
                if stmt.trim() == "server" {
                    server_at = Some(depth);
                    vhost = Some(Vhost {
                        file: file.to_string(),
                        domains: Vec::new(),
                        listen: 80,
                        proxy_ports: Vec::new(),
                        roots: Vec::new(),
                    });
                }
                stmt.clear();
            }
            '}' => {
                if server_at == Some(depth) {
                    out.extend(vhost.take());
                    server_at = None;
                }
                depth = depth.saturating_sub(1);
                stmt.clear();
            }
            ';' => {
                if let Some(v) = vhost.as_mut() {
                    let mut words = stmt.split_whitespace();
                    match words.next() {
                        Some("server_name") => {
                            v.domains.extend(words.filter(|w| *w != "_" && *w != "localhost").map(str::to_string))
                        }
                        Some("listen") => {
                            if let Some(p) = words.next().and_then(|w| w.rsplit(':').next()?.parse().ok()) {
                                // A certbot-style block has both; the TLS one says more.
                                if v.listen == 80 || p == 443 {
                                    v.listen = p;
                                }
                            }
                        }
                        Some("root") => v.roots.extend(words.next().map(str::to_string)),
                        Some("proxy_pass") => {
                            if let Some(url) = words.next() {
                                let host = url.split("//").nth(1).unwrap_or("").split('/').next().unwrap_or("");
                                if let Some((h, p)) = host.rsplit_once(':') {
                                    if matches!(h, "127.0.0.1" | "localhost" | "[::1]" | "0.0.0.0") {
                                        v.proxy_ports.extend(p.parse::<u16>().ok());
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
                stmt.clear();
            }
            _ => stmt.push(ch),
        }
    }
    out
}

fn app_for<'a>(apps: &'a mut BTreeMap<String, App>, key: &str) -> &'a mut App {
    apps.entry(key.to_string()).or_insert_with(|| App {
        key: key.to_string(),
        name: base_name(key).to_string(),
        root: key.to_string(),
        ..App::default()
    })
}

/// The longest known project directory that holds `cwd`.
fn owning_root(apps: &BTreeMap<String, App>, cwd: &str) -> Option<String> {
    if let Some(rest) = cwd.strip_prefix(APPS_DIR).and_then(|r| r.strip_prefix('/')) {
        let name = rest.split('/').next().unwrap_or("");
        return Some(format!("{APPS_DIR}/{name}"));
    }
    apps.keys().filter(|root| under(cwd, root)).max_by_key(|root| root.len()).cloned()
}

pub fn parse(output: &str) -> ScanResult {
    let all = sections(output);
    let body = |name: &str| all.iter().find(|(h, _)| *h == name).map(|(_, b)| b.as_str()).unwrap_or("");
    let prefixed = |prefix: &'static str| all.iter().filter_map(move |(h, b)| Some((h.strip_prefix(prefix)?, b.as_str())));

    let meta = key_values(body("meta"));
    let me = meta.get("user").copied().unwrap_or("").to_string();
    let now: u64 = meta.get("now").and_then(|v| v.parse().ok()).unwrap_or(0);
    let uptime: f64 = meta.get("uptime").and_then(|v| v.parse().ok()).unwrap_or(0.0);
    let tree = parse_tree(body("tree"), body("ports"));
    let mut notes = Vec::new();

    // ── projects on disk ──
    let infos: HashMap<&str, &str> = prefixed("info ").collect();
    let pkg_dirs: HashSet<&str> = prefixed("pkg ").map(|(d, _)| d).collect();
    let gits: HashMap<&str, &str> = prefixed("git ").collect();
    let mut apps: BTreeMap<String, App> = BTreeMap::new();
    for (dir, json) in prefixed("pkg ") {
        let Some(pkg) = read_package(dir, json) else { continue };
        let info = infos.get(dir).copied().unwrap_or("");
        let top = info.lines().find_map(|l| l.strip_prefix("git="));
        let root = root_of(dir, top, &pkg_dirs);
        let app = app_for(&mut apps, &root);
        app.mongo |= pkg.mongo;
        app.express |= pkg.express;
        app.react |= pkg.react;
        app.parts.push(pkg.part);
        app.env_files.extend(info.lines().filter_map(|l| l.strip_prefix("env=")).map(str::to_string));
        if app.git.is_none() {
            app.git = top.and_then(|t| gits.get(t)).map(|g| {
                let kv = key_values(g);
                let get = |k: &str| kv.get(k).copied().unwrap_or("").to_string();
                Git {
                    branch: get("branch"),
                    sha: get("sha"),
                    remote: strip_credentials(&get("remote")),
                    dirty: kv.contains_key("dirty"),
                    ci: kv.contains_key("ci"),
                }
            });
        }
    }

    // ── apps deployed from here ──
    for (name, json) in prefixed("manifest ") {
        let Ok(cfg) = serde_json::from_str::<DeployConfig>(json.trim()) else {
            notes.push(format!("The manifest of {name} could not be read"));
            continue;
        };
        let state = all
            .iter()
            .find(|(h, _)| h.strip_prefix("mstate ") == Some(name))
            .map(|(_, b)| b.as_str())
            .unwrap_or("");
        let kv = key_values(state);
        let app = app_for(&mut apps, &format!("{APPS_DIR}/{name}"));
        app.managed = true;
        app.name = name.to_string();
        app.express |= cfg.services.iter().any(|s| !s.is_static());
        app.react |= cfg.services.iter().any(|s| s.is_static());
        app.mongo |= cfg.mongo || kv.contains_key("mongo");
        app.env_files = state.lines().filter_map(|l| l.strip_prefix("env=")).map(str::to_string).collect();
        app.parts = cfg
            .services
            .iter()
            .map(|s| Part {
                dir: s.dir.clone(),
                name: s.name.clone(),
                role: if s.is_static() { "web" } else { "api" }.into(),
                framework: if s.is_static() { "Static build" } else { "Node service" }.into(),
                has_start: true,
            })
            .collect();
        app.git = Some(Git {
            branch: cfg.branch.clone(),
            sha: kv.get("sha").copied().unwrap_or("").to_string(),
            remote: cfg.repo.clone(),
            dirty: false,
            ci: false,
        });
        if !cfg.domain.is_empty() {
            app.domains.push(Domain { name: cfg.domain.clone(), listen: if cfg.ssl { 443 } else { cfg.listen } });
        }
    }

    // ── what runs them ──
    let mut procs: Vec<Proc> = Vec::new();
    for (owner, list) in prefixed("pm2 ") {
        procs.extend(pm2_procs(owner, &me, list, now * 1000, &tree));
    }
    for (owner, _) in prefixed("pm2other ") {
        notes.push(format!("{owner} also runs PM2: use \"All users\" to see it"));
    }
    procs.extend(all.iter().filter(|(h, _)| *h == "systemd").filter_map(|(_, b)| systemd_proc(b, uptime, &tree)));
    let containers = docker_containers(body("docker"), now);
    if all.iter().any(|(h, _)| *h == "dockerdenied") {
        notes.push("This account cannot reach Docker: use \"All users\" to include containers".into());
    }

    let mut supervised: HashSet<u32> = procs.iter().filter_map(|p| p.pid).collect();
    supervised.extend(containers.iter().filter_map(|c| c.host_pid));
    let loose = loose_procs(body("procs"), &me, &supervised, &tree);

    for p in procs {
        let managed_prefix = apps
            .values()
            .find(|a| a.managed && p.name.starts_with(&format!("{}-", a.name)) && under(&p.cwd, &a.root))
            .map(|a| a.root.clone());
        let root = managed_prefix.or_else(|| owning_root(&apps, &p.cwd)).unwrap_or_else(|| {
            if p.cwd.is_empty() || is_home_like(&p.cwd) { format!("{}:{}", p.supervisor, p.name) } else { p.cwd.clone() }
        });
        let app = app_for(&mut apps, &root);
        if app.root.contains(':') {
            app.name = p.name.clone();
        }
        app.procs.push(p);
    }
    for p in loose {
        // A stray `node` in no project is an editor or a one-off, not an app.
        if let Some(root) = owning_root(&apps, &p.cwd) {
            app_for(&mut apps, &root).procs.push(p);
        }
    }

    for c in containers {
        let by_dir = (!c.working_dir.is_empty()).then(|| owning_root(&apps, &c.working_dir)).flatten();
        let by_name = apps
            .values()
            .find(|a| a.managed && c.proc_.name == format!("servera-mongo-{}", a.name))
            .map(|a| a.root.clone());
        let is_mongo = c.image.split(':').next().is_some_and(|i| i.ends_with("mongo"));
        let root = match by_name.or(by_dir) {
            Some(root) => root,
            None if c.image.starts_with("node:") => {
                if c.working_dir.is_empty() { format!("docker:{}", c.proc_.name) } else { c.working_dir.clone() }
            }
            None => continue,
        };
        let app = app_for(&mut apps, &root);
        if root.starts_with("docker:") {
            app.name = c.proc_.name.clone();
        }
        app.mongo |= is_mongo;
        app.procs.push(c.proc_);
    }

    // ── domains ──
    let vhosts: Vec<Vhost> = prefixed("nginx ").flat_map(|(f, text)| parse_nginx(f, text)).collect();
    for app in apps.values_mut() {
        let ports: HashSet<u16> = app.procs.iter().flat_map(|p| p.ports.iter().copied()).collect();
        for v in &vhosts {
            let mine = v.proxy_ports.iter().any(|p| ports.contains(p))
                || v.roots.iter().any(|r| under(r, &app.root))
                || (app.managed && base_name(&v.file) == format!("servera-{}", app.name));
            if !mine {
                continue;
            }
            for name in &v.domains {
                if !app.domains.iter().any(|d| &d.name == name) {
                    app.domains.push(Domain { name: name.clone(), listen: v.listen });
                }
            }
        }
    }

    let apps = apps
        .into_values()
        .map(|mut a| {
            let online = a.procs.iter().filter(|p| p.online).count();
            a.status = match (online, a.procs.len()) {
                (_, 0) if a.managed => "stopped",
                (_, 0) => "idle",
                (0, _) => "stopped",
                (n, total) if n == total => "running",
                _ => "partial",
            }
            .to_string();
            a.env_files.sort();
            a.env_files.dedup();
            a.parts.sort_by(|x, y| x.dir.cmp(&y.dir));
            a
        })
        .collect();

    ScanResult { user: me, apps, notes }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCAN: &str = r#"
##SERVERA:meta
user=deploy
uptime=5000.50
now=1800000000
##SERVERA:tree
  100     1
  200   100
  201   200
  300     1
  301   300
##SERVERA:ports
LISTEN 0 511 *:5000 *:* users:(("node",pid=201,fd=20))
LISTEN 0 511 127.0.0.1:7000 0.0.0.0:* users:(("node",pid=301,fd=20))
##SERVERA:pm2 deploy
[PM2] notice
[{"name":"shop-api","pid":200,"monit":{"memory":1048576,"cpu":1.5},"pm2_env":{"status":"online","pm_uptime":1799999900000,"restart_time":3,"pm_cwd":"/home/deploy/shop/server","pm_exec_path":"/usr/bin/npm","env":{"MONGO_URI":"mongodb://secret","PATH":"/usr/bin","HOME":"/home/deploy","PORT":"5000"}}}]
##SERVERA:procs
201	100	2048	deploy	/home/deploy/shop/server	node index.js
300	60	4096	deploy	/home/deploy/loose	npm start
301	59	4096	deploy	/home/deploy/loose	node app.js
999	5	100	deploy	/home/deploy	node repl
##SERVERA:pkg /home/deploy/shop/client
{"name":"client","dependencies":{"react":"18"},"devDependencies":{"vite":"5"}}
##SERVERA:info /home/deploy/shop/client
env=/home/deploy/shop/client/.env
##SERVERA:pkg /home/deploy/shop/server
{"name":"server","scripts":{"start":"node index.js"},"dependencies":{"express":"4","mongoose":"8"}}
##SERVERA:info /home/deploy/shop/server
env=/home/deploy/shop/server/.env
##SERVERA:pkg /home/deploy/loose
{"name":"loose","dependencies":{"express":"4"}}
##SERVERA:info /home/deploy/loose
##SERVERA:pkg /home/deploy/lib
{"name":"lib","dependencies":{"lodash":"4"}}
##SERVERA:info /home/deploy/lib
##SERVERA:nginx /etc/nginx/sites-enabled/shop
server {
    listen 80; # plain
    server_name shop.example.com _;
    location /api/ { proxy_pass http://127.0.0.1:5000; }
}
"#;

    #[test]
    fn a_split_mern_app_is_one_app_with_its_process_and_domain() {
        let scan = parse(SCAN);
        assert_eq!(scan.user, "deploy");
        let names: Vec<&str> = scan.apps.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, vec!["loose", "shop"]);

        let shop = &scan.apps[1];
        assert!(shop.mongo && shop.express && shop.react);
        assert_eq!(shop.parts.len(), 2);
        assert_eq!(shop.status, "running");
        assert_eq!(shop.domains, vec![Domain { name: "shop.example.com".into(), listen: 80 }]);
        assert_eq!(shop.env_files.len(), 2);
        // The node child of the PM2 process is not listed a second time.
        assert_eq!(shop.procs.len(), 1);
        let p = &shop.procs[0];
        assert_eq!((p.supervisor.as_str(), p.uptime_secs, p.restarts), ("pm2", Some(100), Some(3)));
        assert_eq!(p.ports, vec![5000]);
        // Names only, and none of the shell's.
        assert_eq!(p.env_keys, vec!["MONGO_URI".to_string(), "PORT".to_string()]);
        assert!(!serde_json::to_string(&scan).unwrap().contains("secret"));
    }

    #[test]
    fn an_unsupervised_tree_is_one_process() {
        let scan = parse(SCAN);
        let loose = &scan.apps[0];
        assert_eq!(loose.procs.len(), 1);
        assert_eq!(loose.procs[0].supervisor, "process");
        assert_eq!(loose.procs[0].pid, Some(300));
        assert_eq!(loose.procs[0].ports, vec![7000]);
    }

    #[test]
    fn systemd_units_and_compose_containers_join_their_project() {
        let out = r#"
##SERVERA:meta
user=deploy
uptime=1000
now=1800000000
##SERVERA:systemd
Id=shop.service
WorkingDirectory=/opt/shop/server
ActiveState=active
MainPID=10
ActiveEnterTimestampMonotonic=400000000
NRestarts=2
MemoryCurrent=[not set]
##SERVERA:docker
{"Name":"/shop-mongo-1","State":{"Status":"running","StartedAt":"2027-01-15T07:59:00Z"},"Config":{"Image":"mongo:7","Env":["MONGO_INITDB_ROOT_PASSWORD=secret"],"Labels":{"com.docker.compose.project":"shop","com.docker.compose.project.working_dir":"/opt/shop","com.docker.compose.project.config_files":"/opt/shop/compose.yml"}},"NetworkSettings":{"Ports":{"27017/tcp":[{"HostIp":"127.0.0.1","HostPort":"27017"}]}}}
{"Name":"/someone-elses-db","State":{"Status":"running"},"Config":{"Image":"mongo:7","Labels":{}}}
##SERVERA:pkg /opt/shop/server
{"name":"server","dependencies":{"express":"4"}}
##SERVERA:info /opt/shop/server
"#;
        let scan = parse(out);
        assert_eq!(scan.apps.len(), 1, "{:#?}", scan.apps);
        let shop = &scan.apps[0];
        assert!(shop.mongo);
        assert_eq!(shop.status, "running");
        let unit = &shop.procs[0];
        assert_eq!((unit.supervisor.as_str(), unit.uptime_secs, unit.restarts, unit.memory), ("systemd", Some(600), Some(2), None));
        let db = &shop.procs[1];
        assert_eq!((db.supervisor.as_str(), db.compose_project.as_deref(), db.ports.clone()), ("docker", Some("shop"), vec![27017]));
        assert_eq!(db.compose_files, vec!["/opt/shop/compose.yml".to_string()]);
        assert!(!serde_json::to_string(&scan).unwrap().contains("secret"));
    }

    #[test]
    fn docker_times_and_token_urls_are_read() {
        assert_eq!(rfc3339_secs("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(rfc3339_secs("2024-03-01T12:00:00.5Z"), Some(1_709_294_400));
        assert_eq!(strip_credentials("https://x:tok@github.com/a/b.git"), "https://github.com/a/b.git");
        assert_eq!(strip_credentials("git@github.com:a/b.git"), "git@github.com:a/b.git");
    }
}
