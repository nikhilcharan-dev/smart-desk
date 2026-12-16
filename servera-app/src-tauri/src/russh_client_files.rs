//! SFTP and remote file operations on a `RusshExecConn`.
//!
//! Short operations (list, stat, read, write, rename, mkdir, delete) share one
//! cached SFTP subsystem channel per connection — requests on it are
//! multiplexed by id, so concurrent file-browser clicks do not queue behind one
//! another, and none pays the channel-open and subsystem handshake each time.
//! A transfer (upload/download, including their sudo staging legs) opens a
//! subsystem channel of its own, so a large file moving does not sit in front
//! of the browsing session's requests, and it is closed when the transfer ends.
//!
//! The SFTP protocol has no equivalent of sudo: it always acts as the login
//! user, and a refused operation comes back as a "permission denied" status.
//! Every entry point therefore attempts the native operation first and, only
//! when it is refused for lack of privileges, redoes the same work as an
//! elevated shell command through the same `sudo -n` -> `sudo -S` ladder the
//! exec path uses (`with_sudo_fallback`). Elevation stays automatic everywhere
//! instead of depending on each caller to catch the denial.
//!
//! A child module of `russh_client` so it can reach `RusshExecConn`'s private
//! fields.

use super::*;
use crate::ssh_client::{ps_escape, FileNode, MAX_EDIT_BYTES};
use base64::Engine as _;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::{Config as SftpConfig, SftpSession};
use russh_sftp::protocol::{FileAttributes, OpenFlags};
use std::future::Future;
use std::path::Path;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The connection's cached SFTP subsystem channel.
pub(super) type SftpSlot = Arc<tokio::sync::Mutex<Option<Arc<SftpSession>>>>;

/// Local read/write buffer for a transfer. One `write_all` of this size is
/// split into SFTP packets and pipelined by russh-sftp.
const TRANSFER_CHUNK_SIZE: usize = 4 * 1024 * 1024;

/// How long a single SFTP request may wait for its reply, in seconds.
const SFTP_REQUEST_TIMEOUT_SECS: u64 = 30;

/// Requests kept in flight per transfer. At the 32 KiB packet size this keeps
/// 2 MiB on the wire, enough to fill a long-latency link rather than idling
/// between acknowledgements.
const TRANSFER_PIPELINE_DEPTH: usize = 64;

/// Does this error look like the remote refused the operation for lack of
/// privileges? The accompanying text varies by server, so match every shape:
/// russh-sftp renders SSH_FX_PERMISSION_DENIED as "Permission denied: ...", and
/// a refused write surfaces through the I/O layer with the server's own text.
fn is_permission_error(err: &str) -> bool {
    let hay = err.to_lowercase();
    hay.contains("sftp(3)")
        || hay.contains("permission denied")
        || hay.contains("operation not permitted")
        || hay.contains("access denied")
        || hay.contains("eacces")
        || hay.contains("eperm")
}

/// Directories first, then case-insensitive by name.
fn sort_nodes(nodes: &mut [FileNode]) {
    nodes.sort_by(|a, b| {
        if a.is_dir == b.is_dir {
            a.name.to_lowercase().cmp(&b.name.to_lowercase())
        } else {
            b.is_dir.cmp(&a.is_dir)
        }
    });
}

/// `<dir>/<name>`, with `dir`'s trailing slashes stripped so `/` joins as
/// `/name` rather than `//name`, which POSIX leaves implementation-defined.
fn join_remote(dir: &str, name: &str) -> String {
    format!("{}/{}", dir.trim_end_matches('/'), name)
}

/// A command's stdout, but only if it exited 0. `lenient` accepts a failure
/// that printed something, which is right for status-style commands and wrong
/// wherever the output is the payload: a read that dies halfway would come
/// back as a shorter file, and saving it would make the loss permanent.
fn strict(out: CmdOutput) -> Result<String, String> {
    if out.code == 0 {
        return Ok(out.stdout);
    }
    let err = out.stderr.trim();
    Err(if err.is_empty() { format!("Command failed (exit {})", out.code) } else { err.to_string() })
}

/// Exit status the elevated read uses to say "over the size cap".
const EXIT_TOO_LARGE: i32 = 77;

fn too_large_for_editor(path: &str) -> String {
    format!("{path} is larger than {} MB and is too large to open in the editor", MAX_EDIT_BYTES / (1024 * 1024))
}

fn unix_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

async fn list_dir(sftp: &SftpSession, path: &str) -> Result<Vec<FileNode>, SftpError> {
    let mut nodes = Vec::new();
    for entry in sftp.read_dir(path).await? {
        let name = entry.file_name();
        if name == "." || name == ".." {
            continue;
        }
        let meta = entry.metadata();
        nodes.push(FileNode {
            path: join_remote(path, &name),
            name,
            is_dir: meta.is_dir(),
            size: meta.len(),
        });
    }
    sort_nodes(&mut nodes);
    Ok(nodes)
}

fn emit_progress(app: &AppHandle, payload: serde_json::Value) {
    let _ = app.emit("transfer-progress", payload);
}

fn emit_error(app: &AppHandle, name: &str, details: String, error: &str) {
    emit_progress(
        app,
        serde_json::json!({
            "root_name": name, "filename": name, "status": "error",
            "details": details, "error": error
        }),
    );
}

impl RusshExecConn {
    // ── SFTP sessions ─────────────────────────────────────────────────────────

    /// Open an SFTP subsystem on a fresh channel of this connection.
    async fn open_sftp(&self, bulk: bool) -> Result<SftpSession, String> {
        let channel = self
            .handle
            .channel_open_session()
            .await
            .map_err(|e| format!("Could not open an SFTP channel: {e}"))?;
        channel
            .request_subsystem(true, "sftp")
            .await
            .map_err(|e| format!("The server refused the SFTP subsystem: {e}"))?;
        let mut cfg = SftpConfig { request_timeout_secs: SFTP_REQUEST_TIMEOUT_SECS, ..Default::default() };
        if bulk {
            cfg.max_concurrent_reads = TRANSFER_PIPELINE_DEPTH;
            cfg.max_concurrent_writes = TRANSFER_PIPELINE_DEPTH;
        }
        SftpSession::new_with_config(channel.into_stream(), cfg)
            .await
            .map_err(|e| format!("SFTP handshake failed: {e}"))
    }

