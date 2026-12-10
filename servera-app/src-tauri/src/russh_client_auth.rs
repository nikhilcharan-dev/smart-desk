//! Authentication for the russh backend, in the order `authenticate_session`
//! has always tried it on ssh2: an ssh-agent first (Pageant or the Windows
//! OpenSSH pipe on Windows, `SSH_AUTH_SOCK` elsewhere), then the profile's key
//! file, then its password, and finally keyboard-interactive — the MFA/2FA
//! prompt, answered through the same `mfa-requested` / `resolve_mfa_response`
//! round trip with the UI.
//!
//! Generic over the russh handler so nothing here depends on `ClientHandler`.

use russh::client::{AuthResult, Handle, Handler, KeyboardInteractiveAuthResponse, Prompt};
use russh::keys::agent::client::{AgentClient, AgentStream};
use russh::keys::agent::AgentIdentity;
use russh::keys::{PrivateKey, PrivateKeyWithHashAlg};
use russh::MethodKind;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};

type DynAgent = AgentClient<Box<dyn AgentStream + Send + Unpin>>;

/// Bound on the whole agent attempt. An agent that accepts the connection and
/// then never answers (a locked Pageant waiting on a dialog, say) must not
/// hold the connect forever.
const AGENT_TIMEOUT: Duration = Duration::from_secs(20);

/// How long the user has to answer an MFA prompt, as on the ssh2 path.
const MFA_TIMEOUT: Duration = Duration::from_secs(300);

/// A server can keep sending info requests (a password round, then a token
/// round, then a "press enter" banner); anything past this is a loop.
const MAX_KBDINT_ROUNDS: usize = 8;

/// Load a private key file. No passphrase support: an encrypted key fails to
/// load here exactly as it failed to sign on ssh2, which never passed one.
pub(super) fn load_private_key(path: &str) -> Result<PrivateKey, String> {
    PrivateKey::read_openssh_file(Path::new(path)).map_err(|e| e.to_string())
}

/// Try every method in turn until one succeeds.
pub(super) async fn authenticate<H: Handler>(
    handle: &mut Handle<H>,
    user: &str,
    password: Option<&str>,
    private_key: Option<&str>,
    app: &AppHandle,
    session_id: &str,
) -> Result<(), String> {
    // What the server last said it would still accept. `None` until a method
    // has been refused, so keyboard-interactive is still attempted for a host
    // that was never asked anything else.
    let mut remaining: Option<Vec<MethodKind>> = None;

    match tokio::time::timeout(AGENT_TIMEOUT, try_agent(handle, user, &mut remaining)).await {
        Ok(true) => return Ok(()),
        Ok(false) | Err(_) => {}
    }

    if let Some(key_path) = private_key {
        if let Ok(key) = load_private_key(key_path) {
            let hash_alg = rsa_hash_for(handle, key.algorithm().as_str()).await;
            let with_alg = PrivateKeyWithHashAlg::new(Arc::new(key), hash_alg);
            if let Ok(result) = handle.authenticate_publickey(user, with_alg).await {
                if note(&result, &mut remaining) {
                    return Ok(());
                }
            }
        }
    }

    if let Some(pwd) = password {
        if let Ok(result) = handle.authenticate_password(user, pwd).await {
            if note(&result, &mut remaining) {
                return Ok(());
            }
        }
    }

    let kbdint_possible = remaining
        .as_ref()
        .map_or(true, |m| m.contains(&MethodKind::KeyboardInteractive));
    if kbdint_possible && keyboard_interactive(handle, user, app, session_id).await {
        return Ok(());
    }

    Err("Authentication failed: No valid method succeeded.".into())
}

/// Record a refusal's advertised methods; true on success.
fn note(result: &AuthResult, remaining: &mut Option<Vec<MethodKind>>) -> bool {
    match result {
        AuthResult::Success => true,
        AuthResult::Failure { remaining_methods, .. } => {
            *remaining = Some(remaining_methods.iter().cloned().collect());
            false
        }
    }
}

/// The hash an RSA key must sign with. Servers since OpenSSH 8.8 refuse the
/// SHA-1 `ssh-rsa` signature, so ask which `rsa-sha2-*` this one accepts. Any
/// other key type takes no hash.
async fn rsa_hash_for<H: Handler>(handle: &Handle<H>, algorithm: &str) -> Option<russh::keys::HashAlg> {
    if algorithm != "ssh-rsa" {
        return None;
    }
    handle.best_supported_rsa_hash().await.ok().flatten().flatten()
}

