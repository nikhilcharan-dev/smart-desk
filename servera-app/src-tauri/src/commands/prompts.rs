//! The user's answers to MFA, host-key and sudo dialogs.

use tauri::{AppHandle, State};
use crate::known_hosts;
use crate::sudo_gate;
use crate::state::AppState;

#[tauri::command]
pub(crate) fn resolve_mfa_response(state: State<'_, AppState>, session_id: String, responses: Vec<String>) -> bool {
    state.resolve_mfa(&session_id, responses)
}

#[tauri::command]
pub(crate) fn resolve_host_key_response(state: State<'_, AppState>, session_id: String, accepted: bool) -> bool {
    state.resolve_host_key(&session_id, accepted)
}

/// Remove a stored host key so the next connection re-prompts. Used after a
/// server's key was legitimately rotated and the change was refused.
#[tauri::command]
pub(crate) fn forget_known_host(app: AppHandle, host: String, port: u16) -> Result<(), String> {
    known_hosts::forget(&app, &host, port)
}

/// The user's answer to a `sudo-request` dialog.
#[tauri::command]
pub(crate) fn resolve_sudo_request(state: State<'_, AppState>, request_id: String, approved: bool, password: Option<String>, remember: bool) -> bool {
    match state.take_sudo(&request_id) {
        Some(tx) => {
            let password = password.filter(|p| !p.is_empty());
            tx.send(sudo_gate::SudoAnswer { approved, password, remember }).is_ok()
        }
        None => false,
    }
}
