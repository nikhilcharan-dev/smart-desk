//! Saved commands, kept on disk.

use tauri::{AppHandle, Manager};

#[tauri::command(async)]
pub(crate) fn load_snippets(app: AppHandle) -> Result<String, String> {
    let config_dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    let snippets_path = config_dir.join("snippets.json");
    if snippets_path.exists() {
        std::fs::read_to_string(snippets_path).map_err(|e| e.to_string())
    } else {
        Ok("[]".to_string())
    }
}

#[tauri::command]
pub(crate) fn save_snippets(app: AppHandle, content: String) -> Result<(), String> {
    let config_dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&config_dir).map_err(|e| e.to_string())?;
    let snippets_path = config_dir.join("snippets.json");
    std::fs::write(snippets_path, content).map_err(|e| e.to_string())
}
