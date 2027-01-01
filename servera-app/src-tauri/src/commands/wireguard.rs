//! The WireGuard gateway.

use tauri::{AppHandle, State};
use crate::wireguard;
use crate::state::AppState;

#[tauri::command(async)]
pub(crate) fn stop_wireguard_gateway(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    wireguard::stop_gateway(&app, &state.wireguard);
    Ok(())
}

#[tauri::command(async)]
pub(crate) fn get_wireguard_status(state: State<'_, AppState>) -> Option<wireguard::WgStatusPayload> {
    wireguard::get_status(&state.wireguard)
}
