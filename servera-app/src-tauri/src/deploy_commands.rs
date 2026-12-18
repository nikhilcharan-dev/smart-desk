//! Tauri commands of the Deployments view. `os_support::deploy` builds what
//! runs and reads what comes back; this decides who runs it.
//!
//! Apps are built and run as the login user. Root is asked for only to set up
//! the server, write nginx's site, get a certificate, or act on another user's
//! processes.

use std::collections::BTreeMap;

use tauri::State;

use crate::os_support::deploy::{self, analyze, control, detect, pipeline, server};
use crate::russh_client::RusshExecConn;
use crate::ssh_client::{shell_escape, RemoteOs};
use crate::{conn_for, AppState};

use control::Action;
use pipeline::DeployConfig;

/// The session's connection, when the host is one this view supports.
fn linux(state: &AppState, session_id: &str) -> Result<RusshExecConn, String> {
    let conn = conn_for(state, session_id)?;
    if conn.remote_os != RemoteOs::Linux {
        return Err("Deployments work on Linux servers only".into());
    }
    Ok(conn)
}

/// As the login user, never escalating. A non-zero exit is an error.
async fn run(conn: &RusshExecConn, cmd: &str) -> Result<String, String> {
    let out = conn.exec_command_full(cmd).await?;
    if out.code == 0 {
        return Ok(out.stdout);
    }
    let said = [out.stderr.trim(), out.stdout.trim()].into_iter().find(|s| !s.is_empty());
    Err(said.map(str::to_string).unwrap_or_else(|| format!("Command failed (exit {})", out.code)))
}

async fn login_user(conn: &RusshExecConn) -> Result<String, String> {
    Ok(run(conn, "id -un").await?.trim().to_string())
}

async fn write(conn: &RusshExecConn, path: &str, content: &str) -> Result<(), String> {
    conn.sftp_write(path, content.as_bytes()).await
}

/// A file only its owner may read: made 0600 first, and `sftp_write` keeps the
/// mode of a file that is already there.
async fn write_private(conn: &RusshExecConn, path: &str, content: &str) -> Result<(), String> {
    run(conn, &format!("umask 077; touch -- {p} && chmod 600 -- {p}", p = shell_escape(path))).await?;
    write(conn, path, content).await
}

async fn read_text(conn: &RusshExecConn, path: &str) -> Result<Option<String>, String> {
    if !conn.sftp_exists(path).await {
        return Ok(None);
    }
    Ok(Some(String::from_utf8_lossy(&conn.sftp_read(path).await?).into_owned()))
}

async fn manifest(conn: &RusshExecConn, app: &str) -> Result<Option<DeployConfig>, String> {
    let path = format!("{}/app.json", deploy::app_dir(app)?);
    match read_text(conn, &path).await? {
        Some(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|e| format!("{path} is not a manifest this app can read: {e}")),
        None => Ok(None),
    }
}

async fn require_manifest(conn: &RusshExecConn, app: &str) -> Result<DeployConfig, String> {
    manifest(conn, app).await?.ok_or_else(|| format!("{app} has not been deployed from here"))
}

async fn save_manifest(conn: &RusshExecConn, cfg: &DeployConfig) -> Result<(), String> {
    let text = serde_json::to_string_pretty(cfg).map_err(|e| e.to_string())?;
    write(conn, &format!("{}/app.json", deploy::app_dir(&cfg.name)?), &text).await
}

async fn root_script(conn: &RusshExecConn, cmd: &str, label: &str) -> Result<String, String> {
    let out = conn.exec_command_sudo_as(cmd, label).await?;
    server::finished(&out)?;
    Ok(out)
}

