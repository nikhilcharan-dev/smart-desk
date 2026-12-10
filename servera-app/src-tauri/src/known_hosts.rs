// Trust-on-first-use (TOFU) SSH host key verification.
//
// Every outbound SSH handshake is checked against a persisted store BEFORE any
// credentials are sent. A host seen for the first time prompts the user (via a
// `host-key-verify` event, mirroring the MFA prompt flow); a host whose key no
// longer matches is refused outright, since that is the signature of a
// man-in-the-middle. The store lives at `<app_data>/known_hosts.json`.
//
// A server holds one host key per algorithm (RSA, ed25519, ...) and which one
// it presents depends on negotiation, so keys are pinned per key type, as
// OpenSSH does. Entries are keyed `host:port#key_type`. A mismatch is only a
// refusal when the SAME key type presents a different key; a type this host
// has never presented is a new key to confirm, never one to trust silently.
// Files written before this keyed entries `host:port` with a single key;
// they are re-keyed under their own type when loaded.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};

#[derive(Serialize, Deserialize, Clone)]
pub struct KnownHost {
    pub fingerprint: String,
    pub key_type: String,
    pub first_seen: u64,
}

pub enum Verdict {
    Known,
    /// Nothing is pinned for this host.
    Unknown,
    /// The host is pinned under other key types, but has never presented this one.
    NewKeyType { known_types: Vec<String> },
    /// This key type is pinned to a different key.
    Changed { stored: String },
}

type Store = HashMap<String, KnownHost>;

/// Colon-separated hex fingerprint of a raw host key blob.
pub fn fingerprint_hex(key: &[u8]) -> String {
    key.iter().map(|b| format!("{:02x}", b)).collect::<Vec<_>>().join(":")
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn store_path(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir.join("known_hosts.json"))
}

/// The key type named at the start of an SSH public key blob (a 4-byte length
/// then the name), taken from the colon-hex form `fingerprint_hex` produces.
fn blob_key_type(fingerprint: &str) -> Option<String> {
    let bytes: Vec<u8> = fingerprint
        .split(':')
        .map(|h| u8::from_str_radix(h, 16).ok())
        .collect::<Option<_>>()?;
    let len = u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
    let name = bytes.get(4..4 + len)?;
    std::str::from_utf8(name).ok().map(str::to_string)
}

fn host_prefix(host: &str, port: u16) -> String {
    format!("{host}:{port}#")
}

fn entry_key(host: &str, port: u16, key_type: &str) -> String {
    format!("{}{key_type}", host_prefix(host, port))
}

/// Re-key entries from the single-key layout (`host:port`) under their own key
/// type. The type is read off the stored key itself where possible, since that
/// is what a later presentation is compared with; the recorded field is only
/// the fallback.
fn upgrade(map: Store) -> Store {
    map.into_iter()
        .map(|(key, kh)| {
            if key.contains('#') {
                return (key, kh);
            }
            let ty = blob_key_type(&kh.fingerprint).unwrap_or_else(|| kh.key_type.clone());
            (format!("{key}#{ty}"), kh)
        })
        .collect()
}

fn judge(map: &Store, host: &str, port: u16, fingerprint: &str, key_type: &str) -> Verdict {
    if let Some(kh) = map.get(&entry_key(host, port, key_type)) {
        return if kh.fingerprint == fingerprint {
            Verdict::Known
        } else {
            Verdict::Changed { stored: kh.fingerprint.clone() }
        };
    }
    let known_types = pinned_types(map, host, port);
    if known_types.is_empty() {
        Verdict::Unknown
    } else {
        Verdict::NewKeyType { known_types }
    }
}

/// The key types pinned for a host, sorted.
fn pinned_types(map: &Store, host: &str, port: u16) -> Vec<String> {
    let prefix = host_prefix(host, port);
    let mut types: Vec<String> = map
        .keys()
        .filter_map(|k| k.strip_prefix(&prefix).map(str::to_string))
        .collect();
    types.sort();
    types
}

