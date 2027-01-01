//! Secrets Vault.

use tauri::AppHandle;
use crate::vault;

#[tauri::command(async)]
pub(crate) fn vault_load_items(app: AppHandle) -> Result<Vec<vault::VaultItem>, String> {
    let mgr = vault::VaultManager::new(&app);
    mgr.load_items()
}

#[tauri::command]
pub(crate) fn vault_save_item(app: AppHandle, item: vault::VaultItem) -> Result<vault::VaultItem, String> {
    let mgr = vault::VaultManager::new(&app);
    mgr.save_item(item)
}

#[tauri::command]
pub(crate) fn vault_delete_item(app: AppHandle, id: String) -> Result<(), String> {
    let mgr = vault::VaultManager::new(&app);
    mgr.delete_item(&id)
}

#[tauri::command]
pub(crate) fn vault_touch_item(app: AppHandle, id: String) -> Result<(), String> {
    let mgr = vault::VaultManager::new(&app);
    mgr.touch_item(&id)
}

#[tauri::command(async)]
pub(crate) fn vault_export_backup(app: AppHandle) -> Result<String, String> {
    let mgr = vault::VaultManager::new(&app);
    mgr.export_backup()
}

#[tauri::command]
pub(crate) fn vault_import_backup(app: AppHandle, json_data: String) -> Result<usize, String> {
    let mgr = vault::VaultManager::new(&app);
    mgr.import_backup(&json_data)
}