/// Write the nginx site when it differs from what is there. `false` = nothing to
/// change.
async fn publish(conn: &RusshExecConn, cfg: &DeployConfig) -> Result<bool, String> {
    let Some(conf) = pipeline::nginx_conf(cfg)? else { return Ok(false) };
    let current = run(conn, &server::nginx_read_cmd(&cfg.name)?).await?;
    if current.trim() == conf.trim() {
        return Ok(false);
    }
    let label = format!("Publish {} in nginx", cfg.name);
    root_script(conn, &server::nginx_apply_cmd(&cfg.name, &conf)?, &label).await?;
    Ok(true)
}

/* =========================
   FIND AND CONTROL
   ========================= */

/// Every Node app on the host. `all_users` scans as root, which also shows other
/// accounts' PM2 and a Docker the login user cannot reach.
#[tauri::command]
pub async fn apps_scan(state: State<'_, AppState>, session_id: String, all_users: bool) -> Result<detect::ScanResult, String> {
    let conn = linux(&state, &session_id)?;
    let cmd = detect::scan_cmd();
    if !all_users {
        return Ok(detect::parse(&run(&conn, &cmd).await?));
    }
    let me = login_user(&conn).await?;
    let mut scan = detect::parse(&conn.exec_command_sudo_read(&cmd).await?);
    for p in scan.apps.iter_mut().flat_map(|a| a.procs.iter_mut()) {
        if p.user == me {
            p.user.clear();
        } else if p.user.is_empty() && p.supervisor == "pm2" {
            p.user = scan.user.clone();
        }
    }
    scan.user = me;
    Ok(scan)
}

#[derive(serde::Deserialize)]
pub struct ControlRequest {
    /// `pm2`, `managed` or `docker`.
    kind: String,
    action: Action,
    /// PM2 process names, container name, or service names of a managed app.
    #[serde(default)]
    names: Vec<String>,
    /// Another account's PM2.
    #[serde(default)]
    user: String,
    /// A managed app's name.
    #[serde(default)]
    app: String,
}

/// Stop, restart and delete are confirmed first; start is not.
#[tauri::command]
pub async fn app_control(state: State<'_, AppState>, session_id: String, request: ControlRequest) -> Result<(), String> {
    let conn = linux(&state, &session_id)?;
    let ControlRequest { kind, action, names, user, app } = request;
    let verb = action.word();
    let list = names.join(", ");
    let needs_confirm = action != Action::Start;
    match kind.as_str() {
        "pm2" | "managed" => {
            let managed = kind == "managed";
            let cmd = if managed {
                control::managed_cmd(&app, action, &names)?
            } else {
                control::pm2_cmd(action, &names, &user)?
            };
            let what = format!("pm2 {verb} {}", if managed { format!("{app} ({list})") } else { list.clone() });
            let label = format!("{verb} {}", if managed { &app } else { &list });
            if !user.is_empty() {
                conn.exec_command_sudo_as(&cmd, &format!("{label} (PM2 of {user})")).await?;
                return Ok(());
            }
            if needs_confirm {
                conn.confirm_change(&what, &label).await?;
            }
            run(&conn, &cmd).await?;
        }
        "docker" => {
            let name = names.first().ok_or("No container to act on")?;
            let cmd = control::docker_cmd(action, name)?;
            let label = format!("{verb} container {name}");
            if needs_confirm {
                conn.exec_command_confirmed(&cmd, &label).await?;
            } else {
                conn.exec_command_auto_as(&cmd, &label).await?;
            }
        }
        other => return Err(format!("Unknown kind of process: {other}")),
    }
    Ok(())
}

/// Hand a process nothing supervises to PM2.
#[tauri::command]
pub async fn app_adopt(state: State<'_, AppState>, session_id: String, dir: String, name: String, pid: Option<u32>, args: String) -> Result<(), String> {
    let conn = linux(&state, &session_id)?;
    let cmd = control::adopt_cmd(&dir, &name, pid, &args)?;
    let stop = pid.map(|p| format!("stop process {p}, then ")).unwrap_or_default();
    conn.confirm_change(&format!("{stop}pm2 start in {dir} as {name}"), &format!("Put {name} under PM2")).await?;
    run(&conn, &cmd).await.map(|_| ())
}

