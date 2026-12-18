//! An app's configuration (its manifest on the server) and the files generated
//! from it: `deploy.sh`, the PM2 ecosystem and the nginx site.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{app_dir, check_branch, check_domain, check_repo, check_subdir};
use crate::ssh_client::shell_escape;

#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ServiceKind {
    /// A long-running process under PM2.
    #[default]
    Node,
    /// A built directory nginx serves.
    Static,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
pub struct Service {
    /// `api`, `web`...: the PM2 process is `<app>-<name>`.
    pub name: String,
    /// Inside the repository; empty for its root.
    #[serde(default)]
    pub dir: String,
    #[serde(default)]
    pub kind: ServiceKind,
    #[serde(default)]
    pub install: String,
    #[serde(default)]
    pub build: String,
    /// Node only.
    #[serde(default)]
    pub start: String,
    /// Static only: the build's output directory, relative to `dir`.
    #[serde(default)]
    pub output: String,
    /// Node only; 0 for a worker that listens on nothing.
    #[serde(default)]
    pub port: u16,
}

impl Service {
    pub fn is_static(&self) -> bool {
        self.kind == ServiceKind::Static
    }

    fn output_dir(&self) -> String {
        match (self.dir.is_empty(), self.output.is_empty()) {
            (true, true) => ".".to_string(),
            (true, false) => self.output.clone(),
            (false, true) => self.dir.clone(),
            (false, false) => format!("{}/{}", self.dir, self.output),
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
pub struct DeployConfig {
    pub name: String,
    pub repo: String,
    pub branch: String,
    pub services: Vec<Service>,
    #[serde(default)]
    pub domain: String,
    /// The port nginx serves the app on when there is no TLS.
    #[serde(default)]
    pub listen: u16,
    /// Requested with every health check.
    #[serde(default)]
    pub health_path: String,
    #[serde(default)]
    pub ssl: bool,
    /// A MongoDB container was made for it.
    #[serde(default)]
    pub mongo: bool,
    /// 0 = only deploy when asked.
    #[serde(default)]
    pub autodeploy_minutes: u32,
}

impl DeployConfig {
    pub fn validate(&self) -> Result<(), String> {
        app_dir(&self.name)?;
        check_repo(&self.repo)?;
        check_branch(&self.branch)?;
        if self.services.is_empty() {
            return Err("An app needs at least one service".into());
        }
        let mut names = HashSet::new();
        let mut ports = HashSet::new();
        for s in &self.services {
            super::check_app_name(&s.name)?;
            if !names.insert(s.name.as_str()) {
                return Err(format!("Two services are called {}", s.name));
            }
            check_subdir(&s.dir)?;
            check_subdir(&s.output)?;
            for cmd in [&s.install, &s.build, &s.start] {
                if cmd.chars().any(|c| c == '\n' || c == '\r' || c == '\0') {
                    return Err(format!("The commands of {} must each be one line", s.name));
                }
            }
            if !s.is_static() {
                if s.start.trim().is_empty() {
                    return Err(format!("{} needs a start command", s.name));
                }
                if s.port != 0 {
                    if s.port < 1024 {
                        return Err(format!("{}: use a port of 1024 or above", s.name));
                    }
                    if !ports.insert(s.port) {
                        return Err(format!("Two services use port {}", s.port));
                    }
                }
            }
        }
        if self.services.iter().filter(|s| s.is_static()).count() > 1 {
            return Err("Only one static site per app: deploy the second one as its own app".into());
        }
        if !self.domain.is_empty() {
            check_domain(&self.domain)?;
        }
        if self.ssl && self.domain.is_empty() {
            return Err("TLS needs a domain".into());
        }
        if self.needs_nginx() && self.domain.is_empty() {
            if self.listen < 80 {
                return Err("Choose a port for nginx to serve the app on".into());
            }
            if ports.contains(&self.listen) {
                return Err(format!("Port {} is taken by a service of this app", self.listen));
            }
        }
        if !self.health_path.is_empty()
            && !(self.health_path.starts_with('/')
                && self.health_path.chars().all(|c| c.is_ascii_alphanumeric() || "/._-?=&".contains(c)))
        {
            return Err("The health check path must start with / and hold no spaces".into());
        }
        Ok(())
    }

    pub fn pm2_name(&self, service: &str) -> String {
        format!("{}-{service}", self.name)
    }

    pub fn node_services(&self) -> impl Iterator<Item = &Service> {
        self.services.iter().filter(|s| !s.is_static())
    }

    pub fn needs_nginx(&self) -> bool {
        !self.domain.is_empty() || self.services.iter().any(Service::is_static)
    }
}

/// `deploy.sh`: the settings and per-service functions, then `scripts/deploy.sh`.
pub fn deploy_script(cfg: &DeployConfig) -> Result<String, String> {
    cfg.validate()?;
    let app = app_dir(&cfg.name)?;
    let q = |s: &str| shell_escape(s);
    let dir = |s: &Service| q(if s.dir.is_empty() { "." } else { &s.dir });
    let health_path = if cfg.health_path.is_empty() { "/" } else { &cfg.health_path };

    let mut link = String::new();
    let mut build = String::new();
    let mut health = String::new();
    let mut free = String::new();
    let mut logs = String::new();
    for s in &cfg.services {
        link.push_str(&format!("  link_one \"$APP/shared/{}.env\" {}\n", s.name, dir(s)));
        for (what, cmd) in [("install", &s.install), ("build", &s.build)] {
            if !cmd.trim().is_empty() {
                let label = q(&format!("{}: {what}", s.name));
                build.push_str(&format!(
                    "  step {label}\n  run_in {} {} || {{ rm -rf \"$REL\"; fail {label}; }}\n",
                    dir(s),
                    q(cmd)
                ));
            }
        }
        if s.is_static() {
            health.push_str(&format!("  check_static {} {} || return 1\n", q(&s.output_dir()), q(&s.name)));
        } else {
            let pm2 = q(&cfg.pm2_name(&s.name));
            if s.port != 0 {
                health.push_str(&format!("  check_port {} {} {} || return 1\n", s.port, q(health_path), q(&s.name)));
                free.push_str(&format!("  port_free {} || return 1\n", s.port));
            } else {
                health.push_str(&format!(
                    "  sleep 5; pm2 jlist 9>&- | grep -q '\"status\":\"online\"' || {{ echo {pm2} is not running; return 1; }}\n"
                ));
            }
            logs.push_str(&format!("  pm2 logs {pm2} --nostream --raw --lines 40 9>&- 2>&1\n"));
        }
    }

    let has_node = cfg.node_services().next().is_some();
    let (start, stop, save) = if has_node {
        let names: String = cfg.node_services().map(|s| format!("  pm2 delete {} 9>&- >/dev/null 2>&1\n", q(&cfg.pm2_name(&s.name)))).collect();
        (
            // Without the deploy's own variables, which PM2 would hand to the app.
            "  env -u GIT_SSH_COMMAND -u GIT_TERMINAL_PROMPT pm2 startOrReload \"$APP/ecosystem.config.js\" --update-env 9>&-\n".to_string(),
            names,
            "  pm2 save --force 9>&- >/dev/null\n".to_string(),
        )
    } else {
        ("  :\n".into(), "  :\n".into(), "  :\n".into())
    };
    let or_noop = |s: String| if s.is_empty() { "  :\n".to_string() } else { s };

    let header = format!(
        "#!/usr/bin/env bash\n# Written by Servera for {name}. The next deploy from the app overwrites it.\n\
APP={app}\nREPO={repo}\nBRANCH={branch}\n\
link_env() {{\n{link}}}\n\
build_all() {{\n{build}}}\n\
start_services() {{\n{start}}}\n\
stop_services() {{\n{stop}}}\n\
pm2_save() {{\n{save}}}\n\
show_logs() {{\n{logs}}}\n\
health() {{\n{health}  return 0\n}}\n\
ports_free() {{\n{free}  return 0\n}}\n",
        name = cfg.name,
        app = q(&app),
        repo = q(&cfg.repo),
        branch = q(&cfg.branch),
        link = or_noop(link),
        build = or_noop(build),
        logs = or_noop(logs),
    );
    Ok(header + &include_str!("scripts/deploy.sh").replace('\r', ""))
}

/// The PM2 ecosystem. It reads each service's env file itself, so the variables
/// apply whether or not the app loads a `.env`.
pub fn ecosystem(cfg: &DeployConfig) -> Result<String, String> {
    let app = app_dir(&cfg.name)?;
    let apps: Vec<String> = cfg
        .node_services()
        .map(|s| {
            let cwd = if s.dir.is_empty() { format!("{app}/current") } else { format!("{app}/current/{}", s.dir) };
            let mut fixed = serde_json::Map::new();
            fixed.insert("NODE_ENV".into(), json!("production"));
            let mut port = serde_json::Map::new();
            if s.port != 0 {
                port.insert("PORT".into(), json!(s.port.to_string()));
            }
            format!(
                "  {{\n    name: {name},\n    cwd: {cwd},\n    script: '/bin/bash',\n    args: ['-c', {start}],\n    interpreter: 'none',\n    max_restarts: 10,\n    env: Object.assign({fixed}, env({env_file}), {port}),\n  }}",
                name = json!(cfg.pm2_name(&s.name)),
                cwd = json!(cwd),
                start = json!(s.start),
                fixed = serde_json::Value::Object(fixed),
                env_file = json!(format!("{app}/shared/{}.env", s.name)),
                port = serde_json::Value::Object(port),
            )
        })
        .collect();
    Ok(format!(
        r#"// Written by Servera. The next deploy from the app overwrites it.
const fs = require('fs');
function value(v) {{
  v = v.trim();
  if (v.length > 1 && v[0] === '"' && v.endsWith('"')) return v.slice(1, -1).replace(/\\n/g, '\n');
  if (v.length > 1 && v[0] === "'" && v.endsWith("'")) return v.slice(1, -1);
  return v.replace(/\s+#.*$/, '');
}}
function env(file) {{
  let text = '';
  try {{ text = fs.readFileSync(file, 'utf8'); }} catch (e) {{ return {{}}; }}
  const out = {{}};
  for (const line of text.split(/\r?\n/)) {{
    const m = line.match(/^\s*(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*=(.*)$/);
    if (m) out[m[1]] = value(m[2]);
  }}
  return out;
}}
module.exports = {{ apps: [
{}
] }};
"#,
        apps.join(",\n")
    ))
}

/// The nginx site. `None` for an app nginx has nothing to do for.
pub fn nginx_conf(cfg: &DeployConfig) -> Result<Option<String>, String> {
    cfg.validate()?;
    if !cfg.needs_nginx() {
        return Ok(None);
    }
    let app = app_dir(&cfg.name)?;
    let api = cfg.node_services().find(|s| s.port != 0);
    let site = cfg.services.iter().find(|s| s.is_static());
    let proxy = |location: &str, port: u16| {
        format!(
            "    location {location} {{\n        proxy_pass http://127.0.0.1:{port};\n        proxy_http_version 1.1;\n        proxy_set_header Host $host;\n        proxy_set_header X-Real-IP $remote_addr;\n        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;\n        proxy_set_header X-Forwarded-Proto $scheme;\n        proxy_set_header Upgrade $http_upgrade;\n        proxy_set_header Connection \"upgrade\";\n    }}\n"
        )
    };
    let mut body = String::from("    client_max_body_size 25m;\n");
    match (site, api) {
        (Some(site), api) => {
            body.push_str(&format!("    root {app}/current/{};\n    index index.html;\n", site.output_dir()));
            if let Some(api) = api {
                body.push_str(&proxy("/api/", api.port));
                body.push_str(&proxy("/socket.io/", api.port));
            }
            body.push_str("    location / {\n        try_files $uri $uri/ /index.html;\n    }\n");
        }
        (None, Some(api)) => body.push_str(&proxy("/", api.port)),
        (None, None) => return Ok(None),
    }
    let server_name = if cfg.domain.is_empty() { "_" } else { &cfg.domain };
    let head = format!("# Written by Servera for {}. Publishing again overwrites it.\n", cfg.name);
    let conf = if cfg.ssl {
        let live = format!("/etc/letsencrypt/live/{}", cfg.domain);
        format!(
            "{head}server {{\n    listen 80;\n    server_name {server_name};\n    return 301 https://$host$request_uri;\n}}\nserver {{\n    listen 443 ssl;\n    server_name {server_name};\n    ssl_certificate {live}/fullchain.pem;\n    ssl_certificate_key {live}/privkey.pem;\n{body}}}\n"
        )
    } else {
        let listen = if cfg.domain.is_empty() { cfg.listen } else { 80 };
        format!("{head}server {{\n    listen {listen};\n    server_name {server_name};\n{body}}}\n")
    };
    Ok(Some(conf))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn mern() -> DeployConfig {
        DeployConfig {
            name: "shop".into(),
            repo: "https://github.com/acme/shop.git".into(),
            branch: "main".into(),
            services: vec![
                Service {
                    name: "api".into(),
                    dir: "server".into(),
                    install: "npm ci".into(),
                    start: "npm start".into(),
                    port: 5000,
                    ..Service::default()
                },
                Service {
                    name: "web".into(),
                    dir: "client".into(),
                    kind: ServiceKind::Static,
                    install: "npm ci".into(),
                    build: "npm run build".into(),
                    output: "dist".into(),
                    ..Service::default()
                },
            ],
            listen: 8080,
            ..DeployConfig::default()
        }
    }

    #[test]
    fn bad_configs_are_refused() {
        assert!(mern().validate().is_ok());
        let broken = |f: fn(&mut DeployConfig)| {
            let mut c = mern();
            f(&mut c);
            assert!(c.validate().is_err(), "{c:?}");
        };
        broken(|c| c.services.clear());
        broken(|c| c.services[0].port = 80);
        broken(|c| c.services[1].name = "api".into());
        broken(|c| c.services[0].start = String::new());
        broken(|c| c.services[0].install = "a\nb".into());
        broken(|c| c.listen = 5000);
        broken(|c| c.ssl = true);
        broken(|c| c.domain = "x.com; rm -rf /".into());
    }

    #[test]
    fn the_script_keeps_user_commands_quoted() {
        let mut c = mern();
        c.services[0].install = "echo 'hi'; npm ci".into();
        let script = deploy_script(&c).unwrap();
        assert!(script.contains("run_in 'server' 'echo '\\''hi'\\''; npm ci'"), "{script}");
        assert!(script.contains("check_port 5000 '/' 'api'"));
        assert!(script.contains("check_static 'client/dist' 'web'"));
        assert!(script.contains("port_free 5000"));
        assert!(!script.contains('\r'));
    }

    #[test]
    fn nginx_serves_the_build_and_proxies_the_api() {
        let conf = nginx_conf(&mern()).unwrap().unwrap();
        assert!(conf.contains("listen 8080;"));
        assert!(conf.contains("root /srv/servera/apps/shop/current/client/dist;"));
        assert!(conf.contains("location /api/ {"));
        assert!(conf.contains("try_files $uri $uri/ /index.html;"));
        let mut tls = mern();
        tls.domain = "shop.example.com".into();
        tls.ssl = true;
        let conf = nginx_conf(&tls).unwrap().unwrap();
        assert!(conf.contains("listen 443 ssl;") && conf.contains("return 301 https://"));
        // An API alone, with no domain, needs no nginx.
        let mut api = mern();
        api.services.pop();
        assert_eq!(nginx_conf(&api).unwrap(), None);
    }

    #[test]
    fn the_ecosystem_names_each_node_service() {
        let js = ecosystem(&mern()).unwrap();
        assert!(js.contains("name: \"shop-api\""));
        assert!(js.contains("cwd: \"/srv/servera/apps/shop/current/server\""));
        assert!(js.contains(r#"{"PORT":"5000"}"#));
        assert!(!js.contains("shop-web"));
    }
}
