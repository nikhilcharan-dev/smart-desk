//! MERN apps on a Linux host: finding them, controlling them and deploying them.
//!
//! Like the rest of `os_support`, this only builds commands and parses their
//! output; `deploy_commands.rs` runs them. Everything the UI supplies that ends
//! up in a shell is validated here and escaped.

pub mod analyze;
pub mod control;
pub mod detect;
pub mod pipeline;
pub mod server;

use crate::ssh_client::shell_escape;

/// Where apps deployed from this view live. Not under a home directory: Ubuntu
/// makes those 0750, and nginx could not read a React build in one.
pub const APPS_DIR: &str = "/srv/servera/apps";

/// Non-interactive SSH does not load nvm, so `node` and `pm2` would look
/// missing. Every script that needs them starts with this.
pub const NVM: &str = "export NVM_DIR=\"${NVM_DIR:-$HOME/.nvm}\"\n\
if [ -s \"$NVM_DIR/nvm.sh\" ]; then . \"$NVM_DIR/nvm.sh\" >/dev/null 2>&1 || true; fi\n";

/// `bash -c <script> servera <args...>`, so the script reads its input as `$1`,
/// `$2`... and nothing is interpolated into its text.
pub fn bash_cmd(script: &str, args: &[&str]) -> String {
    let script = script.replace('\r', "");
    let mut cmd = format!("bash -c {} servera", shell_escape(&script));
    for a in args {
        cmd.push(' ');
        cmd.push_str(&shell_escape(a));
    }
    cmd
}

pub fn app_dir(name: &str) -> Result<String, String> {
    check_app_name(name)?;
    Ok(format!("{APPS_DIR}/{name}"))
}

/// Used as a directory name, a PM2 name prefix and an nginx file name.
pub fn check_app_name(name: &str) -> Result<(), String> {
    let ok = !name.is_empty()
        && name.len() <= 40
        && !name.starts_with('-')
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if ok {
        Ok(())
    } else {
        Err(format!("Invalid app name \"{name}\": use lowercase letters, digits and dashes (40 at most)"))
    }
}

/// `https://`, `ssh://`, `file://`, `user@host:path` or an absolute path on the
/// server. No credentials in the URL: they would be stored in the manifest.
pub fn check_repo(repo: &str) -> Result<(), String> {
    let plain = !repo.is_empty()
        && repo.len() <= 500
        && !repo.starts_with('-')
        && repo.chars().all(|c| !c.is_whitespace() && !c.is_control() && !"'\"`$;&|<>\\(){}".contains(c));
    let scp = repo.split_once(':').is_some_and(|(host, path)| {
        host.contains('@') && !host.contains('/') && !path.is_empty() && !path.starts_with(':')
    });
    let shaped = repo.starts_with('/')
        || repo.starts_with("file://")
        || repo.starts_with("ssh://")
        || repo.starts_with("https://")
        || scp;
    if !plain || !shaped {
        return Err(format!("Invalid repository URL: {repo}"));
    }
    if let Some(rest) = repo.strip_prefix("https://") {
        if rest.split('/').next().is_some_and(|host| host.contains('@')) {
            return Err("Put no token or password in the URL: use the deploy key for private repositories".to_string());
        }
    }
    Ok(())
}

pub fn check_branch(branch: &str) -> Result<(), String> {
    let ok = !branch.is_empty()
        && branch.len() <= 200
        && !branch.starts_with('-')
        && !branch.contains("..")
        && branch.chars().all(|c| c.is_ascii_alphanumeric() || "._/-".contains(c));
    if ok { Ok(()) } else { Err(format!("Invalid branch name: {branch}")) }
}

