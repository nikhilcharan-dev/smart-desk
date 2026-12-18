//! Reads a repository before its first deploy and proposes how to build and run
//! it. Everything proposed is editable in the wizard.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::Value;

use super::pipeline::{Service, ServiceKind};
use super::{app_dir, bash_cmd, check_branch, check_repo, sections, NVM};

pub fn analyze_cmd(app: &str, repo: &str, branch: &str) -> Result<String, String> {
    check_repo(repo)?;
    check_branch(branch)?;
    let key = format!("{}/keys/deploy", app_dir(app)?);
    let script = format!("{NVM}{}", include_str!("scripts/analyze.sh"));
    Ok(bash_cmd(&script, &[repo, branch, &key]))
}

#[derive(Serialize, Debug, Clone, Default, PartialEq)]
pub struct EnvKey {
    pub key: String,
    /// From the repository's `.env.example`, when it has one.
    pub example: String,
}

#[derive(Serialize, Debug, Clone, Default, PartialEq)]
pub struct Proposed {
    pub service: Service,
    pub framework: String,
    pub env: Vec<EnvKey>,
}

#[derive(Serialize, Debug, Clone, Default, PartialEq)]
pub struct Analysis {
    pub services: Vec<Proposed>,
    pub commit: String,
    pub notes: Vec<String>,
}

struct Pkg<'a> {
    dir: &'a str,
    json: Value,
}

impl Pkg<'_> {
    fn has(&self, dep: &str) -> bool {
        ["dependencies", "devDependencies"].iter().any(|k| self.json.get(k).and_then(|d| d.get(dep)).is_some())
    }

    fn script(&self, name: &str) -> bool {
        self.json.get("scripts").and_then(|s| s.get(name)).is_some()
    }

    fn server(&self) -> Option<&'static str> {
        [("@nestjs/core", "NestJS"), ("express", "Express"), ("fastify", "Fastify"), ("koa", "Koa")]
            .into_iter()
            .find(|(d, _)| self.has(d))
            .map(|(_, l)| l)
    }
}

fn package_manager(lock: &BTreeSet<&str>) -> (&'static str, &'static str) {
    if lock.contains("pnpm-lock.yaml") {
        ("pnpm", "pnpm install --frozen-lockfile")
    } else if lock.contains("yarn.lock") {
        ("yarn", "yarn install --frozen-lockfile")
    } else if lock.contains("package-lock.json") {
        ("npm", "npm ci")
    } else {
        ("npm", "npm install")
    }
}

/// The names nobody has to set: the deploy supplies them, or the tool does.
fn supplied(key: &str, is_static: bool) -> bool {
    matches!(key, "NODE_ENV" | "MODE" | "DEV" | "PROD" | "SSR" | "BASE_URL" | "CI" | "PUBLIC_URL") || (!is_static && key == "PORT")
}

fn in_dir<'a>(file: &str, dirs: &[&'a str]) -> Option<&'a str> {
    dirs.iter()
        .copied()
        .filter(|d| d.is_empty() || file.strip_prefix(d).is_some_and(|r| r.starts_with('/')))
        .max_by_key(|d| d.len())
}