/// The key types already pinned for a host. The dial asks the server for these
/// first, so a server that still has such a key presents the one on file
/// instead of one of a type the user has never confirmed.
pub fn pinned_key_types(app: &AppHandle, host: &str, port: u16) -> Vec<String> {
    pinned_types(&load(app), host, port)
}

fn load(app: &AppHandle) -> Store {
    store_path(app)
        .ok()
        .filter(|p| p.exists())
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .map(upgrade)
        .unwrap_or_default()
}

fn save(app: &AppHandle, map: &Store) -> Result<(), String> {
    let path = store_path(app)?;
    let data = serde_json::to_string_pretty(map).map_err(|e| e.to_string())?;
    fs::write(path, data).map_err(|e| e.to_string())
}

/// Compare a presented key against what is pinned for its key type.
pub fn check(app: &AppHandle, host: &str, port: u16, fingerprint: &str, key_type: &str) -> Verdict {
    judge(&load(app), host, port, fingerprint, key_type)
}

/// Persist a host key as trusted, alongside any other key types already pinned.
pub fn store(app: &AppHandle, host: &str, port: u16, fingerprint: &str, key_type: &str) -> Result<(), String> {
    let mut map = load(app);
    map.insert(entry_key(host, port, key_type), KnownHost {
        fingerprint: fingerprint.to_string(),
        key_type: key_type.to_string(),
        first_seen: now_secs(),
    });
    save(app, &map)
}

/// Remove every stored key for a host so the next connection re-prompts (used
/// when the user has legitimately rotated a server's keys).
pub fn forget(app: &AppHandle, host: &str, port: u16) -> Result<(), String> {
    let prefix = host_prefix(host, port);
    let mut map = load(app);
    map.retain(|k, _| !k.starts_with(&prefix));
    save(app, &map)
}

/// Loopback targets are the WireGuard gateway's dynamic 127.0.0.1:port forwards
/// (and genuine localhost). Their identity isn't stable and the WireGuard tunnel
/// already authenticates the far side, so TOFU is skipped for them.
pub fn is_loopback_host(host: &str) -> bool {
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return ip.is_loopback();
    }
    host.eq_ignore_ascii_case("localhost")
}

/// Verify a presented host key before authentication. Awaits the user's
/// prompt when the host is new, so it is safe from any async context — the
/// russh client handler's `check_server_key` runs on a plain tokio task.
/// Returns an error (refusing the connection) on a changed key, a rejected
/// prompt, or a timeout.
pub async fn verify(
    app: &AppHandle,
    session_id: &str,
    host: &str,
    port: u16,
    fingerprint: &str,
    key_type: &str,
) -> Result<(), String> {
    match check(app, host, port, fingerprint, key_type) {
        Verdict::Known => Ok(()),
        Verdict::Changed { stored } => Err(format!(
            "HOST KEY VERIFICATION FAILED for {host}:{port}.\n\
             Expected {key_type} fingerprint:\n  {stored}\n\
             Server presented:\n  {fingerprint}\n\n\
             This can mean a man-in-the-middle attack, or that the server's key was \
             legitimately changed. The connection was refused. If you changed the \
             server, remove it from known hosts and reconnect."
        )),
        Verdict::Unknown => {
            let state: tauri::State<crate::AppState> = app.state();

            // Saved-profile dials trust the host on first sight (the user vouched
            // for it by saving the profile), so persist silently instead of
            // prompting. Ad-hoc/Quick-Connect dials fall through to the prompt.
            if state.is_auto_trust(session_id) {
                return store(app, host, port, fingerprint, key_type);
            }
            confirm(app, session_id, host, port, fingerprint, key_type, &[]).await
        }
        // Never auto-trusted, saved profile or not: this host is already pinned,
        // and a key of a type it has not shown before is exactly what someone
        // sitting in the middle would present.
        Verdict::NewKeyType { known_types } => {
            confirm(app, session_id, host, port, fingerprint, key_type, &known_types).await
        }
    }
}

