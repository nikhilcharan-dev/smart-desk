//! Start, stop and restart for each way an app can be running, and the log
//! followers for PM2 and deploys.

use serde::{Deserialize, Serialize};

use super::{app_dir, bash_cmd, check_app_name, NVM};
use crate::ssh_client::shell_escape;

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Start,
    Stop,
    Restart,
    Reload,
    Delete,
}

impl Action {
    pub fn word(self) -> &'static str {
        match self {
            Action::Start => "start",
            Action::Stop => "stop",
            Action::Restart => "restart",
            Action::Reload => "reload",
            Action::Delete => "delete",
        }
    }
}

/// PM2 allows nearly anything in a name; `all` would act on every process.
pub fn check_proc_name(name: &str) -> Result<(), String> {
    let ok = !name.is_empty()
        && name.len() <= 200
        && !name.starts_with('-')
        && name != "all"
        && name.chars().all(|c| !c.is_control());
    if ok { Ok(()) } else { Err(format!("Invalid process name: {name:?}")) }
}

pub fn check_user(user: &str) -> Result<(), String> {
    let ok = !user.is_empty()
        && user.len() <= 64
        && !user.starts_with('-')
        && user.chars().all(|c| c.is_ascii_alphanumeric() || "._-$".contains(c));
    if ok { Ok(()) } else { Err(format!("Invalid user name: {user}")) }
}

/// Run `script` as `user`, who owns the PM2 daemon. Needs root.
fn as_user(user: &str, script: &str, args: &[&str]) -> Result<String, String> {
    check_user(user)?;
    let home = "export HOME=\"$(getent passwd \"$(id -un)\" | cut -d: -f6)\"; export NVM_DIR=\"$HOME/.nvm\"\n";
    Ok(format!("runuser -u {} -- {}", shell_escape(user), bash_cmd(&format!("{home}{script}"), args)))
}

/// `user` empty: the login user's own PM2.
pub fn pm2_cmd(action: Action, names: &[String], user: &str) -> Result<String, String> {
    if names.is_empty() {
        return Err("No process to act on".into());
    }
    for n in names {
        check_proc_name(n)?;
    }
    let script = format!(
        "{NVM}a=$1; shift; rc=0\nfor n in \"$@\"; do pm2 \"$a\" \"$n\" >/dev/null || rc=1; done\n\
pm2 save --force >/dev/null 2>&1\nexit $rc"
    );
    let mut args = vec![action.word()];
    args.extend(names.iter().map(String::as_str));
    if user.is_empty() {
        Ok(bash_cmd(&script, &args))
    } else {
        as_user(user, &script, &args)
    }
}

/// An app deployed from here restarts through its ecosystem file, which re-reads
/// the env files: `pm2 restart` alone would keep the old values.
pub fn managed_cmd(app: &str, action: Action, services: &[String]) -> Result<String, String> {
    let dir = app_dir(app)?;
    let names: Vec<String> = services
        .iter()
        .map(|s| check_app_name(s).map(|()| format!("{app}-{s}")))
        .collect::<Result<_, _>>()?;
    match action {
        Action::Stop | Action::Delete => pm2_cmd(action, &names, ""),
        _ => {
            if names.is_empty() {
                return Err("This app runs no Node service".into());
            }
            let script = format!(
                "{NVM}cd \"$1\" || exit 1\npm2 startOrReload ecosystem.config.js --only \"$2\" --update-env >/dev/null || exit 1\n\
pm2 save --force >/dev/null 2>&1"
            );
            Ok(bash_cmd(&script, &[&dir, &names.join(",")]))
        }
    }
}

pub fn docker_cmd(action: Action, container: &str) -> Result<String, String> {
    super::super::docker::check_container(container)?;
    let verb = match action {
        Action::Start => "start",
        Action::Stop => "stop",
        Action::Restart | Action::Reload => "restart",
        Action::Delete => return Err("Remove containers from the Docker Manager".into()),
    };
    Ok(format!("docker {verb} {}", shell_escape(container)))
}

/// The script file of a plain `node server.js` command line.
pub fn entry_file(args: &str) -> Option<&str> {
    let mut words = args.split_whitespace();
    let bin = words.next()?;
    if !matches!(bin.rsplit('/').next()?, "node" | "nodejs") {
        return None;
    }
    words.find(|w| !w.starts_with('-')).filter(|f| [".js", ".mjs", ".cjs"].iter().any(|e| f.ends_with(e)))
}

