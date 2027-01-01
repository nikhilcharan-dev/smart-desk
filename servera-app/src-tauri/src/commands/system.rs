//! Host and local facts: metrics, processes, ports, package updates.

use tauri::State;
use serde::Serialize;
use sysinfo::{Disks, System};
use crate::os_support;
use crate::state::{AppState, blocking_exec, conn_for};

#[derive(Serialize)]
pub(crate) struct CpuInfo {
    pub(crate) name: String,
    pub(crate) usage: f32,
}

#[derive(Serialize)]
pub(crate) struct DiskInfo {
    pub(crate) name: String,
    pub(crate) mount: String,
    pub(crate) total: u64,
    pub(crate) available: u64,
    pub(crate) usage_pct: f32,
}

#[derive(Serialize)]
pub(crate) struct LocalStats {
    pub(crate) os: String,
    pub(crate) uptime: u64,
    pub(crate) cpus: Vec<CpuInfo>,
    pub(crate) memory_total: u64,
    pub(crate) memory_used: u64,
    pub(crate) memory_pct: f32,
    pub(crate) disks: Vec<DiskInfo>,
}

#[tauri::command]
pub(crate) async fn get_local_stats(state: State<'_, AppState>) -> Result<LocalStats, String> {
    tokio::task::block_in_place(|| -> Result<LocalStats, String> {
    let mut sys = state.system.lock().unwrap_or_else(|p: std::sync::PoisonError<_>| p.into_inner());
    // Only refresh what the dashboard needs — refresh_all() scans every process
    // which is extremely slow on Windows (WMI/perf counters)
    sys.refresh_cpu_usage();
    sys.refresh_memory();

    let cpus: Vec<CpuInfo> = sys.cpus().iter().map(|cpu| {
        CpuInfo {
            name: cpu.name().to_string(),
            usage: cpu.cpu_usage(),
        }
    }).collect();

    let memory_total = sys.total_memory();
    let memory_used = sys.used_memory();
    let memory_pct = if memory_total > 0 {
        (memory_used as f32 / memory_total as f32) * 100.0
    } else {
        0.0
    };

    let disks_info = Disks::new_with_refreshed_list();
    let disks: Vec<DiskInfo> = disks_info.iter().map(|disk| {
        let total = disk.total_space();
        let available = disk.available_space();
        let used = total - available;
        DiskInfo {
            name: disk.name().to_string_lossy().to_string(),
            mount: disk.mount_point().to_string_lossy().to_string(),
            total,
            available,
            usage_pct: if total > 0 { (used as f32 / total as f32) * 100.0 } else { 0.0 },
        }
    }).collect();

    Ok(LocalStats {
        os: System::name().unwrap_or_else(|| "Unknown".into()),
        uptime: System::uptime(),
        cpus,
        memory_total,
        memory_used,
        memory_pct,
        disks,
    })
    }) // block_in_place
}

#[tauri::command]
pub(crate) async fn get_system_metadata(state: State<'_, AppState>, session_id: String) -> Result<serde_json::Value, String> {
    let conn = conn_for(&state, &session_id)?;
    tokio::task::block_in_place(|| {
        // Detect package manager
        let manager = os_support::detect_package_manager(blocking_exec(&conn));
        let manager_name = manager.as_ref().map(|m| m.name().to_string()).unwrap_or_else(|| "Unknown".to_string());
        let has_manager = manager.is_some();

        Ok(serde_json::json!({
            "manager": manager_name,
            "has_manager": has_manager,
            "needs_root": manager.as_ref().is_some_and(|m| m.needs_root()),
        }))
    })
}

#[tauri::command]
pub(crate) async fn get_package_updates(state: State<'_, AppState>, session_id: String) -> Result<Vec<os_support::PackageInfo>, String> {
    let conn = conn_for(&state, &session_id)?;
    let manager = tokio::task::block_in_place(|| os_support::detect_package_manager(blocking_exec(&conn)))
        .ok_or_else(|| "No supported package manager detected on this host".to_string())?;

    // 1. Refresh. It only re-reads package indexes, so it is not confirmed.
    if manager.needs_root() {
        conn.exec_command_sudo_read(manager.update_cmd()).await?;
    } else {
        conn.exec_command(manager.update_cmd()).await?;
    }

    // 2. List
    let output = conn.exec_command(manager.list_upgradable_cmd()).await?;

    // 3. Parse
    Ok(manager.parse_upgradable(&output))
}

#[tauri::command]
pub(crate) async fn perform_package_upgrade(state: State<'_, AppState>, session_id: String) -> Result<String, String> {
    let conn = conn_for(&state, &session_id)?;
    let manager = tokio::task::block_in_place(|| os_support::detect_package_manager(blocking_exec(&conn)))
        .ok_or_else(|| "No supported package manager detected on this host".to_string())?;

    if manager.needs_root() {
        let label = format!("Upgrade all packages with {}", manager.name());
        conn.exec_command_sudo_as(manager.upgrade_cmd(), &label).await
    } else {
        conn.exec_command(manager.upgrade_cmd()).await
    }
}

/// Processes on the host, parsed per OS (see `os_support::processes`).
#[tauri::command]
pub(crate) async fn list_processes(state: State<'_, AppState>, session_id: String) -> Result<Vec<os_support::processes::ProcessEntry>, String> {
    let conn = conn_for(&state, &session_id)?;
    let out = conn.exec_command_auto_read(&os_support::processes::list_cmd(conn.remote_os)).await?;
    Ok(os_support::processes::parse(conn.remote_os, &out))
}

/// Force-kill one process, after the user confirms. The PID is a `u32`, so
/// nothing user-typed reaches the remote shell.
#[tauri::command]
pub(crate) async fn kill_process(state: State<'_, AppState>, session_id: String, pid: u32) -> Result<(), String> {
    let conn = conn_for(&state, &session_id)?;
    conn.exec_command_confirmed(&os_support::processes::kill_cmd(conn.remote_os, pid), &format!("Force-kill process {pid}"))
        .await?;
    Ok(())
}

/// Listening TCP ports. Elevated first so root-owned sockets show their PID
/// (needed for Close Port); falls back to an unprivileged scan when sudo is
/// unavailable, in which case other users' process names are missing.
#[tauri::command]
pub(crate) async fn list_listening_ports(state: State<'_, AppState>, session_id: String) -> Result<Vec<os_support::ports::PortEntry>, String> {
    let conn = conn_for(&state, &session_id)?;
    let cmd = os_support::ports::list_cmd(conn.remote_os);
    let out = match conn.exec_command_sudo_read(&cmd).await {
        Ok(out) => out,
        Err(_) => conn.exec_command(&cmd).await?,
    };
    Ok(os_support::ports::parse(conn.remote_os, &out))
}

#[tauri::command]
pub(crate) async fn get_standard_metrics(state: State<'_, AppState>, session_id: String) -> Result<os_support::SystemMetrics, String> {
    let conn = conn_for(&state, &session_id)?;
    let monitor = os_support::get_monitor(conn.remote_os);
    let output = conn.exec_command(&monitor.gather_stats_cmd()).await?;
    monitor.parse_stats(&output)
}