    /// The cached short-operation session, opened on first use.
    async fn sftp(&self) -> Result<Arc<SftpSession>, String> {
        let mut slot = self.sftp.lock().await;
        if let Some(session) = slot.as_ref() {
            return Ok(session.clone());
        }
        let session = Arc::new(self.open_sftp(false).await?);
        *slot = Some(session.clone());
        Ok(session)
    }

    /// Drop the cached session so the next operation opens a new one.
    async fn reset_sftp(&self) {
        self.sftp.lock().await.take();
    }

    /// Run one SFTP call on the cached session. An error that is not the
    /// server's verdict on the request itself (a status such as "no such
    /// file") means the channel is no longer usable, so the cache is dropped
    /// rather than handing every later operation the same dead session.
    async fn sftp_call<T, Fut>(&self, f: impl FnOnce(Arc<SftpSession>) -> Fut) -> Result<T, String>
    where
        Fut: Future<Output = Result<T, SftpError>>,
    {
        let session = self.sftp().await?;
        match f(session).await {
            Ok(v) => Ok(v),
            Err(e) => {
                if !matches!(e, SftpError::Status(_)) {
                    self.reset_sftp().await;
                }
                Err(e.to_string())
            }
        }
    }

    // ── Privilege fallback ────────────────────────────────────────────────────

    /// Whether escalation could plausibly help. Windows has no sudo, and a root
    /// login has nothing to escalate to — in both cases the denial is final, and
    /// retrying would only replace the real error with a confusing second one.
    fn can_escalate(&self) -> bool {
        self.remote_os != RemoteOs::Windows && !self.is_root
    }

    /// Await `primary`; if it is refused for lack of privileges and escalation
    /// is possible, await `fallback` (the sudo-backed equivalent) instead. Any
    /// other failure is returned untouched so genuine errors are not masked.
    /// Both are lazy futures, so `fallback` costs nothing unless it is needed.
    async fn with_sudo_fallback<T>(
        &self,
        primary: impl Future<Output = Result<T, String>>,
        fallback: impl Future<Output = Result<T, String>>,
    ) -> Result<T, String> {
        match primary.await {
            Ok(v) => Ok(v),
            Err(e) if self.can_escalate() && is_permission_error(&e) => fallback.await,
            Err(e) => Err(e),
        }
    }

    /// `exec_command_sudo` without its lenient exit-code handling: the full
    /// output, for callers that pass it through `strict`.
    async fn sudo_full(&self, cmd: &str, intent: Intent<'_>) -> Result<CmdOutput, String> {
        if self.remote_os == RemoteOs::Windows {
            self.exec_command_full(cmd).await
        } else if self.is_root {
            self.approve(cmd, intent, false).await?;
            self.exec_command_full(cmd).await
        } else {
            self.run_sudo(cmd, intent).await
        }
    }

    /// Run an inner command elevated on Unix, plain on Windows (which has no
    /// sudo but usually logs in with the privileges it needs).
    async fn run_elevated_or_plain(&self, cmd: &str) -> Result<String, String> {
        match self.remote_os {
            RemoteOs::Windows => self.exec_command(cmd).await,
            _ => self.exec_command_sudo(cmd).await,
        }
    }

    /// The login user's `user:group`, resolved WITHOUT elevation — under sudo
    /// these would report root, which is never what the caller wants.
    async fn login_identity(&self) -> Result<String, String> {
        let out = self
            .exec_command("printf '%s:%s' \"$(id -un)\" \"$(id -gn)\"")
            .await?;
        let ident = out.trim().to_string();
        if ident.is_empty() || ident == ":" {
            return Err("Could not resolve the login user on the remote host".into());
        }
        Ok(ident)
    }

    // ── Archives and account info (all plain commands) ───────────────────────

    pub async fn exec_zip(&self, src: &str, dest: &str) -> Result<String, String> {
        let cmd = match self.remote_os {
            RemoteOs::Windows => format!(
                "powershell -NoProfile -Command \"Compress-Archive -Path {} -DestinationPath {} -Force\"",
                ps_escape(src),
                ps_escape(dest)
            ),
            _ => format!("zip -r {} {}", shell_escape(dest), shell_escape(src)),
        };
        self.exec_command_auto(&cmd).await
    }

    pub async fn exec_unzip(&self, src: &str, dest: &str) -> Result<String, String> {
        let cmd = match self.remote_os {
            RemoteOs::Windows => format!(
                "powershell -NoProfile -Command \"Expand-Archive -Path {} -DestinationPath {} -Force\"",
                ps_escape(src),
                ps_escape(dest)
            ),
            _ => format!("unzip {} -d {}", shell_escape(src), shell_escape(dest)),
        };
        self.exec_command_auto(&cmd).await
    }

    pub async fn get_user_info(&self) -> Result<String, String> {
        match self.remote_os {
            RemoteOs::Windows => {
                self.exec_command(
                    "whoami; powershell -NoProfile -Command \"[Security.Principal.WindowsIdentity]::GetCurrent().Groups\"",
                )
                .await
            }
            _ => self.exec_command("whoami; id; groups").await,
        }
    }

    pub async fn sftp_get_permissions(&self, path: &str) -> Result<String, String> {
        match self.remote_os {
            RemoteOs::Windows => {
                self.exec_command(&format!(
                    "powershell -NoProfile -Command \"Get-Item {} | Select-Object Mode, LastWriteTime, Length, Name | Out-String\"",
                    ps_escape(path)
                ))
                .await
            }
            // Auto-elevating: stat'ing an item inside a directory the login user
            // cannot traverse is itself denied, and that is exactly the case the
            // permissions dialog exists to inspect.
            _ => self.exec_command_auto_read(&format!("ls -ld {}", shell_escape(path))).await,
        }
    }

