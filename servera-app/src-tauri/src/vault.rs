use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Key, Nonce,
};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use tauri::{AppHandle, Manager};

const VAULT_SERVICE: &str = "com.servera.vault";
const VAULT_KEY_USER: &str = "master-key";
/// 12-byte nonce plus the 16-byte AES-GCM tag: the smallest possible vault.
const MIN_VAULT_BYTES: usize = 12 + 16;

/// What the OS keyring said about the master key.
enum KeyringLookup {
    Found([u8; 32]),
    /// A clean "no such entry".
    Missing,
    /// An entry exists but does not hold a 256-bit key.
    Invalid,
    /// It could not be asked (locked, no daemon, access denied): says nothing
    /// about whether a key is stored there.
    Unavailable,
}

enum FileKey {
    Found([u8; 32]),
    Missing,
    /// Present but unreadable or not a 256-bit key.
    Invalid,
}

enum KeyAction {
    Use([u8; 32]),
    Create,
    Fail(String),
}

fn decode_key(b64: &str) -> Option<[u8; 32]> {
    let bytes = BASE64.decode(b64.trim()).ok()?;
    <[u8; 32]>::try_from(bytes.as_slice()).ok()
}

fn decide_key(keyring: KeyringLookup, file: FileKey, may_create: bool) -> KeyAction {
    if let KeyringLookup::Found(key) = keyring {
        return KeyAction::Use(key);
    }
    match file {
        FileKey::Found(key) => KeyAction::Use(key),
        FileKey::Invalid => KeyAction::Fail(
            "The vault key file exists but is unreadable or invalid; it has not been replaced".into(),
        ),
        FileKey::Missing => match keyring {
            KeyringLookup::Invalid => KeyAction::Fail(
                "The vault key stored in the OS keyring is invalid; it has not been replaced".into(),
            ),
            _ if may_create => KeyAction::Create,
            KeyringLookup::Unavailable => KeyAction::Fail(
                "The OS keyring could not be reached, so the vault key is unavailable. Unlock the keyring and try again".into(),
            ),
            _ => KeyAction::Fail(
                "The vault key was not found in the OS keyring or the key file, so the existing vault cannot be decrypted".into(),
            ),
        },
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct VaultItem {
    pub id: String,
    pub title: String,
    pub category: String, // 'api-key' | 'ssh-key' | 'database' | 'server' | 'token' | 'note'
    pub secret: String,
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub last_used_at: Option<i64>,
}

#[derive(Serialize, Deserialize, Default)]
struct VaultStore {
    items: Vec<VaultItem>,
}

pub struct VaultManager {
    vault_path: PathBuf,
    fallback_key_path: PathBuf,
}

impl VaultManager {
    pub fn new(app: &AppHandle) -> Self {
        let app_dir = app
            .path()
            .app_data_dir()
            .unwrap_or_else(|_| PathBuf::from("."));

        if !app_dir.exists() {
            let _ = fs::create_dir_all(&app_dir);
        }

        Self {
            vault_path: app_dir.join("vault.enc"),
            fallback_key_path: app_dir.join(".vault.key"),
        }
    }

    /// Retrieve or securely initialize the 256-bit AES master key.
    /// Prefers OS Keyring (Windows Credential Manager / macOS Keychain / Secret Service),
    /// then a protected local key file if the keyring has no usable key.
    ///
    /// A new key is only ever generated when there is no vault yet. A keyring
    /// that merely failed to answer (locked, daemon down) is not "no key":
    /// minting a replacement then would strand every secret already encrypted
    /// under the real one, so an existing vault with no readable key is an
    /// error the user can retry, not a reason to start over.
    fn get_or_create_master_key(&self) -> Result<[u8; 32], String> {
        let entry = keyring::Entry::new(VAULT_SERVICE, VAULT_KEY_USER).ok();
        let keyring_state = match entry.as_ref().map(|e| e.get_password()) {
            Some(Ok(b64)) => decode_key(&b64).map_or(KeyringLookup::Invalid, KeyringLookup::Found),
            Some(Err(keyring::Error::NoEntry)) => KeyringLookup::Missing,
            Some(Err(_)) | None => KeyringLookup::Unavailable,
        };
        let file_state = match fs::read_to_string(&self.fallback_key_path) {
            Ok(content) => decode_key(&content).map_or(FileKey::Invalid, FileKey::Found),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => FileKey::Missing,
            Err(_) => FileKey::Invalid,
        };

        match decide_key(keyring_state, file_state, self.may_create_key()) {
            KeyAction::Use(key) => Ok(key),
            KeyAction::Fail(msg) => Err(msg),
            KeyAction::Create => {
                let mut key = [0u8; 32];
                rand::thread_rng().fill_bytes(&mut key);
                let b64_str = BASE64.encode(key);
                if let Some(entry) = &entry {
                    if entry.set_password(&b64_str).is_ok() {
                        return Ok(key);
                    }
                }
                // Keyring unavailable: keep the key in a local file instead. If
                // that cannot be written the vault would be unreadable next
                // launch, so say so now rather than save into it.
                self.write_fallback_key(&b64_str)
                    .map_err(|e| format!("Could not store the vault key (keyring unavailable and key file not writable): {e}"))?;
                Ok(key)
            }
        }
    }

    /// True only while there is nothing yet encrypted that a new key would orphan.
    fn may_create_key(&self) -> bool {
        match fs::metadata(&self.vault_path) {
            Ok(meta) => meta.len() == 0,
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        }
    }

    /// Write the fallback key file, readable by its owner only on Unix.
    /// `create_new` so an existing key file is never replaced.
    fn write_fallback_key(&self, b64_key: &str) -> std::io::Result<()> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&self.fallback_key_path)?;
        std::io::Write::write_all(&mut f, b64_key.as_bytes())?;
        f.sync_all()
    }

    /// Load and decrypt all vault items from ~/.servera/vault.enc
    pub fn load_items(&self) -> Result<Vec<VaultItem>, String> {
        if !self.vault_path.exists() {
            return Ok(vec![]);
        }

        let data = fs::read(&self.vault_path).map_err(|e| format!("Failed to read vault file: {}", e))?;
        if data.is_empty() {
            // Nothing was ever saved here; the next save writes it afresh.
            return Ok(vec![]);
        }
        if data.len() < MIN_VAULT_BYTES {
            // Not a vault we wrote. Treating it as empty would let the next save
            // overwrite whatever is left of it, so refuse and leave it alone.
            return Err(format!(
                "Vault file {} is truncated or corrupted ({} bytes); it has not been modified",
                self.vault_path.display(),
                data.len()
            ));
        }

        let key_bytes = self.get_or_create_master_key()?;
        let key = Key::<Aes256Gcm>::from_slice(&key_bytes);
        let cipher = Aes256Gcm::new(key);

        let (nonce_bytes, ciphertext) = data.split_at(12);
        let nonce = Nonce::from_slice(nonce_bytes);

        let plaintext = cipher
            .decrypt(nonce, ciphertext)
            .map_err(|e| format!("Vault decryption failed: {:?}", e))?;

        let store: VaultStore = serde_json::from_slice(&plaintext)
            .map_err(|e| format!("Failed to deserialize vault data: {}", e))?;

        Ok(store.items)
    }

    /// Encrypt and atomically write all vault items to ~/.servera/vault.enc
    pub fn save_items(&self, items: &[VaultItem]) -> Result<(), String> {
        let store = VaultStore {
            items: items.to_vec(),
        };
        let plaintext = serde_json::to_vec(&store)
            .map_err(|e| format!("Failed to serialize vault items: {}", e))?;

        let key_bytes = self.get_or_create_master_key()?;
        let key = Key::<Aes256Gcm>::from_slice(&key_bytes);
        let cipher = Aes256Gcm::new(key);

        let mut nonce_bytes = [0u8; 12];
        rand::thread_rng().fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);

        let ciphertext = cipher
            .encrypt(nonce, plaintext.as_ref())
            .map_err(|e| format!("Vault encryption failed: {:?}", e))?;

        let mut output = Vec::with_capacity(12 + ciphertext.len());
        output.extend_from_slice(&nonce_bytes);
        output.extend_from_slice(&ciphertext);

        // Atomic write via temporary file
        let tmp_path = self.vault_path.with_extension("tmp");
        {
            let mut f = fs::File::create(&tmp_path).map_err(|e| format!("Failed to write temp vault: {}", e))?;
            std::io::Write::write_all(&mut f, &output).map_err(|e| format!("Failed to write temp vault: {}", e))?;
            // Flushed before the rename, so a crash cannot leave an empty vault.enc.
            f.sync_all().map_err(|e| format!("Failed to write temp vault: {}", e))?;
        }
        fs::rename(&tmp_path, &self.vault_path).map_err(|e| format!("Failed to commit vault: {}", e))?;

        Ok(())
    }

    /// Insert or update an item
    pub fn save_item(&self, mut item: VaultItem) -> Result<VaultItem, String> {
        let mut items = self.load_items()?;
        let now = chrono_now_ms();

        if item.created_at == 0 {
            item.created_at = now;
        }
        item.updated_at = now;

        if let Some(pos) = items.iter().position(|i| i.id == item.id) {
            items[pos] = item.clone();
        } else {
            items.push(item.clone());
        }

        self.save_items(&items)?;
        Ok(item)
    }

    /// Delete an item by ID
    pub fn delete_item(&self, id: &str) -> Result<(), String> {
        let mut items = self.load_items()?;
        let initial_len = items.len();
        items.retain(|i| i.id != id);

        if items.len() != initial_len {
            self.save_items(&items)?;
        }
        Ok(())
    }

    /// Record usage timestamp when an item is copied
    pub fn touch_item(&self, id: &str) -> Result<(), String> {
        let mut items = self.load_items()?;
        if let Some(item) = items.iter_mut().find(|i| i.id == id) {
            item.last_used_at = Some(chrono_now_ms());
            self.save_items(&items)?;
        }
        Ok(())
    }

    /// Export plain JSON backup for user backup
    pub fn export_backup(&self) -> Result<String, String> {
        let items = self.load_items()?;
        serde_json::to_string_pretty(&items).map_err(|e| e.to_string())
    }

    /// Import backup items (merges or replaces based on ID)
    pub fn import_backup(&self, json_data: &str) -> Result<usize, String> {
        let incoming: Vec<VaultItem> = serde_json::from_str(json_data)
            .map_err(|e| format!("Invalid backup format: {}", e))?;
        
        let mut items = self.load_items()?;
        let count = incoming.len();

        for item in incoming {
            if let Some(pos) = items.iter().position(|i| i.id == item.id) {
                items[pos] = item;
            } else {
                items.push(item);
            }
        }

        self.save_items(&items)?;
        Ok(count)
    }
}

