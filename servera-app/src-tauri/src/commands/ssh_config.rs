//! Import from `~/.ssh/config` and WireGuard files.

use tauri::AppHandle;
use crate::ssh_config;
use crate::profile_manager::ProfileManager;

#[tauri::command(async)]
pub(crate) fn detect_ssh_config_path() -> ssh_config::DetectResult {
    ssh_config::resolver::detect_ssh_config()
}

#[tauri::command(async)]
pub(crate) fn parse_ssh_config(path: String) -> Result<Vec<ssh_config::parser::SshConfigEntry>, String> {
    let mut seen = Vec::new();
    let entries = ssh_config::parser::parse_ssh_config(std::path::Path::new(&path), &mut seen)?;
    
    // Filter out pure wildcard entries if that's all we have, or if we want to check for WG
    if entries.iter().all(|e| e.is_wildcard && e.hostname.is_none()) {
        if let Ok(Some(wg)) = ssh_config::wireguard::parse_wireguard_config(std::path::Path::new(&path)) {
            let mut wg_entry = ssh_config::parser::SshConfigEntry::default();
            wg_entry.host_patterns = vec![format!("WireGuard: {}", wg.endpoint)];
            // Extract IP/Host from endpoint (host:port)
            wg_entry.hostname = Some(wg.endpoint.split(':').next().unwrap_or(&wg.endpoint).to_string());
            wg_entry.is_wireguard = true;
            wg_entry.wg_config = Some(wg);
            return Ok(vec![wg_entry]);
        }
    }
    
    Ok(entries)
}

#[tauri::command]
pub(crate) fn import_ssh_profiles(app: AppHandle, entries: Vec<ssh_config::parser::SshConfigEntry>) -> Result<ssh_config::ImportResult, String> {
    let mgr = ProfileManager::new(&app);
    let mut existing_profiles = mgr.load()?;
    let mut imported = 0;
    let mut skipped = 0;
    let errors = Vec::new();

    for entry in entries {
        let new_profiles = ssh_config::mapper::map_entry_to_profile(&entry);
        for p in new_profiles {
            // Check for duplicates by IP and User
            if existing_profiles.iter().any(|ep| ep.ip == p.ip && ep.user == p.user) {
                skipped += 1;
                continue;
            }
            existing_profiles.push(p);
            imported += 1;
        }
    }

    mgr.save(existing_profiles)?;
    Ok(ssh_config::ImportResult {
        imported,
        skipped,
        errors,
    })
}
