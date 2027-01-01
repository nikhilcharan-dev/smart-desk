//! One command across many hosts.

use tauri::{AppHandle, Manager};
use serde::Serialize;
use crate::profile_manager;
use crate::wireguard;
use crate::profile_manager::{Profile, ProfileManager};
use crate::russh_client::{DialTarget, RusshExecConn};
use crate::state::AppState;

#[derive(Serialize, Clone)]
pub(crate) struct FleetResult {
    pub(crate) profile_id: String,
    pub(crate) profile_name: String,
    pub(crate) host: String,
    pub(crate) output: String,
    pub(crate) success: bool,
    pub(crate) duration_ms: u64,
}

/// Run `cmd` on one profile's host over a connection dialed just for it.
pub(crate) async fn fleet_run_one(app: AppHandle, profile: Profile, cmd: String) -> FleetResult {
    let start = std::time::Instant::now();
    let profile_name = if profile.name.is_empty() {
        format!("{}@{}", profile.user, profile.ip)
    } else {
        profile.name.clone()
    };
    let host = format!("{}@{}:{}", profile.user, profile.ip, profile.port);
    let failed = |output: String| FleetResult {
        profile_id: profile.id.clone(),
        profile_name: profile_name.clone(),
        host: host.clone(),
        output,
        success: false,
        duration_ms: start.elapsed().as_millis() as u64,
    };

    let key_user = format!("profile:{}", profile.id);
    let password = profile_manager::get_password("servera", &key_user).ok();

    let state = app.state::<AppState>();
    let (dial_ip, dial_port, dial_jump) = match tokio::task::block_in_place(|| {
        wireguard::resolve_first_hop(
            &app,
            &state.wireguard,
            &profile.ip,
            profile.port,
            profile.proxy_jump.as_deref(),
            profile.wg_mode.as_deref(),
        )
    }) {
        Ok(resolved) => resolved,
        Err(e) => return failed(format!("Connection failed: {}", e)),
    };

    let session_id = format!("fleet-{}", uuid::Uuid::new_v4());
    let target = DialTarget {
        ip: &dial_ip,
        port: dial_port,
        user: &profile.user,
        password: password.as_deref(),
        private_key: profile.private_key_path.as_deref(),
        proxy_jump: dial_jump.as_deref(),
    };
    let conn = match RusshExecConn::dial(&target, &app, &session_id, None, false).await {
        Ok(conn) => conn,
        Err(e) => return failed(format!("Connection failed: {}", e)),
    };

    // Report the real command outcome instead of a blanket success — a
    // command that failed on a host now shows red.
    let (output, success) = match conn.exec_command(&cmd).await {
        Ok(out) => (out, true),
        Err(e) => (e, false),
    };
    FleetResult {
        profile_id: profile.id.clone(),
        profile_name,
        host,
        output,
        success,
        duration_ms: start.elapsed().as_millis() as u64,
    }
}

#[tauri::command]
pub(crate) async fn fleet_run_command(
    app: AppHandle,
    profile_ids: Vec<String>,
    command: String,
) -> Result<Vec<FleetResult>, String> {
    let mgr = ProfileManager::new(&app);
    let profiles = mgr.load()?;

    let mut handles = Vec::new();

    for pid in profile_ids {
        let profile = profiles.iter().find(|p| p.id == pid).cloned();
        let cmd = command.clone();
        let app_clone = app.clone();

        handles.push(tokio::spawn(async move {
            match profile {
                Some(profile) => fleet_run_one(app_clone, profile, cmd).await,
                None => FleetResult {
                    profile_id: pid,
                    profile_name: "Unknown".into(),
                    host: "".into(),
                    output: "Profile not found".into(),
                    success: false,
                    duration_ms: 0,
                },
            }
        }));
    }

    let mut results = Vec::new();
    for handle in handles {
        match handle.await {
            Ok(r) => results.push(r),
            Err(e) => results.push(FleetResult {
                profile_id: "".into(),
                profile_name: "".into(),
                host: "".into(),
                output: format!("Task error: {}", e),
                success: false,
                duration_ms: 0,
            }),
        }
    }
    Ok(results)
}
