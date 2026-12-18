//! What a deploy needs from the server itself: the tools, the app's folders and
//! key, nginx, TLS, MongoDB, the auto-deploy timer, and taking an app away.
//!
//! The scripts that need root print [`DONE`] as their last line: a command run
//! through sudo reports its output even when it failed part-way.

use std::collections::BTreeMap;

use serde::Serialize;

use super::control::check_user;
use super::{app_dir, bash_cmd, check_domain, sections, APPS_DIR, NVM};
use crate::ssh_client::shell_escape;

pub const DONE: &str = "SERVERA_OK";

/// `Ok` only when a root script reached its end; otherwise the tail of what it
/// said.
pub fn finished(output: &str) -> Result<(), String> {
    if output.lines().any(|l| l.trim() == DONE) {
        return Ok(());
    }
    let lines: Vec<&str> = output.lines().filter(|l| !l.trim().is_empty()).collect();
    let tail = lines[lines.len().saturating_sub(12)..].join("\n");
    Err(if tail.is_empty() { "The command did not finish".into() } else { tail })
}

// ── tools ───────────────────────────────────────────────────────────────────

#[derive(Serialize, Debug, Clone, Default, PartialEq)]
pub struct Preflight {
    /// Tool to what was found: a version or a path; missing tools are absent.
    pub tools: BTreeMap<String, String>,
    pub apps_dir: bool,
    pub apt: bool,
    pub user: String,
    pub disk_mb: u64,
    pub mem_mb: u64,
    pub swap_mb: u64,
    /// Everything a deploy cannot do without.
    pub missing: Vec<String>,
}

pub fn preflight_cmd() -> String {
    let script = r#"export LC_ALL=C
v() { printf '%s=%s\n' "$1" "$2"; }
v git "$(git --version 2>/dev/null | awk '{print $3}')"
v node "$(node --version 2>/dev/null)"
for t in npm pm2 yarn pnpm nginx curl flock ss crontab ssh-keygen docker certbot; do v "$t" "$(command -v "$t")"; done
[ -x /usr/sbin/nginx ] && v nginx /usr/sbin/nginx
v apps_dir "$([ -d /srv/servera/apps ] && [ -w /srv/servera/apps ] && echo ok)"
v apt "$(command -v apt-get)"
v user "$(id -un)"
v disk_mb "$(df -Pm /srv 2>/dev/null | awk 'NR==2{print $4}')"
v mem_mb "$(awk '/MemAvailable/{print int($2/1024)}' /proc/meminfo)"
v swap_mb "$(awk '/SwapTotal/{print int($2/1024)}' /proc/meminfo)""#;
    bash_cmd(&format!("{NVM}{script}"), &[])
}

pub fn parse_preflight(output: &str) -> Preflight {
    let mut kv: BTreeMap<String, String> = output
        .lines()
        .filter_map(|l| l.split_once('='))
        .filter(|(_, v)| !v.trim().is_empty())
        .map(|(k, v)| (k.to_string(), v.trim().to_string()))
        .collect();
    let mut take = |k: &str| kv.remove(k).unwrap_or_default();
    let apps_dir = take("apps_dir") == "ok";
    let apt = !take("apt").is_empty();
    let user = take("user");
    let mut number = |k: &str| kv.remove(k).and_then(|v| v.parse().ok()).unwrap_or(0);
    let (disk_mb, mem_mb, swap_mb) = (number("disk_mb"), number("mem_mb"), number("swap_mb"));
    let mut missing: Vec<String> = ["git", "node", "npm", "pm2", "curl", "flock", "ss", "nginx"]
        .iter()
        .filter(|t| !kv.contains_key(**t))
        .map(|t| t.to_string())
        .collect();
    if !apps_dir {
        missing.push(format!("{APPS_DIR} (writable)"));
    }
    Preflight { tools: kv, apps_dir, apt, user, disk_mb, mem_mb, swap_mb, missing }
}

const SETUP: &str = r#"set -e
exec 2>&1
user=$1
home=$(getent passwd "$user" | cut -d: -f6)
export DEBIAN_FRONTEND=noninteractive
missing=""
for p in git:git nginx:nginx curl:curl flock:util-linux ss:iproute2 crontab:cron ssh-keygen:openssh-client; do
  command -v "${p%%:*}" >/dev/null || missing="$missing ${p##*:}"
done
if [ -n "$missing" ]; then
  command -v apt-get >/dev/null || { echo "Only apt-based hosts are set up automatically. Install:$missing"; exit 1; }
  apt-get update
  apt-get install -y $missing