/// A directory inside the repository; empty means its root.
pub fn check_subdir(dir: &str) -> Result<(), String> {
    let ok = dir.is_empty()
        || (!dir.starts_with('/')
            && !dir.starts_with('-')
            && !dir.ends_with('/')
            && dir.split('/').all(|p| !p.is_empty() && p != "." && p != "..")
            && dir.chars().all(|c| c.is_ascii_alphanumeric() || "._/@-".contains(c)));
    if ok { Ok(()) } else { Err(format!("Invalid directory inside the repository: {dir}")) }
}

pub fn check_domain(domain: &str) -> Result<(), String> {
    let ok = !domain.is_empty()
        && domain.len() <= 253
        && domain.contains('.')
        && domain.split('.').all(|l| {
            !l.is_empty()
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        });
    if ok { Ok(()) } else { Err(format!("Invalid domain name: {domain}")) }
}

/// An absolute path to a `.env` file, the only files the env editor writes.
pub fn check_env_path(path: &str) -> Result<(), String> {
    let name = path.rsplit('/').next().unwrap_or("");
    let ok = path.starts_with('/')
        && !path.contains("/../")
        && path.chars().all(|c| !c.is_control())
        && (name == ".env" || name.starts_with(".env.") || name.ends_with(".env"));
    if ok { Ok(()) } else { Err(format!("Not an env file: {path}")) }
}

/// A marker line separates the sections of a script's output.
pub const MARK: &str = "##SERVERA:";

/// Split script output into `(header, body)` sections.
pub fn sections(output: &str) -> Vec<(&str, String)> {
    let mut out: Vec<(&str, String)> = Vec::new();
    for line in output.lines() {
        if let Some(header) = line.strip_prefix(MARK) {
            out.push((header.trim_end(), String::new()));
        } else if let Some((_, body)) = out.last_mut() {
            body.push_str(line);
            body.push('\n');
        }
    }
    out
}

/// `KEY=value` lines into a lookup.
pub fn key_values(body: &str) -> std::collections::HashMap<&str, &str> {
    body.lines().filter_map(|l| l.split_once('=')).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_urls_and_paths_are_validated() {
        assert!(check_app_name("my-shop-2").is_ok());
        for bad in ["", "-x", "Shop", "a b", "a/b", "a;rm", &"a".repeat(41)] {
            assert!(check_app_name(bad).is_err(), "{bad:?}");
        }
        for good in ["https://github.com/a/b.git", "git@github.com:a/b.git", "/srv/git/x.git", "ssh://git@host/x"] {
            assert!(check_repo(good).is_ok(), "{good}");
        }
        for bad in ["--upload-pack=x", "https://tok@github.com/a/b", "a b", "http://x/y", "x;y", "git@host:$(id)"] {
            assert!(check_repo(bad).is_err(), "{bad}");
        }
        assert!(check_branch("release/v1.2").is_ok());
        assert!(check_branch("-x").is_err() && check_branch("a..b").is_err());
        assert!(check_subdir("").is_ok() && check_subdir("apps/web").is_ok());
        assert!(check_subdir("../x").is_err() && check_subdir("/etc").is_err());
        assert!(check_domain("shop.example.com").is_ok());
        assert!(check_domain("localhost").is_err() && check_domain("a.com; rm").is_err());
        assert!(check_env_path("/srv/x/.env.production").is_ok());
        assert!(check_env_path("/srv/x/shared/api.env").is_ok());
        assert!(check_env_path("/etc/passwd").is_err() && check_env_path("/a/../.env").is_err());
    }

    #[test]
    fn script_arguments_are_escaped() {
        let cmd = bash_cmd("echo \"$1\"\r\n", &["it's"]);
        assert_eq!(cmd, "bash -c 'echo \"$1\"\n' servera 'it'\\''s'");
    }

    #[test]
    fn sections_split_on_markers() {
        let s = sections("noise\n##SERVERA:meta\na=1\n##SERVERA:pkg /x\n{}\n");
        assert_eq!(s, vec![("meta", "a=1\n".to_string()), ("pkg /x", "{}\n".to_string())]);
    }
}