    pub async fn upgrade_access(&self, path: &str, action: &str) -> Result<String, String> {
        match self.remote_os {
            RemoteOs::Windows => {
                let cmd = match action {
                    "exec" => format!("attrib -r '{}'", path),
                    "full" => format!("powershell -NoProfile -Command \"$acl = Get-Acl {0}; $rule = New-Object System.Security.AccessControl.FileSystemAccessRule('Everyone','FullControl','Allow'); $acl.SetAccessRule($rule); Set-Acl {0} $acl\"", ps_escape(path)),
                    "own" => format!("powershell -NoProfile -Command \"takeown /f {} /r /d y\"", ps_escape(path)),
                    _ => return Err("Invalid upgrade action for Windows".into()),
                };
                self.exec_command(&cmd).await
            }
            _ => {
                // (inner command, always elevate). `own`/`sudoer` change
                // ownership / group membership, which require root outright.
                // The `chmod`s are attempted plain first and escalate only if
                // denied — changing the mode of a file you do not own needs root
                // too, which is the usual reason this dialog is open.
                // `$USER` cannot be left for the remote shell to expand: sudo
                // sets it to the target user, so `chown $USER` under sudo would
                // hand the file to root — the opposite of what "take ownership"
                // means. Resolve the login identity unelevated and inline it.
                let (cmd, always_sudo) = match action {
                    "exec" => (format!("chmod +x {}", shell_escape(path)), false),
                    "full" => (format!("chmod 777 {}", shell_escape(path)), false),
                    "own" => {
                        let who = self.login_identity().await?;
                        (format!("chown {} {}", shell_escape(&who), shell_escape(path)), true)
                    }
                    "sudoer" => {
                        let user = self.exec_command("id -un").await?.trim().to_string();
                        let u = shell_escape(&user);
                        (format!("usermod -aG sudo {0} || usermod -aG wheel {0}", u), true)
                    }
                    _ => return Err("Invalid upgrade action".into()),
                };
                if always_sudo {
                    self.exec_command_sudo(&cmd).await
                } else {
                    self.exec_command_auto(&cmd).await
                }
            }
        }
    }

    // ── Browsing ──────────────────────────────────────────────────────────────

    pub async fn sftp_list(&self, path: &str) -> Result<Vec<FileNode>, String> {
        self.with_sudo_fallback(
            self.sftp_call(|s| async move { list_dir(&s, path).await }),
            self.list_dir_sudo(path),
        )
        .await
    }

    /// Elevated listing for directories the login user cannot read (e.g. /root,
    /// /etc/ssl/private). One shell command emits a `KIND|||size|||name` record
    /// per entry — name last so that names containing `|||` survive the split —
    /// and the full path is rebuilt here rather than on the remote.
    async fn list_dir_sudo(&self, path: &str) -> Result<Vec<FileNode>, String> {
        if self.remote_os == RemoteOs::Windows {
            return Err(format!("Cannot list {}: permission denied", path));
        }
        let base = path.trim_end_matches('/');
        let cmd = format!(
            "d={}; ls -A -- \"$d/\" | while IFS= read -r n; do f=\"$d/$n\"; \
             if [ -d \"$f\" ]; then printf 'D|||0|||%s\\n' \"$n\"; \
             else sz=$(stat -c%s \"$f\" 2>/dev/null || stat -f%z \"$f\" 2>/dev/null || echo 0); \
             printf 'F|||%s|||%s\\n' \"$sz\" \"$n\"; fi; done",
            shell_escape(base)
        );
        let output = self.exec_command_sudo_read(&cmd).await?;
        let mut nodes = Vec::new();
        for line in output.lines() {
            let mut parts = line.splitn(3, "|||");
            let kind = parts.next().unwrap_or("");
            let size = parts.next().unwrap_or("0").trim().parse::<u64>().unwrap_or(0);
            let name = parts.next().unwrap_or("").to_string();
            if name.is_empty() || name == "." || name == ".." {
                continue;
            }
            nodes.push(FileNode {
                path: format!("{}/{}", base, name),
                name,
                is_dir: kind == "D",
                size,
            });
        }
        sort_nodes(&mut nodes);
        Ok(nodes)
    }

    /// Recursively search for files/folders under `path` whose name contains `query`
    /// (case-insensitive). Runs a single remote `find`/`Get-ChildItem` command rather than
    /// walking the tree via repeated SFTP `readdir` round-trips, and caps results at 500.
    pub async fn sftp_search(&self, path: &str, query: &str) -> Result<Vec<FileNode>, String> {
        let pattern = format!("*{}*", query);
        let cmd = match self.remote_os {
            RemoteOs::Windows => format!(
                "powershell -NoProfile -Command \"Get-ChildItem -LiteralPath '{}' -Recurse -Filter '{}' -ErrorAction SilentlyContinue -Force | Select-Object -First 500 | ForEach-Object {{ $t = if ($_.PSIsContainer) {{ 'D' }} else {{ 'F' }} ; $sz = if ($_.PSIsContainer) {{ 0 }} else {{ $_.Length }} ; Write-Output ($t + '|||' + $_.FullName + '|||' + $sz) }}\"",
                path.replace('\'', "''"),
                pattern.replace('\'', "''")
            ),
            _ => format!(
                "find {} -iname {} 2>/dev/null | head -n 500 | while IFS= read -r f; do if [ -d \"$f\" ]; then printf 'D|||%s|||0\\n' \"$f\"; else sz=$(stat -c%s \"$f\" 2>/dev/null || stat -f%z \"$f\" 2>/dev/null || echo 0); printf 'F|||%s|||%s\\n' \"$f\" \"$sz\"; fi; done",
                shell_escape(path),
                shell_escape(&pattern)
            ),
        };

        let output = self.exec_command(&cmd).await?;
        let mut nodes = Vec::new();
        for line in output.lines() {
            let mut parts = line.splitn(3, "|||");
            let kind = parts.next().unwrap_or("");
            let full_path = parts.next().unwrap_or("").trim();
            let size_str = parts.next().unwrap_or("0");
            if full_path.is_empty() {
                continue;
            }

            let is_dir = kind == "D";
            let size = size_str.trim().parse::<u64>().unwrap_or(0);
            let name = full_path
                .trim_end_matches(|c| c == '/' || c == '\\')
                .rsplit(|c: char| c == '/' || c == '\\')
                .next()
                .unwrap_or(full_path)
                .to_string();

            nodes.push(FileNode { name, path: full_path.to_string(), is_dir, size });
        }
        Ok(nodes)
    }

