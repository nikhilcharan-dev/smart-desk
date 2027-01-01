//! The Tauri commands, one module per feature.
//!
//! A command that is not `async` runs on the UI thread and freezes the window
//! until it returns, so anything touching the disk, the keyring or another
//! program is marked `#[tauri::command(async)]`. Two kinds stay on the UI thread
//! on purpose, because it runs them one at a time and in order: terminal input
//! (keystrokes must not overtake each other), and the commands that load, change
//! and save a store (two at once would lose one of the changes).

pub(crate) mod ai;
pub(crate) mod docker;
pub(crate) mod firewall;
pub(crate) mod fleet;
pub(crate) mod local;
pub(crate) mod logs;
pub(crate) mod profiles;
pub(crate) mod prompts;
pub(crate) mod services;
pub(crate) mod session;
pub(crate) mod sftp;
pub(crate) mod snippets;
pub(crate) mod ssh_config;
pub(crate) mod system;
pub(crate) mod tunnels;
pub(crate) mod vault;
pub(crate) mod vscode;
pub(crate) mod wireguard;
