#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ai_config;
mod ai_provider;
mod profile_manager;
mod ssh_client;
mod local_ops;
mod ssh_config;
mod os_support;
mod wireguard;
mod known_hosts;
mod vscode_remote;
mod vault;
mod russh_client;
mod russh_tunnel;
mod sudo_gate;
mod deploy_commands;
mod state;
mod commands;

// The deployment commands, the SSH layer's prompts and the tests reach these at the root.
use state::AppState;
use state::conn_for;
use russh_client::RusshExecConn;
use tauri::{AppHandle, Manager};

// The live tests call commands as `crate::<name>`.
#[cfg(test)]
use commands::fleet::fleet_run_one;
#[cfg(test)]
use commands::local::check_path_exists;
#[cfg(test)]
use commands::logs::{start_log_stream, stop_log_stream};
#[cfg(test)]
use commands::profiles::connect_to_profile;
#[cfg(test)]
use commands::prompts::resolve_sudo_request;
#[cfg(test)]
use commands::session::{close_ssh_session, disconnect_all, exec_ssh_command, exec_ssh_command_sudo, get_connection_latency, resize_terminal, send_ssh_input, start_ssh_session};
#[cfg(test)]
use commands::sftp::{get_remote_user_info, sftp_create_dir, sftp_delete, sftp_download, sftp_get_permissions, sftp_list, sftp_read, sftp_rename, sftp_search, sftp_upload, sftp_write, upgrade_remote_access};
#[cfg(test)]
use commands::system::{get_standard_metrics, get_system_metadata};
#[cfg(test)]
use commands::tunnels::{close_tunnel, create_tunnel, get_active_tunnels};

/* =========================
   SHUTDOWN
   ========================= */

/// Everything that holds a resource on a remote host or on this machine, let go
/// of in order, when the app exits. The process ending closes the sockets
/// anyway, but abruptly: no SSH disconnect is sent, so a server learns of it
/// from a dropped TCP connection rather than a goodbye, and the managed
/// `AppState` is never dropped on this platform, so none of the `Drop`-based
/// cleanup (tunnel forwards, log streams, PTY channels) would run at all.
fn shutdown_all(app: &AppHandle) {
    let state = app.state::<AppState>();

    // Streams, tunnels and terminals first: dropping each is its stop signal.
    state.log_streams.lock().unwrap_or_else(|p| p.into_inner()).clear();
    state.russh_tunnels.lock().unwrap_or_else(|p| p.into_inner()).clear();
    state.russh_ptys.lock().unwrap_or_else(|p| p.into_inner()).clear();
    state.mfa_channels.lock().unwrap_or_else(|p| p.into_inner()).clear();
    state.host_key_channels.lock().unwrap_or_else(|p| p.into_inner()).clear();

    // Then the connections themselves, all at once and bounded: a host that has
    // stopped answering must not keep the window from closing. Done before the
    // WireGuard gateway goes, since a session may be riding on it.
    let conns: Vec<RusshExecConn> = state
        .conns
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .drain()
        .map(|(_, conn)| conn)
        .collect();
    if !conns.is_empty() {
        tauri::async_runtime::block_on(async move {
            let mut closing = tokio::task::JoinSet::new();
            for conn in conns {
                closing.spawn(async move { conn.disconnect().await });
            }
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), async {
                while closing.join_next().await.is_some() {}
            })
            .await;
        });
    }

    wireguard::stop_gateway(app, &state.wireguard);
}

/// Load the page again when its process has crashed. The app itself goes on
/// running then, with a dead page in its window and every connection still
/// open; the new page drops those as it starts (see main.jsx).
#[cfg(windows)]
fn reload_after_crash(webview: tauri::webview::PlatformWebview) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PROCESS_FAILED_KIND, COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
    };
    /// A page that crashes again this soon would only go on doing so.
    const AGAIN: std::time::Duration = std::time::Duration::from_secs(10);

    let mut last: Option<std::time::Instant> = None;
    let handler = webview2_com::ProcessFailedEventHandler::create(Box::new(move |page, args| {
        let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
        if let Some(args) = &args {
            unsafe { args.ProcessFailedKind(&mut kind)? };
        }
        let looping = last.is_some_and(|t| t.elapsed() < AGAIN);
        if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED && !looping {
            last = Some(std::time::Instant::now());
            if let Some(page) = page {
                unsafe { page.Reload()? };
            }
        }
        Ok(())
    }));
    // Without it the app is as it was before: nothing worth failing over.
    unsafe {
        if let Ok(page) = webview.controller().CoreWebView2() {
            let _ = page.add_ProcessFailed(&handler, &mut 0);
        }
    }
}

/* =========================
   MAIN
   ========================= */