/// Ask the user whether to trust a key, and store it if they do.
async fn confirm(
    app: &AppHandle,
    session_id: &str,
    host: &str,
    port: u16,
    fingerprint: &str,
    key_type: &str,
    known_types: &[String],
) -> Result<(), String> {
    let state: tauri::State<crate::AppState> = app.state();
    let (tx, rx) = tokio::sync::oneshot::channel();
    state.register_host_key(session_id, tx);

    let _ = app.emit("host-key-verify", serde_json::json!({
        "session_id": session_id,
        "host": host,
        "port": port,
        "fingerprint": fingerprint,
        "key_type": key_type,
        "known_types": known_types,
    }));

    // Wait for the user's answer, with a 2-minute cap. Suspends the
    // task, not a thread.
    let timeout = std::time::Duration::from_secs(120);
    let accepted = match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(v)) => v,
        _ => false,
    };

    if !accepted {
        // Drop any still-pending registration (timeout path).
        state.take_host_key(session_id);
        return Err(format!(
            "Host key for {host}:{port} was not accepted — connection cancelled."
        ));
    }

    store(app, host, port, fingerprint, key_type)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Wire-format key blobs: a 4-byte length, the type name, then key bytes.
    fn blob(name: &str, tail: &[u8]) -> String {
        let mut b = (name.len() as u32).to_be_bytes().to_vec();
        b.extend_from_slice(name.as_bytes());
        b.extend_from_slice(tail);
        fingerprint_hex(&b)
    }

    fn host(fp: &str, key_type: &str) -> KnownHost {
        KnownHost { fingerprint: fp.into(), key_type: key_type.into(), first_seen: 1 }
    }

    fn pin(map: &mut Store, fp: &str, key_type: &str) {
        map.insert(entry_key("h", 22, key_type), host(fp, key_type));
    }

    #[test]
    fn reads_the_key_type_off_a_blob() {
        assert_eq!(blob_key_type(&blob("ssh-rsa", &[1, 2])).as_deref(), Some("ssh-rsa"));
        assert_eq!(blob_key_type(&blob("ssh-ed25519", &[9])).as_deref(), Some("ssh-ed25519"));
        // The fingerprints from a real failure: 00:00:00:07 "ssh-rsa" and 00:00:00:0b "ssh-ed25519".
        assert_eq!(blob_key_type("00:00:00:07:73:73:68:2d:72:73:61:00").as_deref(), Some("ssh-rsa"));
        assert_eq!(blob_key_type("de:ad:be:ef"), None);
        assert_eq!(blob_key_type("not hex"), None);
        assert_eq!(blob_key_type(""), None);
    }

    #[test]
    fn a_key_pinned_under_its_type_is_known() {
        let (rsa, ed) = (blob("ssh-rsa", &[1]), blob("ssh-ed25519", &[2]));
        let mut map = Store::new();
        pin(&mut map, &rsa, "ssh-rsa");
        pin(&mut map, &ed, "ssh-ed25519");
        assert!(matches!(judge(&map, "h", 22, &rsa, "ssh-rsa"), Verdict::Known));
        assert!(matches!(judge(&map, "h", 22, &ed, "ssh-ed25519"), Verdict::Known));
    }

    #[test]
    fn a_different_key_of_a_pinned_type_is_changed() {
        let mut map = Store::new();
        pin(&mut map, &blob("ssh-ed25519", &[2]), "ssh-ed25519");
        let other = blob("ssh-ed25519", &[3]);
        match judge(&map, "h", 22, &other, "ssh-ed25519") {
            Verdict::Changed { stored } => assert_eq!(stored, blob("ssh-ed25519", &[2])),
            _ => panic!("same type, different key must be refused"),
        }
    }

    #[test]
    fn a_type_never_seen_is_new_not_changed_and_not_unknown() {
        // The reported failure: RSA was pinned, the server now presents ed25519.
        let mut map = Store::new();
        pin(&mut map, &blob("ssh-rsa", &[1]), "ssh-rsa");
        match judge(&map, "h", 22, &blob("ssh-ed25519", &[2]), "ssh-ed25519") {
            Verdict::NewKeyType { known_types } => assert_eq!(known_types, vec!["ssh-rsa".to_string()]),
            _ => panic!("a new key type is confirmed by the user, neither refused nor auto-trusted"),
        }
    }

    #[test]
    fn pinned_types_lists_only_that_hosts_types_sorted() {
        let mut map = Store::new();
        pin(&mut map, &blob("ssh-rsa", &[1]), "ssh-rsa");
        pin(&mut map, &blob("ssh-ed25519", &[2]), "ssh-ed25519");
        map.insert(entry_key("h2", 22, "ssh-rsa"), host("x", "ssh-rsa"));
        map.insert(entry_key("h", 2222, "ecdsa-sha2-nistp256"), host("x", "ecdsa-sha2-nistp256"));
        assert_eq!(pinned_types(&map, "h", 22), vec!["ssh-ed25519".to_string(), "ssh-rsa".to_string()]);
        assert!(pinned_types(&map, "nobody", 22).is_empty());
        // From an old single-key file, the way a user's real store arrives.
        let mut old = Store::new();
        old.insert("legacy:22".into(), host(&blob("ssh-rsa", &[1]), "ssh-rsa"));
        assert_eq!(pinned_types(&upgrade(old), "legacy", 22), vec!["ssh-rsa".to_string()]);
    }

    #[test]
    fn a_host_with_nothing_pinned_is_unknown_and_hosts_do_not_mix() {
        let mut map = Store::new();
        pin(&mut map, &blob("ssh-rsa", &[1]), "ssh-rsa");
        assert!(matches!(judge(&map, "other", 22, &blob("ssh-rsa", &[1]), "ssh-rsa"), Verdict::Unknown));
        assert!(matches!(judge(&map, "h", 2222, &blob("ssh-rsa", &[1]), "ssh-rsa"), Verdict::Unknown));
        // A host that merely starts with this name is not this host.
        assert!(matches!(judge(&map, "h2", 22, &blob("ssh-rsa", &[1]), "ssh-rsa"), Verdict::Unknown));
    }

    #[test]
    fn an_old_single_key_file_is_re_keyed_under_the_stored_keys_own_type() {
        let rsa = blob("ssh-rsa", &[1]);
        let mut old = Store::new();
        old.insert("h:22".into(), host(&rsa, "ssh-rsa"));
        // A recorded type that disagrees with the key is not trusted over the key.
        old.insert("g:22".into(), host(&rsa, "wrong-label"));
        let map = upgrade(old);
        assert!(map.contains_key("h:22#ssh-rsa"));
        assert!(map.contains_key("g:22#ssh-rsa"));
        assert!(!map.contains_key("h:22"));
        assert!(matches!(judge(&map, "h", 22, &rsa, "ssh-rsa"), Verdict::Known));
        // Upgrading twice changes nothing.
        assert_eq!(upgrade(map.clone()).len(), map.len());
    }

    #[test]
    fn a_legacy_entry_whose_key_is_not_a_blob_falls_back_to_its_recorded_type() {
        let mut old = Store::new();
        old.insert("h:22".into(), host("de:ad:be:ef", "ssh-ed25519"));
        let map = upgrade(old);
        assert!(map.contains_key("h:22#ssh-ed25519"));
        assert!(matches!(judge(&map, "h", 22, "de:ad:be:ef", "ssh-ed25519"), Verdict::Known));
        assert!(matches!(judge(&map, "h", 22, "ba:ad:f0:0d", "ssh-ed25519"), Verdict::Changed { .. }));
    }
}