    pub async fn sftp_exists(&self, path: &str) -> bool {
        match self.sftp_call(|s| async move { s.metadata(path).await }).await {
            Ok(_) => true,
            // A denied stat says nothing about existence. Callers use this for
            // overwrite checks, so fall back to an elevated test rather than
            // reporting a protected path as free and silently clobbering it.
            Err(e) if self.can_escalate() && is_permission_error(&e) => self
                .exec_command_sudo_read(&format!("test -e {} && echo yes", shell_escape(path)))
                .await
                .map(|out| out.trim() == "yes")
                .unwrap_or(false),
            Err(_) => false,
        }
    }

    // ── Small reads and writes ────────────────────────────────────────────────

    /// Read a file for the editor. At most `MAX_EDIT_BYTES` are ever pulled off
    /// the server: a bigger file is refused instead of being loaded whole into
    /// memory first and rejected afterwards.
    pub async fn sftp_read(&self, path: &str) -> Result<Vec<u8>, String> {
        self.with_sudo_fallback(
            async {
                let bytes = self
                    .sftp_call(|s| async move {
                        let file = s.open(path).await?;
                        let mut buf = Vec::new();
                        // One byte past the cap tells "exactly at the cap" from "over it".
                        file.take(MAX_EDIT_BYTES + 1).read_to_end(&mut buf).await?;
                        Ok(buf)
                    })
                    .await?;
                if bytes.len() as u64 > MAX_EDIT_BYTES {
                    return Err(too_large_for_editor(path));
                }
                Ok(bytes)
            },
            self.sftp_read_sudo(path),
        )
        .await
    }

    /// Elevated read. The command channel is a text stream, so the bytes come
    /// back base64-encoded to survive binary content and any locale mangling.
    /// The size is checked first, on the server, so an oversized file is never
    /// streamed back just to be thrown away.
    async fn sftp_read_sudo(&self, path: &str) -> Result<Vec<u8>, String> {
        if self.remote_os == RemoteOs::Windows {
            return Err(format!("Cannot read {}: permission denied", path));
        }
        let p = shell_escape(path);
        let inner = format!(
            "sz=$(stat -c%s -- {p} 2>/dev/null || stat -f%z -- {p}) || exit 1; \
             [ \"$sz\" -le {MAX_EDIT_BYTES} ] || exit {EXIT_TOO_LARGE}; base64 < {p}"
        );
        let out = self.sudo_full(&format!("sh -c {}", shell_escape(&inner)), Intent::Read).await?;
        if out.code == EXIT_TOO_LARGE {
            return Err(too_large_for_editor(path));
        }
        let encoded = strict(out)?;
        let stripped: String = encoded.chars().filter(|c| !c.is_whitespace()).collect();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(stripped)
            .map_err(|e| format!("Could not decode elevated read of {}: {}", path, e))?;
        if bytes.len() as u64 > MAX_EDIT_BYTES {
            return Err(too_large_for_editor(path));
        }
        Ok(bytes)
    }

    /// Replace a file's contents (the editor's save).
    ///
    /// Opening the target for writing truncates it before a single byte has
    /// crossed the network, so a connection that drops, a channel that dies or
    /// an app closed mid-save used to leave it empty or cut short. On Unix the
    /// bytes therefore go to a private staging file first, and only once that
    /// is complete does the remote host copy it over the target itself. That
    /// copy is local to the server, and it rewrites the file in place: owner,
    /// mode, symlinks, hard links and SELinux label all stay as they were,
    /// which a rename over the target would not keep.
    pub async fn sftp_write(&self, path: &str, content: &[u8]) -> Result<(), String> {
        match self.remote_os {
            RemoteOs::Windows => self.write_staged_windows(path, content).await,
            _ => self.write_staged(path, content, false).await,
        }
    }

    /// `sftp_write` that goes straight to elevation instead of trying the
    /// login user first.
    pub async fn sftp_write_sudo(&self, path: &str, content: &[u8]) -> Result<(), String> {
        match self.remote_os {
            RemoteOs::Windows => self.write_staged_windows(path, content).await,
            _ => self.write_staged(path, content, true).await,
        }
    }

    /// Windows counterpart of `write_staged`: the new bytes go to a temp file
    /// first, and only a complete copy is put over the target (`Copy-Item`
    /// rewrites it in place, keeping its ACL). Truncating the target and then
    /// streaming into it, as this used to, left it empty or cut short whenever
    /// the transfer died part-way.
    async fn write_staged_windows(&self, path: &str, content: &[u8]) -> Result<(), String> {
        let temp_path = format!("C:\\Windows\\Temp\\servera_upload_{}", unix_millis());
        let sftp = self.open_sftp(false).await?;
        let staged = async {
            let mut file = sftp.create(temp_path.as_str()).await.map_err(|e| e.to_string())?;
            file.write_all(content).await.map_err(|e| e.to_string())?;
            file.shutdown().await.map_err(|e| e.to_string())?;
            let size = sftp.metadata(temp_path.as_str()).await.map_err(|e| e.to_string())?.len();
            if size != content.len() as u64 {
                return Err(format!(
                    "The staged copy is {size} bytes, not {}; the file was left untouched",
                    content.len()
                ));
            }
            Ok(())
        }
        .await;
        let _ = sftp.close().await;
        if let Err(e) = staged {
            let rm = format!("powershell -NoProfile -Command \"Remove-Item {} -Force -ErrorAction SilentlyContinue\"", ps_escape(&temp_path));
            let _ = tokio::time::timeout(Duration::from_secs(10), self.exec_command(&rm)).await;
            return Err(format!("The new contents did not reach the server ({e}); the file was not changed"));
        }
        let cmd = format!(
            "powershell -NoProfile -Command \"try {{ Copy-Item -LiteralPath {t} -Destination {d} -Force -ErrorAction Stop }} finally {{ Remove-Item -LiteralPath {t} -Force -ErrorAction SilentlyContinue }}\"",
            t = ps_escape(&temp_path),
            d = ps_escape(path)
        );
        self.exec_command(&cmd).await.map(|_| ())
    }