/// Pull and rebuild an app that was not deployed from here. `processes` are the
/// login user's PM2 names to restart afterwards.
#[tauri::command]
pub async fn app_update(
    state: State<'_, AppState>,
    session_id: String,
    root: String,
    dirs: Vec<String>,
    processes: Vec<String>,
) -> Result<(), String> {
    let conn = linux(&state, &session_id)?;
    let cmd = control::update_cmd(&root, &dirs, &processes)?;
    let restart = if processes.is_empty() { String::new() } else { format!("\npm2 restart {}", processes.join(" ")) };
    conn.confirm_change(
        &format!("in {root}: git pull --ff-only\nreinstall and build {}{restart}", dirs.join(", ")),
        "Pull and rebuild",
    )
    .await?;
    run(&conn, &cmd).await.map(|_| ())
}

/// Save a `.env` file, keeping the five newest copies of what it replaces under
/// `~/.servera/env-backups` (out of the repository and out of nginx's reach).
#[tauri::command]
pub async fn app_env_write(state: State<'_, AppState>, session_id: String, path: String, content: String) -> Result<(), String> {
    let conn = linux(&state, &session_id)?;
    deploy::check_env_path(&path)?;
    let script = r#"f=$1
if [ -e "$f" ]; then
  d="$HOME/.servera/env-backups"
  ( umask 077; mkdir -p "$d" ) || exit 1
  b="$d/$(printf '%s' "$f" | tr '/' '_')"
  ( umask 077; cat -- "$f" > "$b.$(date +%Y%m%d%H%M%S)" ) || exit 1
  ls -1t "$b".* 2>/dev/null | tail -n +6 | while read -r old; do rm -f -- "$old"; done
else
  ( umask 077; : > "$f" )
fi"#;
    let cmd = deploy::bash_cmd(script, &[&path]);
    // Escalates (after asking) only for a file the login user cannot touch.
    conn.exec_command_auto_as(&cmd, &format!("Back up {path}")).await?;
    conn.sftp_write(&path, content.as_bytes()).await
}

/* =========================
   DEPLOY
   ========================= */

#[tauri::command]
pub async fn deploy_preflight(state: State<'_, AppState>, session_id: String) -> Result<server::Preflight, String> {
    let conn = linux(&state, &session_id)?;
    Ok(server::parse_preflight(&run(&conn, &server::preflight_cmd()).await?))
}

#[tauri::command]
pub async fn deploy_setup_server(state: State<'_, AppState>, session_id: String) -> Result<String, String> {
    let conn = linux(&state, &session_id)?;
    let user = login_user(&conn).await?;
    let label = "Set up this server for deployments: install what is missing (git, nginx, Node, PM2), create /srv/servera/apps and start PM2 on boot";
    root_script(&conn, &server::setup_cmd(&user)?, label).await
}

/// The app's deploy key (made on first use) to add to the repository.
#[tauri::command]
pub async fn deploy_key(state: State<'_, AppState>, session_id: String, app: String) -> Result<String, String> {
    let conn = linux(&state, &session_id)?;
    run(&conn, &server::prepare_cmd(&app)?).await?;
    Ok(run(&conn, &server::deploy_key_cmd(&app)?).await?.trim().to_string())
}

#[tauri::command]
pub async fn deploy_analyze(state: State<'_, AppState>, session_id: String, app: String, repo: String, branch: String) -> Result<analyze::Analysis, String> {
    let conn = linux(&state, &session_id)?;
    let out = run(&conn, &analyze::analyze_cmd(&app, &repo, &branch)?).await?;
    Ok(analyze::parse(&out))
}

#[derive(serde::Serialize)]
pub struct Deployed {
    config: DeployConfig,
    /// Service name to the contents of its env file.
    env: BTreeMap<String, String>,
}

