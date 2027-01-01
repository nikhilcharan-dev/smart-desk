//! VS Code Remote.

use tauri::AppHandle;
use crate::vscode_remote;
use crate::profile_manager::ProfileManager;

#[tauri::command(async)]
pub(crate) fn check_vscode_cli() -> bool {
    vscode_remote::check_vscode_cli()
}

#[tauri::command(async)]
pub(crate) fn ensure_remote_ssh_extension() -> Result<bool, String> {
    vscode_remote::ensure_remote_ssh_extension()
}

#[tauri::command(async)]
pub(crate) fn ensure_ssh_config_host(app: AppHandle, profile_id: String) -> Result<String, String> {
    let mgr = ProfileManager::new(&app);
    let profiles = mgr.load()?;
    let profile = profiles
        .iter()
        .find(|p| p.id == profile_id)
        .ok_or_else(|| "Profile not found".to_string())?;
    vscode_remote::ensure_ssh_config_host(profile)
}

#[tauri::command(async)]
pub(crate) fn open_vscode_remote(alias: String, path: String) -> Result<(), String> {
    vscode_remote::open_vscode_remote(&alias, &path)
}
