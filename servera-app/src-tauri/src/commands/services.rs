//! Services (systemd / launchd / Windows SCM).

use tauri::State;
use crate::ssh_client;
use crate::os_support::services::{self, InitSystem, ServiceAction, ServiceEntry, ServiceField, ServicesInfo};
use crate::state::{AppState, conn_for};

/// The init system a host's OS implies; on Linux only systemd is managed, and
/// `services_detect` has already said whether it is running.
pub(crate) fn init_system_for(os: ssh_client::RemoteOs) -> InitSystem {
    match os {
        ssh_client::RemoteOs::Linux => InitSystem::Systemd,
        ssh_client::RemoteOs::Darwin => InitSystem::Launchd,
        ssh_client::RemoteOs::Windows => InitSystem::Windows,
    }
}

#[tauri::command]
pub(crate) async fn services_detect(state: State<'_, AppState>, session_id: String) -> Result<ServicesInfo, String> {
    let conn = conn_for(&state, &session_id)?;
    let probe = if conn.remote_os == ssh_client::RemoteOs::Linux {
        conn.exec_command(&services::detect_cmd()).await.unwrap_or_default()
    } else {
        String::new()
    };
    Ok(services::detect(conn.remote_os, &probe))
}

/// Every service with its state and boot setting. systemd and the Windows SCM
/// list for any user; launchd's system domain is root's.
#[tauri::command]
pub(crate) async fn services_list(state: State<'_, AppState>, session_id: String, init: InitSystem) -> Result<Vec<ServiceEntry>, String> {
    let conn = conn_for(&state, &session_id)?;
    let cmd = services::list_cmd(init);
    let out = match init {
        InitSystem::Launchd => conn.exec_command_sudo_read(&cmd).await?,
        _ => conn.exec_command(&cmd).await?,
    };
    Ok(services::parse_list(init, &out))
}

/// Start, stop, restart, enable or disable one service. Always as root, so
/// the sudo gate confirms it first, in words (with a warning for sshd).
#[tauri::command]
pub(crate) async fn service_action(
    state: State<'_, AppState>,
    session_id: String,
    init: InitSystem,
    name: String,
    action: ServiceAction,
) -> Result<(), String> {
    let cmd = services::action_cmd(init, &name, action)?;
    let label = services::action_label(&name, action);
    conn_for(&state, &session_id)?.exec_command_sudo_as(&cmd, &label).await?;
    Ok(())
}

#[tauri::command]
pub(crate) async fn service_detail(state: State<'_, AppState>, session_id: String, init: InitSystem, name: String) -> Result<Vec<ServiceField>, String> {
    let conn = conn_for(&state, &session_id)?;
    let cmd = services::detail_cmd(init, &name)?;
    let out = match init {
        InitSystem::Launchd => conn.exec_command_sudo_read(&cmd).await?,
        _ => conn.exec_command(&cmd).await?,
    };
    Ok(services::parse_detail(init, &out))
}

/// The service's recent log. Elevated first: another user's journal is
/// root's to read. Without sudo it shows what the login user may see.
#[tauri::command]
pub(crate) async fn service_logs(state: State<'_, AppState>, session_id: String, init: InitSystem, name: String, lines: u32) -> Result<String, String> {
    let conn = conn_for(&state, &session_id)?;
    let cmd = services::logs_cmd(init, &name, lines)?;
    match conn.exec_command_sudo_read(&cmd).await {
        Ok(out) => Ok(out),
        Err(_) => conn.exec_command(&cmd).await,
    }
}
