//! Authentication for the russh backend: the profile's key file first, as the
//! one key known to be meant for this host, then an ssh-agent (Pageant or the
//! Windows OpenSSH pipe on Windows, `SSH_AUTH_SOCK` elsewhere), then the
//! password, and finally keyboard-interactive — the MFA/2FA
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

/// What every failed attempt ends in.
const AUTH_FAILED: &str = "Authentication failed: No valid method succeeded.";

/// Load a private key file in every format ssh2 read: OpenSSH
/// (`BEGIN OPENSSH PRIVATE KEY`), PKCS#1 PEM (`BEGIN RSA PRIVATE KEY`, what
/// cloud consoles and older `ssh-keygen` hand out) and PKCS#8. Reading only the
/// OpenSSH format left every saved profile with a PEM key unable to log in.
/// No passphrase support: an encrypted key fails to load here exactly as it
/// failed to sign on ssh2, which never passed one.
pub(super) fn load_private_key(path: &str) -> Result<PrivateKey, String> {
    russh::keys::load_secret_key(Path::new(path), None).map_err(|e| e.to_string())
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

    let mut rsa_hash = RsaHash::default();

    // The key file goes before the agent: every key an agent offers that the
    // server does not know costs a round trip and one of its few allowed tries.
    // Why the profile's key file was never offered, if it wasn't: the only
    // failure here the user can fix on this machine, so it is reported.
    let mut key_error: Option<String> = None;
    if let Some(key_path) = private_key {
        match load_private_key(key_path) {
            Ok(key) => {
                let hash_alg = rsa_hash.pick(handle, key.algorithm().as_str()).await;
                let with_alg = PrivateKeyWithHashAlg::new(Arc::new(key), hash_alg);
                if let Ok(result) = handle.authenticate_publickey(user, with_alg).await {
                    if note(&result, &mut remaining) {
                        return Ok(());
                    }
                }
            }
            Err(e) => key_error = Some(e),
        }
    }

    match tokio::time::timeout(AGENT_TIMEOUT, try_agent(handle, user, &mut remaining, &mut rsa_hash)).await {
        Ok(true) => return Ok(()),
        Ok(false) | Err(_) => {}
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

    Err(match key_error {
        None => AUTH_FAILED.into(),
        Some(e) => format!("{AUTH_FAILED} The key file could not be read: {e}"),
    })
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
/// SHA-1 `ssh-rsa` signature, so ask which `rsa-sha2-*` this one accepts. Asked
/// once per connection: a server that never says makes russh wait a full second
/// for it, which an agent holding several RSA keys would pay for each.
#[derive(Default)]
struct RsaHash(Option<Option<russh::keys::HashAlg>>);

impl RsaHash {
    /// `None` for any other key type, which takes no hash.
    async fn pick<H: Handler>(&mut self, handle: &Handle<H>, algorithm: &str) -> Option<russh::keys::HashAlg> {
        if algorithm != "ssh-rsa" {
            return None;
        }
        if self.0.is_none() {
            self.0 = Some(handle.best_supported_rsa_hash().await.ok().flatten().flatten());
        }
        self.0.flatten()
    }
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
    rsa_hash: &mut RsaHash,
) -> bool {
    let Some(mut agent) = connect_agent().await else { return false };
    let Ok(identities) = agent.request_identities().await else { return false };

    for identity in identities {
        let result = match identity {
            AgentIdentity::PublicKey { key, .. } => {
                let hash_alg = rsa_hash.pick(handle, key.algorithm().as_str()).await;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::process::Command;

    /// A fresh key from `ssh-keygen` under a temp dir of this test run.
    fn keygen(name: &str, args: &[&str], passphrase: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("servera-keyload-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("pub"));
        let status = Command::new("ssh-keygen")
            .args(["-q", "-N", passphrase, "-C", "servera-unit", "-f"])
            .arg(&path)
            .args(args)
            .status()
            .expect("run ssh-keygen");
        assert!(status.success(), "ssh-keygen {args:?}");
        path
    }

    fn first_line(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap().lines().next().unwrap().to_string()
    }

    #[test]
    fn a_pkcs1_pem_rsa_key_loads() {
        // The reported failure: every saved profile's key was one of these.
        let path = keygen("pem_rsa", &["-t", "rsa", "-b", "2048", "-m", "PEM"], "");
        assert_eq!(first_line(&path), "-----BEGIN RSA PRIVATE KEY-----");
        let key = load_private_key(path.to_str().unwrap()).expect("a PEM RSA key loads");
        assert_eq!(key.algorithm().as_str(), "ssh-rsa");
    }

    #[test]
    fn a_pem_key_saved_with_windows_line_endings_loads() {
        let path = keygen("pem_rsa_crlf", &["-t", "rsa", "-b", "2048", "-m", "PEM"], "");
        let crlf = std::fs::read_to_string(&path).unwrap().replace("\r\n", "\n").replace('\n', "\r\n");
        std::fs::write(&path, crlf).unwrap();
        assert!(load_private_key(path.to_str().unwrap()).is_ok());
    }

    #[test]
    fn pkcs8_and_openssh_keys_load() {
        let pkcs8 = keygen("pkcs8_rsa", &["-t", "rsa", "-b", "2048", "-m", "PKCS8"], "");
        assert_eq!(first_line(&pkcs8), "-----BEGIN PRIVATE KEY-----");
        assert_eq!(load_private_key(pkcs8.to_str().unwrap()).unwrap().algorithm().as_str(), "ssh-rsa");

        let openssh = keygen("openssh_ed25519", &["-t", "ed25519"], "");
        assert_eq!(first_line(&openssh), "-----BEGIN OPENSSH PRIVATE KEY-----");
        assert_eq!(load_private_key(openssh.to_str().unwrap()).unwrap().algorithm().as_str(), "ssh-ed25519");
    }

    #[test]
    fn an_encrypted_or_missing_key_says_why() {
        let locked = keygen("locked_ed25519", &["-t", "ed25519"], "a-passphrase");
        let e = load_private_key(locked.to_str().unwrap()).unwrap_err();
        assert!(e.to_lowercase().contains("encrypted"), "{e}");
        assert!(load_private_key("this/key/does/not/exist").is_err());
    }
}