fn chrono_now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const K: [u8; 32] = [7; 32];
    const OTHER: [u8; 32] = [9; 32];

    fn is_use(a: &KeyAction, key: [u8; 32]) -> bool {
        matches!(a, KeyAction::Use(k) if *k == key)
    }

    #[test]
    fn a_keyring_key_wins() {
        assert!(is_use(&decide_key(KeyringLookup::Found(K), FileKey::Found(OTHER), false), K));
    }

    #[test]
    fn a_locked_keyring_never_mints_a_new_key_over_an_existing_vault() {
        let a = decide_key(KeyringLookup::Unavailable, FileKey::Missing, false);
        assert!(matches!(a, KeyAction::Fail(_)));
        let a = decide_key(KeyringLookup::Missing, FileKey::Missing, false);
        assert!(matches!(a, KeyAction::Fail(_)));
    }

    #[test]
    fn the_key_file_is_used_when_the_keyring_has_nothing_usable() {
        for kr in [KeyringLookup::Missing, KeyringLookup::Unavailable, KeyringLookup::Invalid] {
            assert!(is_use(&decide_key(kr, FileKey::Found(K), false), K));
        }
    }

    #[test]
    fn a_key_is_created_only_when_there_is_no_vault_to_orphan() {
        assert!(matches!(decide_key(KeyringLookup::Missing, FileKey::Missing, true), KeyAction::Create));
        assert!(matches!(decide_key(KeyringLookup::Unavailable, FileKey::Missing, true), KeyAction::Create));
    }

    #[test]
    fn a_corrupt_key_is_reported_not_replaced() {
        assert!(matches!(decide_key(KeyringLookup::Missing, FileKey::Invalid, true), KeyAction::Fail(_)));
        assert!(matches!(decide_key(KeyringLookup::Invalid, FileKey::Missing, true), KeyAction::Fail(_)));
    }

    #[test]
    fn decode_key_requires_exactly_32_bytes() {
        assert_eq!(decode_key(&BASE64.encode(K)), Some(K));
        assert_eq!(decode_key(&format!("  {}\n", BASE64.encode(K))), Some(K));
        assert_eq!(decode_key(&BASE64.encode([1u8; 16])), None);
        assert_eq!(decode_key("not base64!"), None);
    }
}