fi
as_user() {
  runuser -u "$user" -- bash -c 'export HOME="$1" NVM_DIR="$1/.nvm"; [ -s "$NVM_DIR/nvm.sh" ] && . "$NVM_DIR/nvm.sh" >/dev/null 2>&1; eval "$2"' servera "$home" "$1"
}
if ! as_user 'command -v node' >/dev/null 2>&1; then
  curl -fsSL https://deb.nodesource.com/setup_22.x | bash -
  apt-get install -y nodejs
fi
if ! as_user 'command -v pm2' >/dev/null 2>&1; then
  case "$(as_user 'command -v node')" in
    "$home"/*) as_user 'npm install -g pm2' ;;
    *) npm install -g pm2 ;;
  esac
fi
mkdir -p /srv/servera/apps
chown "$user": /srv/servera /srv/servera/apps
chmod 755 /srv/servera /srv/servera/apps
if [ -d /run/systemd/system ]; then
  node_bin=$(dirname "$(as_user 'command -v node')")
  env PATH="$PATH:$node_bin" "$(as_user 'command -v pm2')" startup systemd -u "$user" --hp "$home"
  systemctl enable --now nginx
else
  nginx 2>/dev/null || true
fi
echo SERVERA_OK"#;

/// Install what is missing, make the apps folder and start PM2 on boot. Root.
pub fn setup_cmd(user: &str) -> Result<String, String> {
    check_user(user)?;
    Ok(bash_cmd(SETUP, &[user]))
}

// ── an app's folders, key and runs ──────────────────────────────────────────

/// The app's folders. `shared` and `keys` are its owner's alone; the rest has to
/// stay readable by nginx.
pub fn prepare_cmd(app: &str) -> Result<String, String> {
    let dir = app_dir(app)?;
    let script = r#"set -e
umask 022
mkdir -p "$1/logs" "$1/releases"
umask 077
mkdir -p "$1/shared" "$1/keys""#;
    Ok(bash_cmd(script, &[&dir]))
}

/// Makes the app's deploy key once and prints the public half.
pub fn deploy_key_cmd(app: &str) -> Result<String, String> {
    let dir = app_dir(app)?;
    let script = r#"set -e
[ -f "$1/keys/deploy" ] || ssh-keygen -q -t ed25519 -N '' -C "servera-$2" -f "$1/keys/deploy" </dev/null
cat "$1/keys/deploy.pub""#;
    Ok(bash_cmd(script, &[&dir, app]))
}

/// Starts `deploy.sh` detached from this connection. `args` is empty for a
/// deploy, or `--rollback <release>`.
pub fn launch_cmd(app: &str, args: &[&str]) -> Result<String, String> {
    let dir = app_dir(app)?;
    let script = r#"cd "$1" || exit 1
shift
printf 'queued\t%s\t\t\n' "$(date +%s)" > deploy.status
setsid nohup bash deploy.sh "$@" </dev/null >/dev/null 2>&1 &"#;
    let mut all = vec![dir.as_str()];
    all.extend_from_slice(args);
    Ok(bash_cmd(script, &all))
}

pub fn check_release(release: &str) -> Result<(), String> {
    let ok = !release.is_empty()
        && release.len() <= 64
        && !release.starts_with('-')
        && release.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if ok { Ok(()) } else { Err(format!("Invalid release: {release}")) }
}

#[derive(Serialize, Debug, Clone, Default, PartialEq)]
pub struct DeployStatus {
    /// `never`, `queued`, `running`, `succeeded`, `failed` or `interrupted`.
    pub state: String,
    pub step: String,
    pub at: u64,
    pub releases: Vec<String>,
    pub current: String,
}

pub fn status_cmd(app: &str) -> Result<String, String> {
    let dir = app_dir(app)?;
    let script = r###"cd "$1" 2>/dev/null || exit 0
printf '##SERVERA:status\n'; cat deploy.status 2>/dev/null
printf '##SERVERA:lock\n'; flock -n deploy.lock true 2>/dev/null && echo free
printf '##SERVERA:releases\n'; ls -1 releases 2>/dev/null | sort -r
printf '##SERVERA:current\n'; readlink current
true"###;
    Ok(bash_cmd(script, &[&dir]))
}

pub fn parse_status(output: &str) -> DeployStatus {
    let all = sections(output);
    let body = |name: &str| all.iter().find(|(h, _)| *h == name).map(|(_, b)| b.trim_end_matches('\n')).unwrap_or("");
    let fields: Vec<&str> = body("status").lines().next().unwrap_or("").split('\t').collect();
    let field = |i: usize| fields.get(i).copied().unwrap_or("");
    let mut state = field(0).to_string();
    if state.is_empty() {
        state = "never".into();
    } else if state == "running" && body("lock").trim() == "free" {
        // Killed or rebooted part-way: nothing holds the lock any more.
        state = "interrupted".into();
    }
    DeployStatus {
        state,
        step: field(2).to_string(),
        at: field(1).parse().unwrap_or(0),
        releases: body("releases").lines().filter(|l| !l.is_empty()).map(str::to_string).collect(),
        current: body("current").trim().trim_start_matches("releases/").to_string(),
    }
}

// ── nginx and TLS ───────────────────────────────────────────────────────────

fn site_path(app: &str) -> String {
    format!("/etc/nginx/sites-available/servera-{app}")
}

/// What is published now, for comparing before asking for root.
pub fn nginx_read_cmd(app: &str) -> Result<String, String> {
    app_dir(app)?;
    Ok(format!("cat {} 2>/dev/null || true", shell_escape(&site_path(app))))
}

const NGINX_APPLY: &str = r#"set -e
exec 2>&1
command -v nginx >/dev/null || [ -x /usr/sbin/nginx ] || { echo "nginx is not installed"; exit 1; }
mkdir -p /etc/nginx/sites-available /etc/nginx/sites-enabled
f=/etc/nginx/sites-available/servera-$1
bak=""
if [ -f "$f" ]; then bak=$(mktemp); cp "$f" "$bak"; fi
printf '%s\n' "$2" > "$f"
ln -sfn "$f" "/etc/nginx/sites-enabled/servera-$1"
if ! nginx -t; then
  if [ -n "$bak" ]; then cat "$bak" > "$f"; else rm -f "$f" "/etc/nginx/sites-enabled/servera-$1"; fi
  exit 1
fi
if [ -d /run/systemd/system ]; then systemctl reload nginx; else nginx -s reload 2>/dev/null || nginx; fi
echo SERVERA_OK"#;

/// Write the site, test the whole configuration and reload; put the old one
/// back if the test fails. Root.
pub fn nginx_apply_cmd(app: &str, conf: &str) -> Result<String, String> {
    app_dir(app)?;
    Ok(bash_cmd(NGINX_APPLY, &[app, conf.trim_end()]))
}

/// Root.
pub fn nginx_remove_cmd(app: &str) -> Result<String, String> {
    app_dir(app)?;
    let script = r#"set -e
exec 2>&1
rm -f "/etc/nginx/sites-enabled/servera-$1" "/etc/nginx/sites-available/servera-$1"
if command -v nginx >/dev/null && nginx -t; then
  if [ -d /run/systemd/system ]; then systemctl reload nginx; else nginx -s reload 2>/dev/null || true; fi
fi
echo SERVERA_OK"#;
    Ok(bash_cmd(script, &[app]))
}

fn check_email(email: &str) -> Result<(), String> {
    let ok = email.is_empty()
        || (email.len() <= 254
            && email.matches('@').count() == 1
            && !email.starts_with('-')
            && email.chars().all(|c| c.is_ascii_alphanumeric() || "@._+-".contains(c)));
    if ok { Ok(()) } else { Err(format!("Invalid email address: {email}")) }
}

/// Get a Let's Encrypt certificate for the domain. Root.
pub fn certificate_cmd(domain: &str, email: &str) -> Result<String, String> {
    check_domain(domain)?;
    check_email(email)?;
    let script = r#"set -e
exec 2>&1
export DEBIAN_FRONTEND=noninteractive
command -v certbot >/dev/null || { apt-get update; apt-get install -y certbot python3-certbot-nginx; }
if [ -n "$2" ]; then set -- "$1" -m "$2"; else set -- "$1" --register-unsafely-without-email; fi
d=$1; shift
certbot certonly --nginx -n --agree-tos "$@" -d "$d"
echo SERVERA_OK"#;
    Ok(bash_cmd(script, &[domain, email]))
}

// ── MongoDB, auto-deploy, removal ───────────────────────────────────────────

/// A MongoDB container for one app, published on the loopback only, with a
/// password made on the server. Prints `URI=...` when it creates it.
pub fn mongo_cmd(app: &str) -> Result<String, String> {
    app_dir(app)?;
    let script = r#"exec 2>&1
docker ps >/dev/null || exit 1
c=servera-mongo-$1
if docker inspect "$c" >/dev/null 2>&1; then
  docker start "$c" >/dev/null && echo SERVERA_EXISTS && echo SERVERA_OK
  exit
fi
port=27017
while ss -tln | awk '{print $4}' | grep -qE "[:.]$port\$"; do port=$((port + 1)); done
pw=$(head -c 64 /dev/urandom | base64 | tr -dc 'A-Za-z0-9' | head -c 24)
docker run -d --name "$c" --restart unless-stopped -p "127.0.0.1:$port:27017" -v "$c:/data/db" \
  -e MONGO_INITDB_ROOT_USERNAME=app -e "MONGO_INITDB_ROOT_PASSWORD=$pw" mongo:7 >/dev/null || exit 1
echo "URI=mongodb://app:$pw@127.0.0.1:$port/$1?authSource=admin"
echo SERVERA_OK"#;
    Ok(bash_cmd(script, &[app]))
}

/// Check the branch every `minutes` from the login user's crontab; 0 stops it.
pub fn autodeploy_cmd(app: &str, minutes: u32) -> Result<String, String> {
    let dir = app_dir(app)?;
    if !matches!(minutes, 0 | 2 | 5 | 15 | 30) {
        return Err("Choose 2, 5, 15 or 30 minutes".into());
    }
    let script = r##"command -v crontab >/dev/null || { echo "cron is not installed on the server" >&2; exit 127; }
{
  crontab -l 2>/dev/null | grep -v "# servera:$1\$"
  [ "$3" != 0 ] && echo "*/$3 * * * * /bin/bash $2/deploy.sh --if-changed >/dev/null 2>&1 # servera:$1"
  true
} | crontab -"##;
    Ok(bash_cmd(script, &[app, &dir, &minutes.to_string()]))
}