/// Put a process nothing supervises under PM2: keep its environment, stop it and
/// its children, start it again from the same directory.
pub fn adopt_cmd(dir: &str, name: &str, pid: Option<u32>, args: &str) -> Result<String, String> {
    check_proc_name(name)?;
    if !dir.starts_with('/') {
        return Err("The app's directory is unknown".into());
    }
    let script = format!(
        r#"{NVM}command -v pm2 >/dev/null || {{ echo "PM2 is not installed" >&2; exit 127; }}
cd "$1" || exit 1
name=$2 pid=$3 file=$4
tree() {{ local c; for c in $(ps -o pid= --ppid "$1" 2>/dev/null); do tree "$c"; done; echo "$1"; }}
if [ -n "$pid" ] && [ -r "/proc/$pid/environ" ]; then
  while IFS= read -r -d '' kv; do
    case "$kv" in [A-Z]*=*) export "$kv" 2>/dev/null ;; esac
  done < "/proc/$pid/environ"
fi
if [ -n "$pid" ]; then
  pids=$(tree "$pid")
  kill $pids 2>/dev/null
  for i in $(seq 20); do kill -0 $pid 2>/dev/null || break; sleep 0.5; done
  kill -9 $pids 2>/dev/null
fi
if [ -n "$file" ]; then pm2 start "$file" --name "$name" >/dev/null; else pm2 start npm --name "$name" -- start >/dev/null; fi || exit 1
pm2 save --force >/dev/null 2>&1"#
    );
    let pid = pid.map(|p| p.to_string()).unwrap_or_default();
    Ok(bash_cmd(&script, &[dir, name, &pid, entry_file(args).unwrap_or("")]))
}

/// Update an app that was already on the server: fast-forward its checkout,
/// reinstall and rebuild each package, restart its processes. Refuses a folder
/// with local changes rather than losing them.
pub fn update_cmd(root: &str, dirs: &[String], processes: &[String]) -> Result<String, String> {
    if !root.starts_with('/') || dirs.iter().any(|d| !super::detect::under(d, root) || d.contains("/../")) {
        return Err("The app's directory is unknown".into());
    }
    for p in processes {
        check_proc_name(p)?;
    }
    let script = format!(
        r#"{NVM}set -e
exec 2>&1
procs=$2
cd "$1"; shift 2
[ -z "$(git status --porcelain --untracked-files=no)" ] || {{ echo "The folder has local changes: commit or discard them on the server first"; exit 1; }}
git pull --ff-only
for d in "$@"; do
  cd "$d"
  if [ -f pnpm-lock.yaml ]; then pm=pnpm; pnpm install --frozen-lockfile
  elif [ -f yarn.lock ]; then pm=yarn; yarn install --frozen-lockfile
  elif [ -f package-lock.json ]; then pm=npm; npm ci
  else pm=npm; npm install --no-save
  fi
  if node -e 'process.exit((require("./package.json").scripts || {{}}).build ? 0 : 1)'; then $pm run build; fi
done
printf '%s\n' "$procs" | while IFS= read -r p; do
  if [ -n "$p" ]; then pm2 restart "$p" >/dev/null </dev/null; fi
done"#
    );
    let joined = processes.join("\n");
    let mut args = vec![root, joined.as_str()];
    args.extend(dirs.iter().map(String::as_str));
    Ok(bash_cmd(&script, &args))
}

/// Follows a PM2 process's output. `user` empty: the login user's own.
pub fn pm2_follow_cmd(name: &str, user: &str) -> Result<String, String> {
    check_proc_name(name)?;
    let script = format!("{NVM}exec pm2 logs \"$1\" --raw --lines 200");
    if user.is_empty() {
        Ok(bash_cmd(&script, &[name]))
    } else {
        as_user(user, &script, &[name])
    }
}

/// Follows the newest deploy log of an app, across deploys.
pub fn deploy_follow_cmd(app: &str) -> Result<String, String> {
    let dir = app_dir(app)?;
    Ok(format!("tail -n 1000 -F {}", shell_escape(&format!("{dir}/logs/latest.log"))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pm2_names_are_arguments_not_text() {
        let cmd = pm2_cmd(Action::Restart, &["a'; rm -rf /".into()], "").unwrap();
        assert!(cmd.ends_with(" servera 'restart' 'a'\\''; rm -rf /'"), "{cmd}");
        assert!(pm2_cmd(Action::Stop, &["all".into()], "").is_err());
        assert!(pm2_cmd(Action::Stop, &[], "").is_err());
        assert!(pm2_cmd(Action::Stop, &["x".into()], "root; id").is_err());
        assert!(pm2_cmd(Action::Stop, &["x".into()], "web").unwrap().starts_with("runuser -u 'web' -- bash -c "));
    }

    #[test]
    fn only_a_node_script_is_adopted_by_file() {
        assert_eq!(entry_file("/usr/bin/node --max-old-space-size=512 server.js"), Some("server.js"));
        assert_eq!(entry_file("npm start"), None);
        assert_eq!(entry_file("node -e x"), None);
    }
}