pub fn parse(output: &str) -> Analysis {
    let all = sections(output);
    let find = |name: String| all.iter().find(|(h, _)| *h == name).map(|(_, b)| b.as_str()).unwrap_or("");
    let pkgs: Vec<Pkg> = all
        .iter()
        .filter_map(|(h, b)| {
            let dir = if *h == "pkg" { "" } else { h.strip_prefix("pkg ")? };
            Some(Pkg { dir, json: serde_json::from_str(b.trim()).ok()? })
        })
        .collect();
    let info = |dir: &str| find(if dir.is_empty() { "info".into() } else { format!("info {dir}") });

    let relevant: Vec<&Pkg> = pkgs
        .iter()
        .filter(|p| p.server().is_some() || p.has("react") || p.has("next"))
        .collect();
    // A repository with one plain Node program is still deployable.
    let chosen: Vec<&Pkg> = if relevant.is_empty() {
        pkgs.iter().filter(|p| p.script("start")).take(1).collect()
    } else {
        relevant
    };

    let root_lock: BTreeSet<&str> = info("").lines().filter_map(|l| l.strip_prefix("lock=")).collect();
    let mut analysis = Analysis { commit: find("head".into()).trim().to_string(), ..Analysis::default() };
    let mut used: BTreeSet<String> = BTreeSet::new();
    let mut api_ports = 5000u16;
    let dirs: Vec<&str> = chosen.iter().map(|p| p.dir).collect();

    // Env references, to the deepest service holding the file.
    let mut refs: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for line in find("refs".into()).lines() {
        let Some((file, found)) = line.rsplit_once(':') else { continue };
        let file = file.trim_start_matches("./");
        let Some(key) = found.rsplit('.').next() else { continue };
        if let Some(d) = in_dir(file, &dirs) {
            refs.entry(d).or_default().insert(key.to_string());
        }
    }

    for p in &chosen {
        let server = p.server();
        let next = p.has("next");
        let is_static = !next && server.is_none() && p.has("react");
        let locks: BTreeSet<&str> = info(p.dir).lines().filter_map(|l| l.strip_prefix("lock=")).collect();
        let (pm, install) = package_manager(if locks.is_empty() { &root_lock } else { &locks });
        let build = if p.script("build") { format!("{pm} run build") } else { String::new() };

        let mut examples: BTreeMap<String, String> = BTreeMap::new();
        for line in info(p.dir).lines().filter_map(|l| l.strip_prefix("example=")) {
            if let Some((k, v)) = line.split_once('=') {
                examples.insert(k.trim().to_string(), v.trim().to_string());
            }
        }
        let wanted_port = examples.get("PORT").and_then(|v| v.parse::<u16>().ok()).filter(|&v| v >= 1024);

        let base = if is_static { "web" } else if next { "app" } else { "api" };
        let mut name = base.to_string();
        let mut n = 2;
        while !used.insert(name.clone()) {
            name = format!("{base}-{n}");
            n += 1;
        }

        let mut service = Service { name, dir: p.dir.to_string(), install: install.to_string(), build, ..Service::default() };
        let framework = if is_static {
            let vite = p.has("vite");
            service.kind = ServiceKind::Static;
            service.output = if !vite && p.has("react-scripts") { "build" } else { "dist" }.to_string();
            if vite { "Vite React" } else { "React" }.to_string()
        } else {
            service.start = if p.script("start") {
                format!("{pm} start")
            } else {
                let main = p.json.get("main").and_then(Value::as_str).unwrap_or("index.js");
                if main.chars().all(|c| c.is_ascii_alphanumeric() || "._/-".contains(c)) {
                    format!("node {main}")
                } else {
                    "node index.js".to_string()
                }
            };
            service.port = wanted_port.unwrap_or_else(|| {
                if next {
                    3000
                } else {
                    let port = api_ports;
                    api_ports += 1;
                    port
                }
            });
            if next { "Next.js".to_string() } else { server.unwrap_or("Node").to_string() }
        };

        let mut keys: BTreeSet<String> = examples.keys().cloned().collect();
        keys.extend(refs.remove(p.dir).unwrap_or_default());
        let env = keys
            .into_iter()
            .filter(|k| !supplied(k, is_static))
            .map(|key| EnvKey { example: examples.get(&key).cloned().unwrap_or_default(), key })
            .collect();
        if pm != "npm" {
            analysis.notes.push(format!("{} uses {pm}: it must be installed on the server", service.name));
        }
        analysis.services.push(Proposed { service, framework, env });
    }

    if analysis.services.is_empty() {
        analysis.notes.push("No package.json with a server or a React app was found (searched three levels deep)".into());
    }
    // APIs first: the site usually needs them up.
    analysis.services.sort_by_key(|s| s.service.is_static());
    analysis
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUT: &str = r#"
##SERVERA:pkg
{"name":"shop","scripts":{"dev":"concurrently x"},"devDependencies":{"concurrently":"9"}}
##SERVERA:info
##SERVERA:pkg client
{"name":"client","scripts":{"build":"vite build"},"dependencies":{"react":"19"},"devDependencies":{"vite":"6"}}
##SERVERA:info client
lock=package-lock.json
##SERVERA:pkg server
{"name":"server","main":"src/index.js","dependencies":{"express":"5","mongoose":"9"}}
##SERVERA:info server
example=MONGO_URI=mongodb://localhost/shop
example=PORT=5055
##SERVERA:refs
./client/src/api.js:import.meta.env.VITE_API_URL
./client/src/api.js:import.meta.env.MODE
./server/src/index.js:process.env.JWT_SECRET
./server/src/index.js:process.env.PORT
./server/src/index.js:process.env.NODE_ENV
##SERVERA:head
abc1234 first
"#;

    #[test]
    fn a_client_and_server_repo_becomes_two_services() {
        let a = parse(OUT);
        assert_eq!(a.commit, "abc1234 first");
        assert_eq!(a.services.len(), 2);
        let api = &a.services[0];
        assert_eq!((api.service.name.as_str(), api.service.dir.as_str(), api.service.port), ("api", "server", 5055));
        assert_eq!(api.service.start, "node src/index.js");
        assert_eq!(api.service.install, "npm install");
        let keys: Vec<&str> = api.env.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(keys, vec!["JWT_SECRET", "MONGO_URI"]);
        let web = &a.services[1];
        assert_eq!((web.service.kind, web.service.output.as_str()), (ServiceKind::Static, "dist"));
        assert_eq!((web.service.install.as_str(), web.service.build.as_str()), ("npm ci", "npm run build"));
        assert_eq!(web.env, vec![EnvKey { key: "VITE_API_URL".into(), example: String::new() }]);
    }

    #[test]
    fn unsafe_input_never_reaches_the_shell() {
        assert!(analyze_cmd("shop", "--upload-pack=id", "main").is_err());
        assert!(analyze_cmd("shop", "/srv/git/x.git", "-x").is_err());
        assert!(analyze_cmd("../x", "/srv/git/x.git", "main").is_err());
    }
}