/// Stop the app's processes and timer and, when asked, delete its folder.
pub fn remove_cmd(app: &str, processes: &[String], delete_files: bool) -> Result<String, String> {
    let dir = app_dir(app)?;
    let script = r##"name=$1 dir=$2 del=$3; shift 3
for p in "$@"; do pm2 delete "$p" >/dev/null 2>&1; done
[ "$#" -gt 0 ] && pm2 save --force >/dev/null 2>&1
if command -v crontab >/dev/null; then crontab -l 2>/dev/null | grep -v "# servera:$name\$" | crontab -; fi
if [ "$del" = 1 ]; then case "$dir" in /srv/servera/apps/?*) rm -rf -- "$dir" || exit 1 ;; esac; fi
true"##;
    let mut args = vec![app, dir.as_str(), if delete_files { "1" } else { "0" }];
    args.extend(processes.iter().map(String::as_str));
    Ok(bash_cmd(&format!("{NVM}{script}"), &args))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_root_script_that_stopped_early_is_an_error() {
        assert!(finished("ok\nSERVERA_OK\n").is_ok());
        assert_eq!(finished("apt-get: broken\n\n").unwrap_err(), "apt-get: broken");
    }

    #[test]
    fn preflight_lists_what_is_missing() {
        let p = parse_preflight("git=2.43\nnode=v22.1\nnpm=/usr/bin/npm\npm2=\ncurl=/usr/bin/curl\nflock=/bin/flock\nss=/bin/ss\nnginx=/usr/sbin/nginx\napps_dir=\napt=/usr/bin/apt-get\nuser=u\nmem_mb=900\n");
        assert_eq!(p.missing, vec!["pm2".to_string(), "/srv/servera/apps (writable)".to_string()]);
        assert_eq!((p.apt, p.user.as_str(), p.mem_mb, p.swap_mb), (true, "u", 900, 0));
        assert_eq!(p.tools.get("node").map(String::as_str), Some("v22.1"));
    }

    #[test]
    fn status_reads_a_dead_deploy_as_interrupted() {
        let out = "##SERVERA:status\nrunning\t10\tbuild\t20260101-abc\n##SERVERA:lock\nfree\n##SERVERA:releases\n20260101-abc\n##SERVERA:current\nreleases/20260101-abc\n";
        let s = parse_status(out);
        assert_eq!((s.state.as_str(), s.step.as_str(), s.at), ("interrupted", "build", 10));
        assert_eq!(s.current, "20260101-abc");
        assert_eq!(parse_status("").state, "never");
    }

    #[test]
    fn names_are_checked_before_they_reach_a_root_shell() {
        assert!(setup_cmd("a b").is_err());
        assert!(certificate_cmd("a.com", "x@y.z; id").is_err());
        assert!(nginx_apply_cmd("../x", "").is_err());
        assert!(autodeploy_cmd("shop", 1).is_err());
        assert!(check_release("../..").is_err());
    }
}
