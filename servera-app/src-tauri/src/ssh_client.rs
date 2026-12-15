//! Types and helpers shared by every part of the SSH backend. The connection
//! itself is in `russh_client.rs`; what is here is backend-agnostic: the
//! remote-OS model, escaping for commands built from user input, the
//! interpretation of probe output, and the permission-failure heuristic the
//! sudo ladder keys on.

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug, Copy, PartialEq)]
pub enum RemoteOs {
    Linux,
    Darwin, // macOS
    Windows,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct FileNode {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
}

/// Full result of a one-shot remote command.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CmdOutput {
    pub stdout: String,
    pub stderr: String,
    pub code: i32,
}

impl RemoteOs {
    pub fn from_str(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "darwin" => RemoteOs::Darwin,
            "windows" => RemoteOs::Windows,
            _ => RemoteOs::Linux,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            RemoteOs::Linux => "linux",
            RemoteOs::Darwin => "darwin",
            RemoteOs::Windows => "windows",
        }
    }
}

/// Shell-escape a string for safe interpolation into remote commands.
/// Wraps the value in single quotes and escapes any embedded single quotes.
pub(crate) fn shell_escape(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

// ── OS/root detection: pure classifiers ────────────────────────────────────
//
// Only "how the output is read" lives here; "how the command is run and its
// output collected" is `russh_client.rs`'s.

pub(crate) fn classify_os_from_uname(output: &str) -> Option<RemoteOs> {
    let name = output.trim().to_lowercase();
    if name.contains("linux") {
        Some(RemoteOs::Linux)
    } else if name.contains("darwin") {
        Some(RemoteOs::Darwin)
    } else {
        None
    }
}

pub(crate) fn classify_os_from_ver(output: &str) -> Option<RemoteOs> {
    if output.to_lowercase().contains("windows") {
        Some(RemoteOs::Windows)
    } else {
        None
    }
}

pub(crate) fn classify_is_root(output: &str) -> bool {
    output.trim() == "0"
}

#[cfg(test)]
mod os_classify_tests {
    use super::*;

    #[test]
    fn uname_classifies_linux_and_darwin() {
        assert_eq!(classify_os_from_uname("Linux\n"), Some(RemoteOs::Linux));
        assert_eq!(classify_os_from_uname("Darwin\n"), Some(RemoteOs::Darwin));
        assert_eq!(classify_os_from_uname(""), None);
        assert_eq!(classify_os_from_uname("command not found"), None);
    }

    #[test]
    fn ver_classifies_windows_only() {
        assert_eq!(
            classify_os_from_ver("Microsoft Windows [Version 10.0.26200]"),
            Some(RemoteOs::Windows)
        );
        assert_eq!(classify_os_from_ver("bash: ver: command not found"), None);
    }

    #[test]
    fn root_is_exactly_uid_zero() {
        assert!(classify_is_root("0\n"));
        assert!(!classify_is_root("1000\n"));
        assert!(!classify_is_root(""));
    }
}

/// Escape a string for a PowerShell single-quoted literal: `'` is doubled.
/// The returned value INCLUDES the surrounding single quotes, so callers drop
/// the literal quotes they previously wrapped the `{}` in. Without this, a
/// filename containing `'` closes the quote and the rest executes.
pub fn ps_escape(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

// ── Privilege escalation (sudo) ────────────────────────────────────────────
//
// Sentinel errors the frontend can branch on rather than showing raw text.
// `PASSWORD_REQUIRED` -> prompt the user to add a sudo password to the
// profile; `PASSWORD_INCORRECT` -> the stored password was rejected.
/// Largest file the editor opens. The backend enforces it while reading, so a
/// bigger file is refused before it is ever held in memory.
pub const MAX_EDIT_BYTES: u64 = 5 * 1024 * 1024;

pub const SUDO_PASSWORD_REQUIRED: &str = "SUDO_PASSWORD_REQUIRED";
pub const SUDO_PASSWORD_INCORRECT: &str = "SUDO_PASSWORD_INCORRECT";

/// Heuristic: does this failed result look like it failed for lack of
/// privileges (rather than a genuine error)? Used to decide whether an
/// auto-fallback escalation is worth attempting.
///
/// Two distinct shapes count. The first is the command itself being refused
/// ("permission denied"). The second is a command that already contains its
/// own `sudo` — most of the manager panels build commands like
/// `sudo systemctl restart ...` — failing because that inner sudo had no way
/// to ask for a password over a non-interactive channel. Both are fixed by
/// re-running through the elevation ladder, which supplies the password (or
/// NOPASSWD) that the bare attempt lacked.
pub(crate) fn looks_like_permission_failure(out: &CmdOutput) -> bool {
    if out.code == 0 {
        return false;
    }
    let hay = format!("{}\n{}", out.stdout, out.stderr).to_lowercase();
    [
        // Refused outright
        "permission denied",
        "operation not permitted",
        "must be root",
        "are you root",
        "you do not have permission",
        "access denied",
        "not permitted",
        "eacces",
        "eperm",
        // systemd/polkit's way of saying "you are not root"
        "interactive authentication required",
        // An embedded sudo that could not prompt
        "a password is required",
        "a terminal is required",
        "no tty present",
        "askpass",
        "sudo: a password",
    ]
    .iter()
    .any(|needle| hay.contains(needle))
}

/// Length of the prefix of `bytes` that ends on a UTF-8 character boundary.
/// Only an *incomplete* trailing sequence (at most 3 bytes) is held back;
/// genuinely invalid bytes are passed through for lossy decoding.
pub(crate) fn utf8_complete_len(bytes: &[u8]) -> usize {
    match std::str::from_utf8(bytes) {
        Ok(_) => bytes.len(),
        Err(e) if e.error_len().is_none() => e.valid_up_to(),
        Err(_) => bytes.len(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A multi-byte character cut by a read boundary is held for the next pass
    /// instead of being emitted as replacement characters.
    #[test]
    fn utf8_split_sequence_is_held_back() {
        let s = "ok \u{2714}".as_bytes(); // the check mark is 3 bytes
        assert_eq!(utf8_complete_len(s), s.len());
        assert_eq!(utf8_complete_len(&s[..s.len() - 1]), 3);
        assert_eq!(utf8_complete_len(&s[..s.len() - 2]), 3);
        assert_eq!(utf8_complete_len(b""), 0);
        // Invalid bytes are not held forever.
        assert_eq!(utf8_complete_len(b"a\xffb"), 3);
    }

    fn out(code: i32, stdout: &str, stderr: &str) -> CmdOutput {
        CmdOutput { stdout: stdout.into(), stderr: stderr.into(), code }
    }

    #[test]
    fn permission_failures_are_recognised_only_when_the_command_failed() {
        assert!(looks_like_permission_failure(&out(1, "", "cat: /etc/shadow: Permission denied")));
        assert!(looks_like_permission_failure(&out(1, "", "sudo: a password is required")));
        assert!(looks_like_permission_failure(&out(4, "", "Interactive authentication required.")));
        // A success that merely mentions the words is not a failure.
        assert!(!looks_like_permission_failure(&out(0, "permission denied", "")));
        // An ordinary failure is not a privilege problem.
        assert!(!looks_like_permission_failure(&out(2, "", "ls: cannot access 'x': No such file or directory")));
    }
}