fn main() {
    tauri::Builder::default()
        .manage(AppState::new())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            #[cfg(windows)]
            if let Some(window) = app.get_webview_window("main") {
                window.with_webview(reload_after_crash)?;
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            // SSH
            commands::session::start_ssh_session,
            commands::session::send_ssh_input,
            commands::session::close_ssh_session,
            commands::session::disconnect_all,
            commands::session::resize_terminal,
            commands::session::exec_ssh_command,
            commands::session::exec_ssh_command_sudo,
            commands::prompts::resolve_sudo_request,
            commands::session::get_connection_latency,
            // Profiles
            commands::profiles::save_profile,
            commands::profiles::has_sudo_password,
            commands::profiles::load_profiles,
            commands::profiles::delete_profile,
            commands::profiles::set_profile_default_path,
            commands::profiles::connect_to_profile,
            // SFTP
            commands::sftp::sftp_list,
            commands::sftp::sftp_search,
            commands::sftp::sftp_read,
            commands::sftp::sftp_write,
            commands::sftp::sftp_write_sudo,
            commands::sftp::sftp_upload,
            commands::sftp::sftp_upload_sudo,
            commands::sftp::sftp_download,
            commands::sftp::sftp_create_dir,
            commands::sftp::sftp_create_file,
            commands::sftp::sftp_delete,
            commands::sftp::sftp_delete_sudo,
            commands::sftp::sftp_rename,
            commands::sftp::sftp_zip,
            commands::sftp::sftp_unzip,
            commands::sftp::get_remote_user_info,
            commands::sftp::sftp_get_permissions,
            commands::sftp::upgrade_remote_access,
            // Local
            commands::local::local_list_files,
            commands::local::local_read_file,
            commands::local::local_write_file,
            commands::local::local_create_dir,
            commands::local::local_create_file,
            commands::local::local_delete,
            commands::local::local_rename,
            commands::local::local_zip,
            commands::local::local_unzip,
            commands::local::check_path_exists,
            // AI
            commands::ai::query_ai_chat,
            commands::ai::stream_ai_chat,
            commands::ai::load_ai_config,
            commands::ai::save_ai_config,
            commands::ai::test_ai_connection,
            // Stats
            commands::system::get_local_stats,
            // Snippets
            commands::snippets::load_snippets,
            commands::snippets::save_snippets,
            // SSH Config
            commands::ssh_config::detect_ssh_config_path,
            commands::ssh_config::parse_ssh_config,
            commands::ssh_config::import_ssh_profiles,
            commands::prompts::resolve_mfa_response,
            commands::prompts::resolve_host_key_response,
            commands::prompts::forget_known_host,
            // OS-Specific
            commands::system::get_system_metadata,
            commands::system::get_package_updates,
            commands::system::perform_package_upgrade,
            commands::system::get_standard_metrics,
            commands::system::list_processes,
            commands::system::kill_process,
            commands::system::list_listening_ports,
            commands::firewall::firewall_detect,
            commands::firewall::firewall_status,
            commands::firewall::firewall_toggle,
            commands::firewall::firewall_add_rule,
            commands::firewall::firewall_delete_rule,
            commands::firewall::firewall_install,
            commands::services::services_detect,
            commands::services::services_list,
            commands::services::service_action,
            commands::services::service_detail,
            commands::services::service_logs,
            commands::docker::docker_stats,
            commands::docker::docker_inspect,
            commands::docker::compose_list,
            commands::docker::compose_action,
            // Deployments
            deploy_commands::apps_scan,
            deploy_commands::app_control,
            deploy_commands::app_adopt,
            deploy_commands::app_update,
            deploy_commands::app_env_write,
            deploy_commands::app_remove,
            deploy_commands::deploy_preflight,
            deploy_commands::deploy_setup_server,
            deploy_commands::deploy_key,
            deploy_commands::deploy_analyze,
            deploy_commands::deploy_config,
            deploy_commands::deploy_start,
            deploy_commands::deploy_status,
            deploy_commands::deploy_rollback,
            deploy_commands::deploy_publish,
            deploy_commands::deploy_ssl,
            deploy_commands::deploy_mongo,
            deploy_commands::deploy_autodeploy,
            // Log Streaming
            commands::logs::start_log_stream,
            commands::logs::stop_log_stream,
            // Tunnels
            commands::tunnels::create_tunnel,
            commands::tunnels::close_tunnel,
            commands::tunnels::get_active_tunnels,
            commands::tunnels::stop_all_tunnels,
            commands::tunnels::start_tunnels_from_entry,
            commands::tunnels::start_gateway_from_profile,
            // WireGuard
            commands::wireguard::stop_wireguard_gateway,
            commands::wireguard::get_wireguard_status,
            // VS Code Remote
            commands::vscode::check_vscode_cli,
            commands::vscode::ensure_remote_ssh_extension,
            commands::vscode::ensure_ssh_config_host,
            commands::vscode::open_vscode_remote,
            // Fleet Orchestration
            commands::fleet::fleet_run_command,
            // Secrets Vault
            commands::vault::vault_load_items,
            commands::vault::vault_save_item,
            commands::vault::vault_delete_item,
            commands::vault::vault_touch_item,
            commands::vault::vault_export_backup,
            commands::vault::vault_import_backup,
        ])
        .build(tauri::generate_context!())
        .expect("error while running tauri application")
        .run(|app_handle, event| {
            if let tauri::RunEvent::Exit = event {
                shutdown_all(app_handle);
            }
        });
}
