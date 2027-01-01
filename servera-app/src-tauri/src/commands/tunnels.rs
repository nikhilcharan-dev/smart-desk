//! SSH tunnels and saved gateways.

use tauri::{AppHandle, State};
use serde::Serialize;
use crate::profile_manager;
use crate::russh_tunnel;
use crate::ssh_config;
use crate::wireguard;
use crate::profile_manager::ProfileManager;
use crate::russh_client::{DialTarget, RusshExecConn};
use crate::state::AppState;
use super::session::SessionDial;

#[derive(Serialize, Clone)]
pub(crate) struct TunnelInfo {
    pub(crate) id: String,
    pub(crate) tunnel_type: String,
    pub(crate) local_port: u16,
    pub(crate) remote_host: String,
    pub(crate) remote_port: u16,
}

impl TunnelInfo {
    pub(crate) fn of(id: &str, t: &russh_tunnel::RusshTunnel) -> Self {
        Self {
            id: id.to_string(),
            tunnel_type: t.tunnel_type.clone(),
            local_port: t.local_port,
            remote_host: t.remote_host.clone(),
            remote_port: t.remote_port,
        }
    }
}

#[tauri::command]
pub(crate) async fn create_tunnel(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: String,
    tunnel_id: String,
    tunnel_type: String,
    local_port: u16,
    remote_host: Option<String>,
    remote_port: Option<u16>,
    ip: String,
    user: String,
    port: u16,
    password: Option<String>,
    private_key: Option<String>,
    proxy_jump: Option<String>,
    profile_id: Option<String>,
) -> Result<TunnelInfo, String> {
    let dial = tokio::task::block_in_place(|| -> Result<SessionDial, String> {
        // When opening a tunnel for a saved profile, resolve credentials
        // server-side rather than trusting whatever the frontend has in
        // memory — profile connections never expose the keyring password
        // to the UI, so a password passed in for a profile session is
        // always empty and would fail auth.
        let (ip, user, port, password, private_key, proxy_jump, wg_mode) = if let Some(pid) = &profile_id {
            let mgr = ProfileManager::new(&app);
            let profiles = mgr.load()?;
            let profile = profiles.iter().find(|p| &p.id == pid).cloned()
                .ok_or_else(|| "Profile not found".to_string())?;
            let key_user = format!("profile:{}", profile.id);
            let pw = profile_manager::get_password("servera", &key_user).ok();
            (profile.ip, profile.user, profile.port, pw, profile.private_key_path, profile.proxy_jump, profile.wg_mode)
        } else {
            (ip, user, port, password, private_key, proxy_jump, None)
        };

        let (dial_ip, dial_port, dial_jump) = wireguard::resolve_first_hop(
            &app, &state.wireguard, &ip, port, proxy_jump.as_deref(), wg_mode.as_deref(),
        )?;
        Ok(SessionDial {
            ip: dial_ip,
            port: dial_port,
            user,
            password,
            private_key,
            jump: dial_jump,
            remote_os: None,
            sudo_password: None,
            profile_id: None,
        })
    })?;

    // A tunnel is more channels on a connection. If this session already has
    // one to the target, use it; `dial_matches` guards against reusing it for
    // a different host, since `session_id` alone doesn't guarantee the
    // caller's ip/user/port agree with what that connection dialed. Otherwise
    // (a saved gateway tunnel has no session of its own) dial one for the
    // tunnel, which the tunnel then keeps alive.
    let conn = match state.get_conn(&session_id).filter(|c| c.dial_matches(&dial.ip, dial.port, &dial.user)) {
        Some(conn) => conn,
        None => {
            let target = DialTarget {
                ip: &dial.ip,
                port: dial.port,
                user: &dial.user,
                password: dial.password.as_deref(),
                private_key: dial.private_key.as_deref(),
                proxy_jump: dial.jump.as_deref(),
            };
            RusshExecConn::dial(&target, &app, &session_id, None, false).await?
        }
    };

    let (handle, remote_forwards, owner) = conn.tunnel_handle();
    let started = match tunnel_type.as_str() {
        "local" => {
            let rh = remote_host.as_deref().unwrap_or("127.0.0.1");
            let rp = remote_port.unwrap_or(80);
            russh_tunnel::start_local_forward(handle, local_port, rh, rp).await
        }
        "dynamic" => russh_tunnel::start_dynamic_forward(handle, local_port).await,
        "remote" => {
            let lh = remote_host.as_deref().unwrap_or("127.0.0.1");
            let lp = remote_port.unwrap_or(80);
            russh_tunnel::start_remote_forward(handle, remote_forwards, local_port, lh, lp).await
        }
        other => return Err(format!("Unknown tunnel type: {}", other)),
    };
    let mut tunnel = started.map_err(|e| e.to_string())?;
    tunnel.keep_alive(owner);

    let info = TunnelInfo::of(&tunnel_id, &tunnel);
    state.russh_tunnels.lock().unwrap_or_else(|p| p.into_inner()).insert(tunnel_id, tunnel);
    Ok(info)
}

#[tauri::command]
pub(crate) fn close_tunnel(state: State<'_, AppState>, tunnel_id: String) -> Result<(), String> {
    // Dropping the tunnel stops it — see RusshTunnel's Drop impl.
    match state.russh_tunnels.lock().unwrap_or_else(|p| p.into_inner()).remove(&tunnel_id) {
        Some(_) => Ok(()),
        None => Err("Tunnel not found".into()),
    }
}

