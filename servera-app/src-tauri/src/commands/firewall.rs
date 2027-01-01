//! Firewall (ufw / firewalld).

use tauri::State;
use crate::os_support;
use crate::ssh_client;
use crate::os_support::firewall::{self, Backend, FirewallInfo, FirewallStatus};
use crate::state::{AppState, blocking_exec, conn_for};

/// Which firewall the host runs, and what to offer to install when it has none.
#[tauri::command]
pub(crate) async fn firewall_detect(state: State<'_, AppState>, session_id: String) -> Result<FirewallInfo, String> {
    let conn = conn_for(&state, &session_id)?;
    if conn.remote_os != ssh_client::RemoteOs::Linux {
        return Ok(FirewallInfo { backend: None, install_package: None });
    }
    let out = conn.exec_command(&firewall::detect_cmd()).await.unwrap_or_default();
    let backend = firewall::choose_backend(&out);
    let install_package = if backend.is_none() {
        tokio::task::block_in_place(|| os_support::detect_package_manager(blocking_exec(&conn)))
            .and_then(|m| firewall::install_package(m.name()))
            .map(str::to_string)
    } else {
        None
    };
    Ok(FirewallInfo { backend, install_package })
}

// Every firewall operation needs root, so all of these take the always-elevate
// path: `sudo -n`, then the profile's stored sudo password.

#[tauri::command]
pub(crate) async fn firewall_status(state: State<'_, AppState>, session_id: String, backend: Backend) -> Result<FirewallStatus, String> {
    let out = conn_for(&state, &session_id)?.exec_command_sudo_read(&backend.status_cmd()).await?;
    backend.parse_status(&out)
}

#[tauri::command]
pub(crate) async fn firewall_toggle(state: State<'_, AppState>, session_id: String, backend: Backend, enable: bool) -> Result<(), String> {
    let label = if enable {
        "Enable the firewall. Without a rule that allows SSH this WILL lock you out."
    } else {
        "Disable the firewall. This may expose every port."
    };
    conn_for(&state, &session_id)?.exec_command_sudo_as(&backend.toggle_cmd(enable), label).await?;
    Ok(())
}

#[tauri::command]
pub(crate) async fn firewall_add_rule(state: State<'_, AppState>, session_id: String, backend: Backend, action: String, target: String, proto: String) -> Result<(), String> {
    let cmd = backend.add_rule_cmd(&action, &target, &proto)?;
    let label = format!("Add a firewall rule: {action} {target} ({proto})");
    conn_for(&state, &session_id)?.exec_command_sudo_as(&cmd, &label).await?;
    Ok(())
}

#[tauri::command]
pub(crate) async fn firewall_delete_rule(state: State<'_, AppState>, session_id: String, backend: Backend, id: String) -> Result<(), String> {
    let cmd = backend.delete_rule_cmd(&id)?;
    conn_for(&state, &session_id)?.exec_command_sudo_as(&cmd, "Delete a firewall rule").await?;
    Ok(())
}

/// Install the distro's default firewall with the host's own package manager.
#[tauri::command]
pub(crate) async fn firewall_install(state: State<'_, AppState>, session_id: String) -> Result<String, String> {
    let conn = conn_for(&state, &session_id)?;
    let (pkg, cmd) = tokio::task::block_in_place(|| {
        let manager = os_support::detect_package_manager(blocking_exec(&conn))
            .ok_or_else(|| "No supported package manager detected on this host".to_string())?;
        let pkg = firewall::install_package(manager.name())
            .ok_or_else(|| format!("No supported firewall package for {}", manager.name()))?;
        Ok::<_, String>((pkg, manager.install_cmd(pkg)))
    })?;
    let script = format!("sh -c {}", ssh_client::shell_escape(&cmd));
    conn.exec_command_sudo_as(&script, &format!("Install {pkg}")).await?;
    Ok(pkg.to_string())
}
