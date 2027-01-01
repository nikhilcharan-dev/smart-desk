//! Saved profiles and connecting to one.

use tauri::{AppHandle, State};
use crate::profile_manager;
use crate::ssh_client;
use crate::wireguard;
use crate::profile_manager::{Profile, ProfileManager};
use crate::state::{AppState, AutoTrustGuard};
use super::session::{SessionDial, open_session};


#[tauri::command]
pub(crate) fn save_profile(app: AppHandle, profile: Profile, password: Option<String>, sudo_password: Option<String>) -> Result<(), String> {
    let mgr = ProfileManager::new(&app);
    let mut profiles = mgr.load()?;

    if let Some(idx) = profiles.iter().position(|p| p.id == profile.id) {
        profiles[idx] = profile.clone();
    } else {
        profiles.push(profile.clone());
    }

    mgr.save(profiles)?;

    let key_user = format!("profile:{}", profile.id);
    if let Some(pwd) = password {
        profile_manager::save_password("servera", &key_user, &pwd)?;
    }

    // Sudo password lives only in the keyring under a separate service, never in
    // profiles.json. An empty string is a clear-request (delete the entry); a
    // None means "unchanged" so editing other fields does not wipe it.
    match sudo_password {
        Some(pwd) if pwd.is_empty() => {
            let _ = profile_manager::delete_password("servera-sudo", &key_user);
        }
        Some(pwd) => {
            profile_manager::save_password("servera-sudo", &key_user, &pwd)?;
        }
        None => {}
    }

    Ok(())
}

/// Report whether a sudo password is stored for this profile, so the edit form
/// can show "set" vs "not set" without ever exposing the value itself.
#[tauri::command(async)]
pub(crate) fn has_sudo_password(id: String) -> bool {
    let key_user = format!("profile:{}", id);
    profile_manager::get_password("servera-sudo", &key_user).is_ok()
}

#[tauri::command(async)]
pub(crate) fn load_profiles(app: AppHandle) -> Result<Vec<Profile>, String> {
    ProfileManager::new(&app).load()
}

#[tauri::command]
pub(crate) fn delete_profile(app: AppHandle, id: String) -> Result<(), String> {
    let mgr = ProfileManager::new(&app);
    let mut profiles = mgr.load()?;
    profiles.retain(|p| p.id != id);
    mgr.save(profiles)?;

    let key_user = format!("profile:{}", id);
    let _ = profile_manager::delete_password("servera", &key_user);
    let _ = profile_manager::delete_password("servera-sudo", &key_user);
    let _ = profile_manager::delete_password("servera-wireguard", &id);
    let _ = profile_manager::delete_password("servera-wireguard-psk", &id);
    Ok(())
}

#[tauri::command]
pub(crate) fn set_profile_default_path(app: AppHandle, id: String, mode: String, path: String) -> Result<(), String> {
    let mgr = ProfileManager::new(&app);
    let mut profiles = mgr.load()?;
    let profile = profiles.iter_mut().find(|p| p.id == id).ok_or("Profile not found")?;
    if mode == "local" {
        profile.default_local_path = Some(path);
    } else {
        profile.default_remote_path = Some(path);
    }
    mgr.save(profiles)
}

#[tauri::command]
pub(crate) async fn connect_to_profile(
    app: AppHandle,
    state: State<'_, AppState>,
    profile_id: String,
    session_id: String,
    primary: Option<bool>,
) -> Result<String, String> {
    // The user vouched for this host by saving it as a profile, so trust an
    // unknown host key on first sight instead of prompting. The guard clears
    // the flag when the dial finishes or bails out. A *changed* key is still
    // hard-refused, and ad-hoc/Quick-Connect dials still get the prompt.
    state.set_auto_trust(&session_id, true);
    let _trust_guard = AutoTrustGuard { state: state.inner(), id: session_id.clone() };

    // The keyring and the WireGuard resolver are synchronous.
    let dial = tokio::task::block_in_place(|| -> Result<SessionDial, String> {
        let mgr = ProfileManager::new(&app);
        let profiles = mgr.load()?;
        let profile = profiles.iter().find(|p| p.id == profile_id).ok_or("Profile not found")?;

        let key_user = format!("profile:{}", profile_id);
        let password = profile_manager::get_password("servera", &key_user).ok();

        if password.is_none() && profile.private_key_path.is_none() {
            return Err("Password not found and no private key provided".to_string());
        }

        let (dial_ip, dial_port, dial_jump) = wireguard::resolve_first_hop(
            &app,
            &state.wireguard,
            &profile.ip,
            profile.port,
            profile.proxy_jump.as_deref(),
            profile.wg_mode.as_deref(),
        )?;

        Ok(SessionDial {
            ip: dial_ip,
            port: dial_port,
            user: profile.user.clone(),
            password,
            private_key: profile.private_key_path.clone(),
            jump: dial_jump,
            remote_os: profile.remote_os.as_ref().map(|s| ssh_client::RemoteOs::from_str(s)),
            sudo_password: profile_manager::get_password("servera-sudo", &key_user).ok(),
            profile_id: Some(profile_id.clone()),
        })
    })?;

    let primary = primary != Some(false);
    let (fingerprint, detected_os) = open_session(&state, &app, &session_id, &dial, primary).await?;

    // Remember a freshly detected OS so the next connection skips the probe.
    // Re-read the profiles rather than writing back the ones loaded before the
    // dial, which could undo an edit made while it was in progress.
    if primary && dial.remote_os.is_none() {
        let mgr = ProfileManager::new(&app);
        if let Ok(mut profiles) = mgr.load() {
            if let Some(profile) = profiles.iter_mut().find(|p| p.id == profile_id) {
                profile.remote_os = Some(detected_os.as_str().to_string());
                let _ = mgr.save(profiles);
            }
        }
    }
    Ok(fingerprint)
}