    /// Stage `content` in /tmp, then `cat` it over `path` on the remote host:
    /// as the login user, escalating if that is refused, or elevated outright.
    /// The staging file is removed whatever happens.
    async fn write_staged(&self, path: &str, content: &[u8], always_sudo: bool) -> Result<(), String> {
        let staged = format!("/tmp/servera-save-{}", uuid::Uuid::new_v4().simple());
        let result = async {
            self.stage(&staged, content).await?;
            // `cat > path` and not `cp`: it opens the target the same way (in
            // place, through a symlink), but a directory is an error rather
            // than somewhere to drop a copy, and it is the same on GNU, BSD
            // and BusyBox. Under `sh -c` so the login shell (fish, csh, a
            // .bashrc that sets noclobber) has no say in what `>` means.
            let inner = format!("cat -- {} > {}", shell_escape(&staged), shell_escape(path));
            let cmd = format!("sh -c {}", shell_escape(&inner));
            let label = format!("Save {path} as root");
            let intent = Intent::Change(Some(&label));
            let out = if always_sudo {
                self.sudo_full(&cmd, intent).await?
            } else {
                self.exec_elevated(&cmd, intent).await?
            };
            strict(out).map(|_| ())
        }
        .await;
        // Bounded: on a connection already stuck (data that will not get
        // through blocks everything sent after it) this would otherwise hang,
        // and the save with it, instead of reporting why it failed.
        let rm = format!("rm -f -- {}", shell_escape(&staged));
        let _ = tokio::time::timeout(Duration::from_secs(10), self.exec_command_full(&rm)).await;
        result
    }

    /// Write `content` to a new staging file and confirm all of it landed.
    /// EXCLUDE refuses a name that already exists, so nothing planted in /tmp
    /// can redirect the write; 0600 keeps the contents of a file being saved
    /// elevated (a key, /etc/shadow) away from other users while it waits.
    async fn stage(&self, staged: &str, content: &[u8]) -> Result<(), String> {
        let attrs = FileAttributes { permissions: Some(0o600), ..FileAttributes::empty() };
        let size = self
            .sftp_call(|s| async move {
                let flags = OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE;
                let mut file = s.open_with_flags_and_attributes(staged, flags, attrs).await?;
                file.write_all(content).await?;
                file.shutdown().await?;
                Ok(s.metadata(staged).await?.len())
            })
            .await
            .map_err(|e| format!("The new contents did not reach the server ({e}); the file was not changed"))?;
        if size != content.len() as u64 {
            return Err(format!(
                "The staged copy is {size} bytes, not {}; the file was left untouched",
                content.len()
            ));
        }
        Ok(())
    }

    // ── Rename, create, delete ────────────────────────────────────────────────

    pub async fn sftp_rename(&self, old_path: &str, new_path: &str) -> Result<(), String> {
        self.with_sudo_fallback(
            self.sftp_call(|s| async move { s.rename(old_path, new_path).await }),
            async {
                let cmd = match self.remote_os {
                    RemoteOs::Windows => format!(
                        "powershell -NoProfile -Command \"Move-Item -LiteralPath {} -Destination {} -Force\"",
                        ps_escape(old_path),
                        ps_escape(new_path)
                    ),
                    _ => format!("mv -f {} {}", shell_escape(old_path), shell_escape(new_path)),
                };
                self.run_elevated_or_plain(&cmd).await.map(|_| ())
            },
        )
        .await
    }

    pub async fn sftp_create_dir(&self, path: &str) -> Result<(), String> {
        self.with_sudo_fallback(
            self.sftp_call(|s| async move { s.create_dir(path).await }),
            async {
                let cmd = match self.remote_os {
                    RemoteOs::Windows => format!(
                        "powershell -NoProfile -Command \"New-Item -ItemType Directory -Path {} -Force\"",
                        ps_escape(path)
                    ),
                    _ => format!("mkdir -p {}", shell_escape(path)),
                };
                self.run_elevated_or_plain(&cmd).await.map(|_| ())
            },
        )
        .await
    }

    pub async fn sftp_create_file(&self, path: &str) -> Result<(), String> {
        self.with_sudo_fallback(
            async {
                let session = self.sftp().await?;
                let file = match session.create(path).await {
                    Ok(f) => f,
                    Err(e) => {
                        if !matches!(e, SftpError::Status(_)) {
                            self.reset_sftp().await;
                        }
                        return Err(e.to_string());
                    }
                };
                file.close().await.map_err(|e| e.to_string())
            },
            async {
                let cmd = match self.remote_os {
                    RemoteOs::Windows => format!(
                        "powershell -NoProfile -Command \"New-Item -ItemType File -Path {} -Force\"",
                        ps_escape(path)
                    ),
                    _ => format!("touch {}", shell_escape(path)),
                };
                self.run_elevated_or_plain(&cmd).await.map(|_| ())
            },
        )
        .await
    }

    pub async fn sftp_delete(&self, path: &str, is_dir: bool) -> Result<(), String> {
        self.with_sudo_fallback(
            async {
                if is_dir {
                    self.delete_recursive(path).await
                } else {
                    self.sftp_call(|s| async move { s.remove_file(path).await })
                        .await
                        .map_err(|e| format!("Unlink failed: {}", e))
                }
            },
            // A recursive delete can be denied partway through; the elevated
            // `rm -rf` below removes whatever the first pass left behind.
            self.sftp_delete_sudo(path, is_dir),
        )
        .await
    }