#[tauri::command]
pub async fn deploy_config(state: State<'_, AppState>, session_id: String, app: String) -> Result<Option<Deployed>, String> {
    let conn = linux(&state, &session_id)?;
    let Some(config) = manifest(&conn, &app).await? else { return Ok(None) };
    let dir = deploy::app_dir(&app)?;
    let mut env = BTreeMap::new();
    for s in &config.services {
        deploy::check_app_name(&s.name)?;
        if let Some(text) = read_text(&conn, &format!("{dir}/shared/{}.env", s.name)).await? {
            env.insert(s.name.clone(), text);
        }
    }
    Ok(Some(Deployed { config, env }))
}

/// Write the app's files and start a deploy on the server. Returns as soon as it
/// has started; `deploy_status` and the log follow it.
#[tauri::command]
pub async fn deploy_start(
    state: State<'_, AppState>,
    session_id: String,
    config: DeployConfig,
    env: Option<BTreeMap<String, String>>,
) -> Result<(), String> {
    let conn = linux(&state, &session_id)?;
    config.validate()?;
    let app = config.name.clone();
    let dir = deploy::app_dir(&app)?;
    let script = pipeline::deploy_script(&config)?;

    let status = server::parse_status(&run(&conn, &server::status_cmd(&app)?).await?);
    if status.state == "running" {
        return Err(format!("A deploy of {app} is already running"));
    }

    let mut what = vec![format!("clone {} ({})", config.repo, config.branch)];
    for s in &config.services {
        for cmd in [&s.install, &s.build, &s.start] {
            if !cmd.trim().is_empty() {
                what.push(format!("{}: {cmd}", s.name));
            }
        }
    }
    conn.confirm_change(&what.join("\n"), &format!("Deploy {app}")).await?;

    run(&conn, &server::prepare_cmd(&app)?).await?;
    // Services taken out of the config would otherwise keep running.
    if let Some(old) = manifest(&conn, &app).await? {
        let gone: Vec<String> = old
            .node_services()
            .filter(|o| !config.node_services().any(|n| n.name == o.name))
            .map(|o| old.pm2_name(&o.name))
            .collect();
        if !gone.is_empty() {
            run(&conn, &control::pm2_cmd(Action::Delete, &gone, "")?).await?;
        }
    }

    for (service, content) in env.unwrap_or_default() {
        deploy::check_app_name(&service)?;
        write_private(&conn, &format!("{dir}/shared/{service}.env"), &content).await?;
    }
    save_manifest(&conn, &config).await?;
    write(&conn, &format!("{dir}/deploy.sh"), &script).await?;
    write(&conn, &format!("{dir}/ecosystem.config.js"), &pipeline::ecosystem(&config)?).await?;
    publish(&conn, &config).await?;
    run(&conn, &server::launch_cmd(&app, &[])?).await.map(|_| ())
}

#[tauri::command]
pub async fn deploy_status(state: State<'_, AppState>, session_id: String, app: String) -> Result<server::DeployStatus, String> {
    let conn = linux(&state, &session_id)?;
    Ok(server::parse_status(&run(&conn, &server::status_cmd(&app)?).await?))
}

#[tauri::command]
pub async fn deploy_rollback(state: State<'_, AppState>, session_id: String, app: String, release: String) -> Result<(), String> {
    let conn = linux(&state, &session_id)?;
    server::check_release(&release)?;
    conn.confirm_change(&format!("switch {app} to release {release} and restart it"), &format!("Roll back {app}")).await?;
    run(&conn, &server::launch_cmd(&app, &["--rollback", &release])?).await.map(|_| ())
}

#[tauri::command]
pub async fn deploy_publish(state: State<'_, AppState>, session_id: String, app: String) -> Result<bool, String> {
    let conn = linux(&state, &session_id)?;
    let cfg = require_manifest(&conn, &app).await?;
    publish(&conn, &cfg).await
}

