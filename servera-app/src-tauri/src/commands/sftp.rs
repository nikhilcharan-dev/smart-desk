//! Files on the server.

use tauri::State;
use crate::ssh_client;
use crate::state::{AppState, conn_for};

#[tauri::command]
pub(crate) async fn sftp_list(state: State<'_, AppState>, session_id: String, path: String) -> Result<Vec<ssh_client::FileNode>, String> {
    conn_for(&state, &session_id)?.sftp_list(&path).await
}

#[tauri::command]
pub(crate) async fn sftp_search(state: State<'_, AppState>, session_id: String, path: String, query: String) -> Result<Vec<ssh_client::FileNode>, String> {
    conn_for(&state, &session_id)?.sftp_search(&path, &query).await
}

#[tauri::command]
pub(crate) async fn sftp_read(state: State<'_, AppState>, session_id: String, path: String) -> Result<tauri::ipc::Response, String> {
    // Raw bytes (an ArrayBuffer in the UI): a `Vec<u8>` crosses as a JSON array
    // of numbers, several times the size of the file.
    conn_for(&state, &session_id)?.sftp_read(&path).await.map(tauri::ipc::Response::new)
}

#[tauri::command]
pub(crate) async fn sftp_write(state: State<'_, AppState>, session_id: String, path: String, content: Vec<u8>) -> Result<(), String> {
    conn_for(&state, &session_id)?.sftp_write(&path, &content).await
}

#[tauri::command]
pub(crate) async fn sftp_write_sudo(state: State<'_, AppState>, session_id: String, path: String, content: Vec<u8>) -> Result<(), String> {
    conn_for(&state, &session_id)?.sftp_write_sudo(&path, &content).await
}

#[tauri::command]
pub(crate) async fn sftp_upload(app: tauri::AppHandle, state: State<'_, AppState>, session_id: String, local_path: String, remote_path: String) -> Result<(), String> {
    conn_for(&state, &session_id)?.sftp_upload(&app, &local_path, &remote_path).await
}

#[tauri::command]
pub(crate) async fn sftp_upload_sudo(app: tauri::AppHandle, state: State<'_, AppState>, session_id: String, local_path: String, remote_path: String) -> Result<(), String> {
    conn_for(&state, &session_id)?.sftp_upload_sudo(&app, &local_path, &remote_path).await
}

#[tauri::command]
pub(crate) async fn sftp_download(app: tauri::AppHandle, state: State<'_, AppState>, session_id: String, remote_path: String, local_path: String) -> Result<(), String> {
    conn_for(&state, &session_id)?.sftp_download(&app, &remote_path, &local_path).await
}

#[tauri::command]
pub(crate) async fn sftp_create_dir(state: State<'_, AppState>, session_id: String, path: String) -> Result<(), String> {
    conn_for(&state, &session_id)?.sftp_create_dir(&path).await
}

#[tauri::command]
pub(crate) async fn sftp_create_file(state: State<'_, AppState>, session_id: String, path: String) -> Result<(), String> {
    conn_for(&state, &session_id)?.sftp_create_file(&path).await
}

#[tauri::command]
pub(crate) async fn sftp_delete(state: State<'_, AppState>, session_id: String, path: String, is_dir: bool) -> Result<(), String> {
    conn_for(&state, &session_id)?.sftp_delete(&path, is_dir).await
}

#[tauri::command]
pub(crate) async fn sftp_delete_sudo(state: State<'_, AppState>, session_id: String, path: String, is_dir: bool) -> Result<(), String> {
    conn_for(&state, &session_id)?.sftp_delete_sudo(&path, is_dir).await
}

#[tauri::command]
pub(crate) async fn get_remote_user_info(state: State<'_, AppState>, session_id: String) -> Result<String, String> {
    conn_for(&state, &session_id)?.get_user_info().await
}

#[tauri::command]
pub(crate) async fn sftp_get_permissions(state: State<'_, AppState>, session_id: String, path: String) -> Result<String, String> {
    conn_for(&state, &session_id)?.sftp_get_permissions(&path).await
}

#[tauri::command]
pub(crate) async fn upgrade_remote_access(state: State<'_, AppState>, session_id: String, path: String, action: String) -> Result<String, String> {
    conn_for(&state, &session_id)?.upgrade_access(&path, &action).await
}

#[tauri::command]
pub(crate) async fn sftp_rename(state: State<'_, AppState>, session_id: String, old_path: String, new_path: String) -> Result<(), String> {
    conn_for(&state, &session_id)?.sftp_rename(&old_path, &new_path).await
}

#[tauri::command]
pub(crate) async fn sftp_zip(state: State<'_, AppState>, session_id: String, src: String, dest: String) -> Result<String, String> {
    conn_for(&state, &session_id)?.exec_zip(&src, &dest).await
}

#[tauri::command]
pub(crate) async fn sftp_unzip(state: State<'_, AppState>, session_id: String, src: String, dest: String) -> Result<String, String> {
    conn_for(&state, &session_id)?.exec_unzip(&src, &dest).await
}