    /// Remove a directory tree over SFTP: files as they are met, then the
    /// directories deepest-first. Iterative (a stack, not recursion) because an
    /// async fn cannot call itself without boxing.
    async fn delete_recursive(&self, root: &str) -> Result<(), String> {
        let session = self.sftp().await?;
        let mut to_visit = vec![root.to_string()];
        let mut visited = Vec::new();
        while let Some(dir) = to_visit.pop() {
            let nodes = list_dir(&session, &dir).await.map_err(|e| e.to_string())?;
            for node in nodes {
                if node.is_dir {
                    to_visit.push(node.path);
                } else {
                    session
                        .remove_file(node.path.as_str())
                        .await
                        .map_err(|e| format!("Failed to delete {}: {}", node.path, e))?;
                }
            }
            visited.push(dir);
        }
        // Parents were visited before their children, so reversing removes
        // every directory only after what is inside it.
        for dir in visited.into_iter().rev() {
            session
                .remove_dir(dir.as_str())
                .await
                .map_err(|e| format!("rmdir failed: {}", e))?;
        }
        Ok(())
    }

    pub async fn sftp_delete_sudo(&self, path: &str, is_dir: bool) -> Result<(), String> {
        let cmd = match self.remote_os {
            RemoteOs::Windows => {
                if is_dir {
                    format!("powershell -NoProfile -Command \"Remove-Item -Path {} -Recurse -Force\"", ps_escape(path))
                } else {
                    format!("powershell -NoProfile -Command \"Remove-Item -Path {} -Force\"", ps_escape(path))
                }
            }
            _ => {
                if is_dir {
                    format!("rm -rf {}", shell_escape(path))
                } else {
                    format!("rm -f {}", shell_escape(path))
                }
            }
        };
        // Windows uses PowerShell (no sudo); Unix escalates through sudo.
        self.run_elevated_or_plain(&cmd).await.map(|_| ())
    }

    // ── Upload ────────────────────────────────────────────────────────────────

    /// Upload a local file or folder to the remote, on one SFTP channel opened
    /// for the whole operation.
    pub async fn sftp_upload(&self, app: &AppHandle, local_path: &str, remote_path: &str) -> Result<(), String> {
        let path = Path::new(local_path);
        let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
        let is_dir = path.is_dir();
        let result = self
            .with_sudo_fallback(
                async {
                    let sftp = self.open_sftp(true).await?;
                    let r = if is_dir {
                        self.upload_tree(app, &sftp, local_path, remote_path, &name).await
                    } else {
                        self.upload_file(app, &sftp, local_path, remote_path, &name, &name).await
                    };
                    let _ = sftp.close().await;
                    r
                },
                // Denied destination: stage in /tmp and move into place elevated.
                self.sftp_upload_sudo(app, local_path, remote_path),
            )
            .await;
        if let Err(ref e) = result {
            emit_error(app, &name, format!("Upload failed: {}", e), e);
        }
        result
    }

    /// Upload via /tmp or C:\Windows\Temp then elevated move — for paths that require elevated permissions.
    pub async fn sftp_upload_sudo(&self, app: &AppHandle, local_path: &str, remote_path: &str) -> Result<(), String> {
        let path = Path::new(local_path);
        let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
        let is_dir = path.is_dir();
        let timestamp = unix_millis();

        let temp_remote = match self.remote_os {
            RemoteOs::Windows => format!("C:\\Windows\\Temp\\servera_sudo_{}", timestamp),
            _ => format!("/tmp/servera_sudo_{}", timestamp),
        };

        // Upload to temp staging area first (user usually has write access there)
        let sftp = self.open_sftp(true).await?;
        let staged = if is_dir {
            self.upload_tree(app, &sftp, local_path, &temp_remote, &name).await
        } else {
            self.upload_file(app, &sftp, local_path, &temp_remote, &name, &name).await
        };
        let _ = sftp.close().await; // before the exec commands below

        if let Err(ref e) = staged {
            emit_error(app, &name, format!("Upload to staging failed: {}", e), e);
            return staged;
        }

        // Move from temp to final destination with elevation.
        //
        // Directories are merged into the destination rather than moved onto it:
        // `mv dirA dirB` puts dirA *inside* dirB when dirB already exists, and it
        // often does — either from an earlier upload or from the plain attempt
        // that created the directory before being denied further down the tree.
        let (mv_cmd, rm_cmd) = match self.remote_os {
            RemoteOs::Windows => (
                if is_dir {
                    format!(
                        "powershell -NoProfile -Command \"New-Item -ItemType Directory -Path {0} -Force | Out-Null; Copy-Item -Path {1} -Destination {0} -Recurse -Force\"",
                        ps_escape(remote_path),
                        ps_escape(&format!("{}\\*", temp_remote))
                    )
                } else {
                    format!(
                        "powershell -NoProfile -Command \"Move-Item -Path {} -Destination {} -Force\"",
                        ps_escape(&temp_remote),
                        ps_escape(remote_path)
                    )
                },
                format!("powershell -NoProfile -Command \"Remove-Item -Path {} -Recurse -Force\"", ps_escape(&temp_remote)),
            ),
            _ => (
                // Inner command only — exec_command_sudo adds the elevation.
                if is_dir {
                    format!(
                        "mkdir -p {dest} && cp -a {tmp}/. {dest}/",
                        dest = shell_escape(remote_path),
                        tmp = shell_escape(&temp_remote)
                    )
                } else {
                    format!("mv -f {} {}", shell_escape(&temp_remote), shell_escape(remote_path))
                },
                format!("rm -rf {}", shell_escape(&temp_remote)),
            ),
        };

        let mv_result = match self.remote_os {
            RemoteOs::Windows => self.exec_command(&mv_cmd).await,
            _ => self.exec_command_sudo(&mv_cmd).await,
        };
        if let Err(e) = mv_result {
            let _ = self.exec_command(&rm_cmd).await;
            emit_error(app, &name, format!("Elevated move failed: {}", e), &e);
            return Err(format!("Elevated move failed: {}", e));
        }

        // A directory was copied, not moved, so the staging tree is still there.
        // It may now be root-owned, hence the elevated removal.
        if is_dir {
            // Our own staging copy: nothing of the user's to confirm.
            let _ = match self.remote_os {
                RemoteOs::Windows => self.exec_command(&rm_cmd).await,
                _ => self.exec_command_sudo_read(&rm_cmd).await,
            };
        }

        emit_progress(
            app,
            serde_json::json!({
                "root_name": name, "filename": name, "status": "finished", "progress": 1.0,
                "details": format!("Uploaded {} (with sudo)", name)
            }),
        );
        Ok(())
    }