/// A Let's Encrypt certificate for the app's domain, then the TLS site.
#[tauri::command]
pub async fn deploy_ssl(state: State<'_, AppState>, session_id: String, app: String, email: String) -> Result<(), String> {
    let conn = linux(&state, &session_id)?;
    let mut cfg = require_manifest(&conn, &app).await?;
    if cfg.domain.is_empty() {
        return Err("Set a domain first: a certificate is issued for a name".into());
    }
    // nginx has to be answering for the name before the certificate is asked for.
    cfg.ssl = false;
    publish(&conn, &cfg).await?;
    let label = format!("Get a Let's Encrypt certificate for {}", cfg.domain);
    root_script(&conn, &server::certificate_cmd(&cfg.domain, email.trim())?, &label).await?;
    cfg.ssl = true;
    publish(&conn, &cfg).await?;
    save_manifest(&conn, &cfg).await
}

/// The connection string of the app's own MongoDB, creating the container on
/// first use.
#[tauri::command]
pub async fn deploy_mongo(state: State<'_, AppState>, session_id: String, app: String) -> Result<String, String> {
    let conn = linux(&state, &session_id)?;
    run(&conn, &server::prepare_cmd(&app)?).await?;
    let stored = format!("{}/shared/mongo.uri", deploy::app_dir(&app)?);
    let label = format!("Start a MongoDB container for {app}");
    let out = conn.exec_command_auto_as(&server::mongo_cmd(&app)?, &label).await?;
    server::finished(&out)?;
    let uri = match out.lines().find_map(|l| l.strip_prefix("URI=")) {
        Some(uri) => {
            write_private(&conn, &stored, uri).await?;
            uri.to_string()
        }
        None => read_text(&conn, &stored).await?.ok_or_else(|| {
            format!("The container servera-mongo-{app} already exists but its connection string was not saved. Remove it in the Docker Manager and try again.")
        })?,
    };
    if let Some(mut cfg) = manifest(&conn, &app).await? {
        cfg.mongo = true;
        save_manifest(&conn, &cfg).await?;
    }
    Ok(uri.trim().to_string())
}

#[tauri::command]
pub async fn deploy_autodeploy(state: State<'_, AppState>, session_id: String, app: String, minutes: u32) -> Result<(), String> {
    let conn = linux(&state, &session_id)?;
    let mut cfg = require_manifest(&conn, &app).await?;
    let cmd = server::autodeploy_cmd(&app, minutes)?;
    let what = if minutes == 0 {
        format!("remove the auto-deploy timer of {app}")
    } else {
        format!("every {minutes} minutes: deploy {} if it has new commits (login user's crontab)", cfg.branch)
    };
    conn.confirm_change(&what, &format!("Auto-deploy {app}")).await?;
    run(&conn, &cmd).await?;
    cfg.autodeploy_minutes = minutes;
    save_manifest(&conn, &cfg).await
}

/// Take a deployed app away: processes, timer, nginx site and, when asked, its
/// folder. A MongoDB container and its data are left alone.
#[tauri::command]
pub async fn app_remove(state: State<'_, AppState>, session_id: String, app: String, delete_files: bool) -> Result<(), String> {
    let conn = linux(&state, &session_id)?;
    let cfg = require_manifest(&conn, &app).await?;
    let processes: Vec<String> = cfg.node_services().map(|s| cfg.pm2_name(&s.name)).collect();
    let cmd = server::remove_cmd(&app, &processes, delete_files)?;
    let files = if delete_files { " and delete its folder, releases and env files" } else { "" };
    conn.confirm_change(&format!("stop {}{files}", processes.join(", ")), &format!("Remove {app}")).await?;
    if !run(&conn, &server::nginx_read_cmd(&app)?).await?.trim().is_empty() {
        root_script(&conn, &server::nginx_remove_cmd(&app)?, &format!("Remove {app} from nginx")).await?;
    }
    run(&conn, &cmd).await.map(|_| ())
}

#[cfg(test)]
#[path = "deploy_commands_live_test.rs"]
mod live_test;
