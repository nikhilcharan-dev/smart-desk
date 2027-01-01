//! Files on this machine.

use tauri::State;
use sysinfo::Disks;
use crate::local_ops;
use crate::ssh_client;
use crate::state::AppState;

#[tauri::command]
pub(crate) async fn check_path_exists(state: State<'_, AppState>, session_id: Option<String>, mode: String, path: String) -> Result<bool, String> {
    if mode == "local" {
        return Ok(std::path::Path::new(&path).exists());
    }
    match session_id.and_then(|sid| state.get_conn(&sid)) {
        Some(conn) => Ok(conn.sftp_exists(&path).await),
        None => Ok(false),
    }
}

#[tauri::command(async)]
pub(crate) fn local_read_file(path: String) -> Result<tauri::ipc::Response, String> {
    local_ops::read_capped(&path, ssh_client::MAX_EDIT_BYTES).map(tauri::ipc::Response::new)
}

#[tauri::command(async)]
pub(crate) fn local_write_file(path: String, content: Vec<u8>) -> Result<(), String> {
    local_ops::write_atomic(&path, &content)
}

#[tauri::command(async)]
pub(crate) fn local_list_files(path: String) -> Result<Vec<ssh_client::FileNode>, String> {
    use std::fs;

    if path.is_empty() {
        if cfg!(target_os = "windows") {
            let disks = Disks::new_with_refreshed_list();
            let mut entries = Vec::new();
            for disk in &disks {
                let mount = disk.mount_point().to_string_lossy().to_string();
                entries.push(ssh_client::FileNode {
                    name: mount.clone(),
                    path: mount,
                    is_dir: true,
                    size: disk.available_space(),
                });
            }
            return Ok(entries);
        }
    }

    let dir_path = if path.is_empty() {
        if cfg!(target_os = "windows") {
            std::path::PathBuf::from("C:\\")
        } else {
            std::path::PathBuf::from("/")
        }
    } else {
        std::path::PathBuf::from(path)
    };

    let mut entries = Vec::new();
    let read_dir = fs::read_dir(&dir_path).map_err(|e| e.to_string())?;

    for entry in read_dir {
        let entry = entry.map_err(|e| e.to_string())?;
        let metadata = entry.metadata().map_err(|e| e.to_string())?;
        let file_name = entry.file_name().to_string_lossy().to_string();

        entries.push(ssh_client::FileNode {
            name: file_name,
            path: entry.path().to_string_lossy().to_string(),
            is_dir: metadata.is_dir(),
            size: metadata.len(),
        });
    }

    entries.sort_by(|a, b| {
        if a.is_dir == b.is_dir {
            a.name.to_lowercase().cmp(&b.name.to_lowercase())
        } else if a.is_dir {
            std::cmp::Ordering::Less
        } else {
            std::cmp::Ordering::Greater
        }
    });

    Ok(entries)
}

#[tauri::command(async)]
pub(crate) fn local_create_dir(path: String) -> Result<(), String> {
    std::fs::create_dir_all(path).map_err(|e| e.to_string())
}

#[tauri::command(async)]
pub(crate) fn local_create_file(path: String) -> Result<(), String> {
    std::fs::File::create(path).map_err(|e| e.to_string()).map(|_| ())
}

#[tauri::command(async)]
pub(crate) fn local_delete(path: String, is_dir: bool) -> Result<(), String> {
    if is_dir {
        std::fs::remove_dir_all(&path).map_err(|e| e.to_string())
    } else {
        std::fs::remove_file(&path).map_err(|e| e.to_string())
    }
}

#[tauri::command(async)]
pub(crate) fn local_rename(old_path: String, new_path: String) -> Result<(), String> {
    std::fs::rename(old_path, new_path).map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn local_zip(src: String, dest: String) -> Result<(), String> {
    local_ops::create_zip(&src, &dest)
}

#[tauri::command]
pub(crate) async fn local_unzip(src: String, dest: String) -> Result<(), String> {
    local_ops::extract_zip(&src, &dest)
}