#[tauri::command]
pub(crate) fn get_active_tunnels(state: State<'_, AppState>) -> Vec<TunnelInfo> {
    let tunnels = state.russh_tunnels.lock().unwrap_or_else(|p| p.into_inner());
    let mut infos: Vec<TunnelInfo> = tunnels.iter().map(|(id, t)| TunnelInfo::of(id, t)).collect();
    drop(tunnels);

    // The WireGuard gateway shows up as a synthetic tunnel; the id embeds the
    // endpoint host so profile-matching in the frontend works unchanged.
    if let Some(status) = wireguard::get_status(&state.wireguard) {
        let endpoint_host = status.endpoint.split(':').next().unwrap_or(&status.endpoint);
        let endpoint_port = status.endpoint.split(':').nth(1).and_then(|p| p.parse().ok()).unwrap_or(51820);
        infos.push(TunnelInfo {
            id: format!("wg-{}", endpoint_host),
            tunnel_type: "wireguard".to_string(),
            local_port: 0,
            remote_host: endpoint_host.to_string(),
            remote_port: endpoint_port,
        });
    }
    infos
}

#[tauri::command]
pub(crate) async fn stop_all_tunnels(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    // Dropping each value stops it — see RusshTunnel's Drop impl.
    state.russh_tunnels.lock().unwrap_or_else(|p| p.into_inner()).clear();
    wireguard::stop_gateway(&app, &state.wireguard);
    Ok(())
}

#[tauri::command]
pub(crate) async fn start_gateway_from_profile(
    app: AppHandle,
    state: State<'_, AppState>,
    profile_id: String
) -> Result<usize, String> {
    // 1. Stop all existing tunnels first (Solo Mode)
    let _ = stop_all_tunnels(app.clone(), state.clone()).await;

    let mgr = ProfileManager::new(&app);
    let profiles = mgr.load()?;
    let profile = profiles.iter().find(|p| p.id == profile_id).cloned()
        .ok_or_else(|| "Profile not found".to_string())?;

    let mut started = 0;

    // Handle WireGuard
    if let Some(wg) = profile.wg_config.clone() {
        let private_key = profile_manager::get_password("servera-wireguard", &profile.id)
            .ok()
            .or_else(|| wg.private_key.clone())
            .ok_or_else(|| "No WireGuard private key stored for this gateway — re-import the .conf file".to_string())?;
        let psk = profile_manager::get_password("servera-wireguard-psk", &profile.id).ok();

        let mut wg = wg;
        if psk.is_some() {
            wg.preshared_key = psk;
        }

        let payload = tokio::task::block_in_place(|| {
            wireguard::start_gateway(
                &app,
                &state.wireguard,
                Some(profile.id.clone()),
                &wg,
                &private_key,
                &profiles,
            )
        })?;
        return Ok(payload.forwards.len().max(1));
    }

    // Handle SSH Tunnels
    if let Some(tunnels) = profile.tunnels {
        // Try to get password from keyring if needed
        let key_user = format!("profile:{}", profile.id);
        let password = crate::profile_manager::get_password("servera", &key_user).ok();

        for fw in tunnels {
            let tunnel_id = format!("saved-{}-{}", fw.local_port, profile.ip);
            let tunnel_type = if fw.is_remote { "remote" } else { "local" };
            
            create_tunnel(
                app.clone(),
                state.clone(),
                "gateway-saved".to_string(),
                tunnel_id,
                tunnel_type.to_string(),
                fw.local_port,
                Some(fw.remote_host),
                Some(fw.remote_port),
                profile.ip.clone(),
                profile.user.clone(),
                profile.port,
                password.clone(),
                profile.private_key_path.clone(),
                profile.proxy_jump.clone(),
                Some(profile.id.clone())
            ).await?;
            started += 1;
        }
    }

    Ok(started)
}

#[tauri::command]
pub(crate) async fn start_tunnels_from_entry(
    app: AppHandle,
    state: State<'_, AppState>,
    entry: ssh_config::parser::SshConfigEntry
) -> Result<usize, String> {
    let mut started = 0;

    if entry.is_wireguard {
        if let Some(wg) = entry.wg_config {
            let private_key = wg.private_key.clone()
                .ok_or_else(|| "The WireGuard config has no PrivateKey".to_string())?;
            let seeds = ProfileManager::new(&app).load().unwrap_or_default();
            let payload = tokio::task::block_in_place(|| {
                wireguard::start_gateway(&app, &state.wireguard, None, &wg, &private_key, &seeds)
            })?;
            return Ok(payload.forwards.len().max(1));
        }
        return Ok(started);
    }

    let ip = entry.hostname.clone().ok_or("No hostname in entry")?;
    let user = entry.user.clone().unwrap_or_else(|| "root".to_string());
    let port = entry.port.unwrap_or(22);

    for fw in entry.local_forwards {
        create_tunnel(
            app.clone(), state.clone(), "gateway-import".to_string(),
            format!("auto-L-{}-{}", fw.local_port, ip), "local".to_string(),
            fw.local_port, Some(fw.remote_host), Some(fw.remote_port),
            ip.clone(), user.clone(), port, None, None, entry.proxy_jump.clone(), None
        ).await?;
        started += 1;
    }

    for fw in entry.remote_forwards {
        create_tunnel(
            app.clone(), state.clone(), "gateway-import".to_string(),
            format!("auto-R-{}-{}", fw.remote_port, ip), "remote".to_string(),
            fw.local_port, Some(fw.remote_host), Some(fw.remote_port),
            ip.clone(), user.clone(), port, None, None, entry.proxy_jump.clone(), None
        ).await?;
        started += 1;
    }

    Ok(started)
}