/// Where the Windows OpenSSH agent service listens.
#[cfg(windows)]
const DEFAULT_AGENT_PIPE: &str = r"\\.\pipe\openssh-ssh-agent";

#[cfg(windows)]
async fn connect_agent() -> Option<DynAgent> {
    // The Windows OpenSSH agent first — at the pipe `SSH_AUTH_SOCK` names, as
    // Win32-OpenSSH itself honours, else the service's default — then Pageant:
    // the two ways an agent is reachable on this platform.
    let pipe = std::env::var("SSH_AUTH_SOCK")
        .ok()
        .filter(|p| p.starts_with(r"\\.\pipe\"))
        .unwrap_or_else(|| DEFAULT_AGENT_PIPE.to_string());
    if let Ok(c) = AgentClient::connect_named_pipe(&pipe).await {
        return Some(c.dynamic());
    }
    AgentClient::connect_pageant().await.ok().map(|c| c.dynamic())
}

#[cfg(unix)]
async fn connect_agent() -> Option<DynAgent> {
    AgentClient::connect_env().await.ok().map(|c| c.dynamic())
}

/// Offer each identity the agent holds. Covers hardware keys (YubiKey) and
/// SSH certificates, which have no file to point `private_key` at.
async fn try_agent<H: Handler>(
    handle: &mut Handle<H>,
    user: &str,
    remaining: &mut Option<Vec<MethodKind>>,
) -> bool {
    let Some(mut agent) = connect_agent().await else { return false };
    let Ok(identities) = agent.request_identities().await else { return false };

    for identity in identities {
        let result = match identity {
            AgentIdentity::PublicKey { key, .. } => {
                let hash_alg = rsa_hash_for(handle, key.algorithm().as_str()).await;
                handle.authenticate_publickey_with(user, key, hash_alg, &mut agent).await
            }
            AgentIdentity::Certificate { certificate, .. } => {
                handle.authenticate_certificate_with(user, certificate, None, &mut agent).await
            }
        };
        if let Ok(result) = result {
            if note(&result, remaining) {
                return true;
            }
        }
    }
    false
}

/// Show the server's prompts in the UI and wait for the answers. `None` when
/// the user did not answer in time or the app tore the prompt down.
async fn ask_user(
    app: &AppHandle,
    session_id: &str,
    name: &str,
    instruction: &str,
    prompts: &[Prompt],
) -> Option<Vec<String>> {
    let ui_prompts: Vec<_> = prompts
        .iter()
        .map(|p| serde_json::json!({ "text": p.prompt, "echo": p.echo }))
        .collect();

    let (tx, rx) = tokio::sync::oneshot::channel();
    let state: tauri::State<crate::AppState> = app.state();
    state.register_mfa(session_id, tx);

    let _ = app.emit(
        "mfa-requested",
        serde_json::json!({
            "session_id": session_id,
            "name": name,
            "instruction": instruction,
            "prompts": ui_prompts,
        }),
    );

    match tokio::time::timeout(MFA_TIMEOUT, rx).await {
        Ok(Ok(responses)) => Some(responses),
        _ => None,
    }
}

async fn keyboard_interactive<H: Handler>(
    handle: &mut Handle<H>,
    user: &str,
    app: &AppHandle,
    session_id: &str,
) -> bool {
    let mut reply = match handle.authenticate_keyboard_interactive_start(user, None).await {
        Ok(r) => r,
        Err(_) => return false,
    };

    for _ in 0..MAX_KBDINT_ROUNDS {
        match reply {
            KeyboardInteractiveAuthResponse::Success => return true,
            KeyboardInteractiveAuthResponse::Failure { .. } => return false,
            KeyboardInteractiveAuthResponse::InfoRequest { name, instructions, prompts } => {
                // An info request with no prompts is the server talking at us
                // (a banner, a "continue" step): there is nothing to ask.
                let responses = if prompts.is_empty() {
                    Vec::new()
                } else {
                    match ask_user(app, session_id, &name, &instructions, &prompts).await {
                        Some(r) => r,
                        None => return false,
                    }
                };
                reply = match handle.authenticate_keyboard_interactive_respond(responses).await {
                    Ok(r) => r,
                    Err(_) => return false,
                };
            }
        }
    }
    false
}