    async fn upload_file(
        &self,
        app: &AppHandle,
        sftp: &SftpSession,
        local_path: &str,
        remote_path: &str,
        filename: &str,
        root_name: &str,
    ) -> Result<(), String> {
        let mut local = tokio::fs::File::open(local_path).await.map_err(|e| e.to_string())?;
        let file_size = local.metadata().await.map(|m| m.len()).unwrap_or(0);
        let mut remote = sftp.create(remote_path).await.map_err(|e| e.to_string())?;
        let mut transferred: u64 = 0;
        let mut buf = vec![0u8; TRANSFER_CHUNK_SIZE];
        loop {
            let n = local.read(&mut buf).await.map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            remote.write_all(&buf[..n]).await.map_err(|e| e.to_string())?;
            transferred += n as u64;
            let progress = if file_size > 0 { transferred as f64 / file_size as f64 } else { 1.0 };
            emit_progress(
                app,
                serde_json::json!({
                    "root_name": root_name, "filename": filename, "status": "uploading", "progress": progress,
                    "details": format!("Uploading {} ({:.1}MB/{:.1}MB)", filename, transferred as f64 / 1_048_576.0, file_size as f64 / 1_048_576.0)
                }),
            );
        }
        // Waits for every outstanding write to be acknowledged, so a failure
        // surfaces here instead of after "finished" has been reported.
        remote.shutdown().await.map_err(|e| e.to_string())?;
        emit_progress(
            app,
            serde_json::json!({
                "root_name": root_name, "filename": filename, "status": "finished", "progress": 1.0,
                "details": format!("Uploaded {}", filename)
            }),
        );
        Ok(())
    }

    async fn upload_tree(
        &self,
        app: &AppHandle,
        sftp: &SftpSession,
        local_path: &str,
        remote_path: &str,
        root_name: &str,
    ) -> Result<(), String> {
        // Create the root remote directory. A directory that already exists is
        // fine (the common redeploy case) — only a real failure (permission,
        // path-is-a-file) should abort.
        let root_is_dir = sftp.metadata(remote_path).await.map(|m| m.is_dir()).unwrap_or(false);
        if !root_is_dir {
            sftp.create_dir(remote_path)
                .await
                .map_err(|e| format!("Cannot create remote directory {}: {}", remote_path, e))?;
        }

        let walk_root = local_path.to_string();
        let entries: Vec<walkdir::DirEntry> = tokio::task::spawn_blocking(move || {
            walkdir::WalkDir::new(walk_root).into_iter().filter_map(|e| e.ok()).collect()
        })
        .await
        .map_err(|e| e.to_string())?;

        let local_root = Path::new(local_path);
        let total = entries.len();
        for (i, entry) in entries.iter().enumerate() {
            let path = entry.path();
            let relative = path.strip_prefix(local_root).map_err(|e| e.to_string())?;
            // Skip the root entry itself (relative == "")
            if relative.as_os_str().is_empty() {
                continue;
            }
            let remote_item = Path::new(remote_path).join(relative).to_string_lossy().replace('\\', "/");
            let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
            if path.is_dir() {
                let _ = sftp.create_dir(remote_item.as_str()).await; // sub-dirs: best effort
            } else {
                emit_progress(
                    app,
                    serde_json::json!({
                        "root_name": root_name, "filename": name, "status": "uploading",
                        "progress": (i as f32 / total as f32),
                        "details": format!("Uploading {} ({}/{})", name, i + 1, total)
                    }),
                );
                self.upload_file(app, sftp, &path.to_string_lossy(), &remote_item, &name, root_name).await?;
            }
        }
        emit_progress(
            app,
            serde_json::json!({
                "root_name": root_name, "status": "finished", "progress": 1.0, "details": "Upload completed"
            }),
        );
        Ok(())
    }

    // ── Download ──────────────────────────────────────────────────────────────

    /// Download a remote file or folder to local, on one SFTP channel opened
    /// for the whole operation.
    pub async fn sftp_download(&self, app: &AppHandle, remote_path: &str, local_path: &str) -> Result<(), String> {
        let name = Path::new(remote_path).file_name().unwrap_or_default().to_string_lossy().to_string();
        let result = self
            .with_sudo_fallback(
                self.download(app, remote_path, local_path, &name),
                self.sftp_download_sudo(app, remote_path, local_path, &name),
            )
            .await;
        if let Err(ref e) = result {
            emit_error(app, &name, format!("Download failed: {}", e), e);
        }
        result
    }

    async fn download(&self, app: &AppHandle, remote_path: &str, local_path: &str, name: &str) -> Result<(), String> {
        let sftp = self.open_sftp(true).await?;
        let result = async {
            let meta = sftp.metadata(remote_path).await.map_err(|e| e.to_string())?;
            if meta.is_dir() {
                self.download_tree(app, &sftp, remote_path, local_path, name).await
            } else {
                self.download_file(app, &sftp, remote_path, local_path, name, name, meta.len()).await
            }
        }
        .await;
        let _ = sftp.close().await;
        result
    }

