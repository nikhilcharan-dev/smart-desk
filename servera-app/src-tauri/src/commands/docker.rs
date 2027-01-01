//! Docker: stats, inspect and Compose stacks.

use tauri::State;
use crate::ssh_client;
use crate::russh_client::RusshExecConn;
use crate::os_support::docker;
use crate::state::{AppState, conn_for};

/// Whether this login has to go through sudo to reach the docker socket.
pub(crate) async fn docker_needs_sudo(conn: &RusshExecConn) -> bool {
    match conn.exec_command_full("docker ps -q").await {
        Ok(out) => out.code != 0 && ssh_client::looks_like_permission_failure(&out),
        Err(_) => true,
    }
}

/// One CPU/memory sample of every running container.
#[tauri::command]
pub(crate) async fn docker_stats(state: State<'_, AppState>, session_id: String) -> Result<Vec<docker::ContainerStats>, String> {
    let out = conn_for(&state, &session_id)?.exec_command_auto_read(&docker::stats_cmd()).await?;
    Ok(docker::parse_stats(&out))
}

#[tauri::command]
pub(crate) async fn docker_inspect(state: State<'_, AppState>, session_id: String, container: String) -> Result<serde_json::Value, String> {
    let cmd = docker::inspect_cmd(&container)?;
    let out = conn_for(&state, &session_id)?.exec_command_auto_read(&cmd).await?;
    docker::parse_inspect(&out)
}

/// Compose stacks: the projects Compose knows (running or stopped), plus
/// compose files on disk that were never brought up.
#[tauri::command]
pub(crate) async fn compose_list(state: State<'_, AppState>, session_id: String) -> Result<Vec<docker::ComposeStack>, String> {
    let conn = conn_for(&state, &session_id)?;
    let find_cmd = docker::compose_find_cmd();
    let (ls, found) = tokio::join!(
        conn.exec_command_auto_read(docker::COMPOSE_LS_CMD),
        conn.exec_command(&find_cmd),
    );
    // Compose v1 has no `ls`, which is fine. Sudo that could not finish is
    // not: every deployed stack would show as never brought up.
    let ls = match ls {
        Ok(out) => out,
        Err(e) if e.contains("SUDO_") => return Err(e),
        Err(_) => String::new(),
    };
    Ok(docker::merge_stacks(&ls, &found.unwrap_or_default()))
}

/// Up, down, restart, stop, pull or read the logs of one stack. Down and stop
/// take containers away whether or not root is involved, so they are always
/// confirmed; the rest only when they end up running through sudo.
#[tauri::command]
pub(crate) async fn compose_action(
    state: State<'_, AppState>,
    session_id: String,
    name: String,
    project: Option<String>,
    files: Vec<String>,
    action: docker::ComposeAction,
) -> Result<String, String> {
    let conn = conn_for(&state, &session_id)?;
    let cmd = docker::compose_cmd(project.as_deref(), &files, action)?;
    match action {
        docker::ComposeAction::Logs => conn.exec_command_auto_read(&cmd).await,
        docker::ComposeAction::Down => {
            let label = format!("Take down Compose stack {name}: its containers and networks are removed (volumes are kept)");
            conn.exec_command_confirmed(&cmd, &label).await
        }
        docker::ComposeAction::Stop => {
            conn.exec_command_confirmed(&cmd, &format!("Stop every container of Compose stack {name}")).await
        }
        docker::ComposeAction::Up => conn.exec_command_auto_as(&cmd, &format!("Bring up Compose stack {name}")).await,
        docker::ComposeAction::Restart => conn.exec_command_auto_as(&cmd, &format!("Restart Compose stack {name}")).await,
        docker::ComposeAction::Pull => conn.exec_command_auto_as(&cmd, &format!("Pull the images of Compose stack {name}")).await,
    }
}
