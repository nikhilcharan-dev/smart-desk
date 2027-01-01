//! Log streaming.

use tauri::{AppHandle, State, Manager};
use crate::os_support;
use crate::profile_manager;
use crate::ssh_client;
use crate::wireguard;
use crate::profile_manager::ProfileManager;
use crate::russh_client::{DialTarget, RusshExecConn};
use crate::os_support::docker;
use crate::os_support::services;
use crate::state::AppState;
use super::session::SessionDial;
use super::services::init_system_for;
use super::docker::docker_needs_sudo;

#[tauri::command]
pub(crate) async fn start_log_stream(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: String,
    stream_id: String,
    log_path: String,
    ip: String,
    user: String,
    port: u16,
    password: Option<String>,
    private_key: Option<String>,
    proxy_jump: Option<String>,
    profile_id: Option<String>,
) -> Result<(), String> {
    // Determine OS and root-ness from the existing session if possible. On a
    // non-root Unix login most system logs (journalctl, /var/log/*) are only
    // readable by root, so we transparently elevate the stream command.
    let session_conn = state.get_conn(&session_id);
    let (remote_os, is_root) = session_conn
        .as_ref()
        .map(|c| (c.remote_os, c.is_root))
        .unwrap_or((ssh_client::RemoteOs::Linux, false));

    let command = if log_path == "__journalctl__" {
        match remote_os {
            ssh_client::RemoteOs::Darwin => "log stream --style syslog".to_string(),
            ssh_client::RemoteOs::Windows => "powershell -NoProfile -Command \"Get-WinEvent -LogName System -MaxEvents 50\"".to_string(),
            _ => "journalctl -f --no-pager 2>/dev/null || echo 'journalctl not available'".to_string(),
        }
    } else if let Some(unit) = log_path.strip_prefix("__unit__:") {
        services::follow_cmd(init_system_for(remote_os), unit)?
    } else if let Some(container) = log_path.strip_prefix("__docker__:") {
        docker::container_follow_cmd(container)?
    } else if let Some(project) = log_path.strip_prefix("__compose__:") {
        docker::compose_follow_cmd(project)?
    } else if let Some(spec) = log_path.strip_prefix("__pm2__:") {
        // `<user>|<process>`; an empty user is the login user's own PM2.
        let (user, name) = spec.split_once('|').unwrap_or(("", spec));
        os_support::deploy::control::pm2_follow_cmd(name, user)?
    } else if let Some(app) = log_path.strip_prefix("__deploy__:") {
        os_support::deploy::control::deploy_follow_cmd(app)?
    } else {
        match remote_os {
            ssh_client::RemoteOs::Windows => format!("powershell -NoProfile -Command \"Get-Content -Path {} -Wait -Tail 20\"", ssh_client::ps_escape(&log_path)),
            _ => format!("tail -f {} 2>/dev/null || echo 'Cannot stream'", log_path),
        }
    };

    // Elevate log streaming on a non-root Unix login. Windows has no sudo
    // model, so never elevate there.
    let mut elevate = !is_root && remote_os != ssh_client::RemoteOs::Windows;
    // The login user's own PM2 and deploy logs must stay theirs: elevating
    // would ask for a password and talk to root's PM2 instead.
    if log_path.starts_with("__deploy__:") || log_path.starts_with("__pm2__:|") {
        elevate = false;
    }
    let docker_stream = log_path.starts_with("__docker__:") || log_path.starts_with("__compose__:");

    // A caller that names no host streams from the session's own.
    let (conn, sudo_pw) = if ip.is_empty() && profile_id.is_none() {
        (session_conn.ok_or("No exec session found")?, None)
    } else {
        // When streaming from a saved profile, resolve credentials server-side
        // — profile connections never expose the keyring password to the UI,
        // so a password/private_key passed in from the frontend for a profile
        // session is always empty and would fail auth.
        let (dial, sudo_pw) = tokio::task::block_in_place(|| -> Result<(SessionDial, Option<String>), String> {
            let (ip, user, port, password, private_key, proxy_jump, wg_mode, sudo_pw) = if let Some(pid) = &profile_id {
                let mgr = ProfileManager::new(&app);
                let profiles = mgr.load()?;
                let profile = profiles.iter().find(|p| &p.id == pid).cloned()
                    .ok_or_else(|| "Profile not found".to_string())?;
                let key_user = format!("profile:{}", profile.id);
                let pw = profile_manager::get_password("servera", &key_user).ok();
                let sudo_pw = profile_manager::get_password("servera-sudo", &key_user).ok();
                (profile.ip, profile.user, profile.port, pw, profile.private_key_path, profile.proxy_jump, profile.wg_mode, sudo_pw)
            } else {
                (ip, user, port, password, private_key, proxy_jump, None, None)
            };

            let (dial_ip, dial_port, dial_jump) = wireguard::resolve_first_hop(
                &app, &state.wireguard, &ip, port, proxy_jump.as_deref(), wg_mode.as_deref(),
            )?;
            let dial = SessionDial {
                ip: dial_ip,
                port: dial_port,
                user,
                password,
                private_key,
                jump: dial_jump,
                remote_os: None,
                sudo_password: None,
                profile_id: None,
            };
            Ok((dial, sudo_pw))
        })?;

        // The stream rides the session's connection when that is to the host
        // asked for, and a connection of its own otherwise.
        let conn = match session_conn.filter(|c| c.dial_matches(&dial.ip, dial.port, &dial.user)) {
            Some(c) => c,
            None => {
                let target = DialTarget {
                    ip: &dial.ip,
                    port: dial.port,
                    user: &dial.user,
                    password: dial.password.as_deref(),
                    private_key: dial.private_key.as_deref(),
                    proxy_jump: dial.jump.as_deref(),
                };
                RusshExecConn::dial(&target, &app, &session_id, Some(remote_os), false).await?
            }
        };
        (conn, sudo_pw)
    };

    // Docker needs root only when the login user is outside the `docker`
    // group. Elevating regardless would ask sudo of someone who needs none of
    // it, and fail outright where sudo wants a password nobody stored.
    if elevate && docker_stream {
        elevate = docker_needs_sudo(&conn).await;
    }

    // Drop the registry entry once the stream ends. A stream that ends on its
    // own — rotated file, removed path, a container that exits — only flips a
    // flag in the UI, which never calls stop_log_stream for it.
    //
    // A short-lived command can end before its handle is registered below, when
    // there is nothing yet to remove. `ended` lets the registering side see that
    // and drop the entry it just made, instead of leaving a dead one behind.
    let ended = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cleanup_app = app.clone();
    let cleanup_id = stream_id.clone();
    let cleanup_ended = ended.clone();
    let stream = conn
        .open_log_stream(app, stream_id.clone(), &command, elevate, sudo_pw.as_deref(), move || {
            cleanup_ended.store(true, std::sync::atomic::Ordering::SeqCst);
            let state = cleanup_app.state::<AppState>();
            let mut streams = state.log_streams.lock().unwrap_or_else(|p| p.into_inner());
            streams.remove(&cleanup_id);
        })
        .await?;

    let mut streams = state.log_streams.lock().unwrap_or_else(|p| p.into_inner());
    streams.insert(stream_id.clone(), stream);
    if ended.load(std::sync::atomic::Ordering::SeqCst) {
        streams.remove(&stream_id);
    }
    Ok(())
}

#[tauri::command]
pub(crate) fn stop_log_stream(state: State<'_, AppState>, stream_id: String) {
    // Dropping the handle ends the stream's task, which closes its channel.
    state.log_streams.lock().unwrap_or_else(|p| p.into_inner()).remove(&stream_id);
}