    /// Download a source the login user cannot read: copy it to a staging area
    /// under /tmp as root, hand ownership to the login user, then pull it over
    /// SFTP normally. The staging copy is always removed, success or not.
    async fn sftp_download_sudo(&self, app: &AppHandle, remote_path: &str, local_path: &str, name: &str) -> Result<(), String> {
        if self.remote_os == RemoteOs::Windows {
            return Err(format!("Cannot read {}: permission denied", remote_path));
        }
        let staging = format!("/tmp/servera_dl_{}", unix_millis());
        let owner = self.login_identity().await?;

        // -a preserves the tree; the chown/chmod is what makes the copy
        // readable over SFTP, which still runs as the unprivileged login user.
        let prepare = format!(
            "mkdir -p {s} && cp -a {src} {s}/ && chown -R {o} {s} && chmod -R u+rwX {s}",
            s = shell_escape(&staging),
            src = shell_escape(remote_path),
            o = shell_escape(&owner),
        );
        self.exec_command_sudo_read(&prepare)
            .await
            .map_err(|e| format!("Could not stage {} for download: {}", remote_path, e))?;

        let staged = format!("{}/{}", staging, name);
        let result = self.download(app, &staged, local_path, name).await;
        let _ = self.exec_command_sudo_read(&format!("rm -rf {}", shell_escape(&staging))).await;
        result
    }

    async fn download_file(
        &self,
        app: &AppHandle,
        sftp: &SftpSession,
        remote_path: &str,
        local_path: &str,
        filename: &str,
        root_name: &str,
        file_size: u64,
    ) -> Result<(), String> {
        let mut remote = sftp.open(remote_path).await.map_err(|e| e.to_string())?;
        let mut local = tokio::fs::File::create(local_path).await.map_err(|e| e.to_string())?;
        let mut transferred: u64 = 0;
        let mut buf = vec![0u8; TRANSFER_CHUNK_SIZE];
        loop {
            let n = remote.read(&mut buf).await.map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            local.write_all(&buf[..n]).await.map_err(|e| e.to_string())?;
            transferred += n as u64;
            let progress = if file_size > 0 { transferred as f64 / file_size as f64 } else { 1.0 };
            emit_progress(
                app,
                serde_json::json!({
                    "root_name": root_name, "filename": filename, "status": "downloading", "progress": progress,
                    "details": format!("Downloading {} ({:.1}MB/{:.1}MB)", filename, transferred as f64 / 1_048_576.0, file_size as f64 / 1_048_576.0)
                }),
            );
        }
        local.flush().await.map_err(|e| e.to_string())?;
        emit_progress(
            app,
            serde_json::json!({
                "root_name": root_name, "filename": filename, "status": "finished", "progress": 1.0,
                "details": format!("Downloaded {}", filename)
            }),
        );
        Ok(())
    }

    /// Download a directory tree. Iterative (a stack of directory pairs, not
    /// recursion) because an async fn cannot call itself without boxing.
    async fn download_tree(
        &self,
        app: &AppHandle,
        sftp: &SftpSession,
        remote_path: &str,
        local_path: &str,
        root_name: &str,
    ) -> Result<(), String> {
        let mut pending = vec![(remote_path.to_string(), local_path.to_string())];
        while let Some((remote_dir, local_dir)) = pending.pop() {
            tokio::fs::create_dir_all(&local_dir).await.map_err(|e| e.to_string())?;
            for node in list_dir(sftp, &remote_dir).await.map_err(|e| e.to_string())? {
                let local_item = Path::new(&local_dir).join(&node.name).to_string_lossy().to_string();
                if node.is_dir {
                    pending.push((node.path, local_item));
                } else {
                    self.download_file(app, sftp, &node.path, &local_item, &node.name, root_name, node.size).await?;
                }
            }
        }
        emit_progress(
            app,
            serde_json::json!({
                "root_name": root_name, "status": "finished", "progress": 1.0, "details": "Download completed"
            }),
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_rejects_a_failed_command_even_when_it_printed_output() {
        let out = |stdout: &str, stderr: &str, code| CmdOutput { stdout: stdout.into(), stderr: stderr.into(), code };
        assert_eq!(strict(out("aGVs\n", "", 0)), Ok("aGVs\n".to_string()));
        // A read that died halfway: partial output must not pass as the file.
        assert_eq!(strict(out("aGVs", "base64: read error: Input/output error", 1)), Err("base64: read error: Input/output error".to_string()));
        assert_eq!(strict(out("aGVs", "", -1)), Err("Command failed (exit -1)".to_string()));
    }

    #[test]
    fn permission_errors_are_recognised_in_every_shape_a_server_reports_them() {
        // russh-sftp's rendering of SSH_FX_PERMISSION_DENIED.
        assert!(is_permission_error("Permission denied: Permission denied"));
        // A refused write, surfaced through the I/O layer with the server's text.
        assert!(is_permission_error("Permission denied"));
        assert!(is_permission_error("Operation not permitted"));
        assert!(is_permission_error("[SFTP(3)] failed"));
        // A missing file is not a privilege problem; escalating would mask it.
        assert!(!is_permission_error("No such file: No such file"));
        assert!(!is_permission_error("Timeout"));
    }

    #[test]
    fn remote_paths_join_without_a_doubled_slash() {
        assert_eq!(join_remote("/", "etc"), "/etc");
        assert_eq!(join_remote("/home/u/", "x"), "/home/u/x");
        assert_eq!(join_remote("/home/u", "x"), "/home/u/x");
    }

    #[test]
    fn directories_sort_before_files_then_by_name_ignoring_case() {
        let node = |name: &str, is_dir: bool| FileNode {
            name: name.into(),
            path: format!("/{name}"),
            is_dir,
            size: 0,
        };
        let mut nodes = vec![node("b.txt", false), node("Zeta", true), node("a.txt", false), node("alpha", true)];
        sort_nodes(&mut nodes);
        let order: Vec<_> = nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(order, ["alpha", "Zeta", "a.txt", "b.txt"]);
    }
}
