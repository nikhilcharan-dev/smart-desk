# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project Overview

**Servera** is a cross-platform server management desktop application built with Tauri 2 + React 19, paired with a Next.js marketing website. The monorepo contains two sub-projects:

- **`servera-app/`** — Desktop app (Tauri + Vite + React)
- **`servera-web/`** — Marketing/download website (Next.js 16)

## Development Commands

### Desktop App (`servera-app/`)

```bash
cd servera-app
npm install                  # Install frontend dependencies
npm run dev                  # Start Vite dev server (port 3000)
npm run build                # Build frontend to dist/
npm run lint                 # ESLint, then the hardcoded-colour check
npm run tauri dev            # Run full Tauri app (starts Vite + Rust backend)
npm run tauri build          # Build distributable (NSIS/DEB/AppImage)
```

Tauri dev auto-runs `npm run dev` before launching (configured in `tauri.conf.json` → `build.beforeDevCommand`).

### Rust Backend (`servera-app/src-tauri/`)

```bash
cd servera-app/src-tauri
cargo build                  # Build Rust backend only
cargo check                  # Type-check without building
cargo test                   # Run the Rust unit tests (NOT `cargo test --lib` — there is no lib target)
```

### Website (`servera-web/`)

```bash
cd servera-web
npm install
npm run dev                  # Next.js dev server
npm run build                # Production build
npm run start                # Start production server
npm run lint                 # Biome linting
npm run format               # Biome auto-format
```

## Architecture

### Desktop App — Two-Layer Architecture

**Frontend (React + Vite):**
- Entry: `servera-app/src/main.jsx` → `App.jsx`
- `App.jsx` has two states: unauthenticated (shows `ConnectionHub`/login) and connected (shows sidebar + active view).
  It only wires things together: the shell, split panes, reconnect, port forwarding and shortcuts
  are each a hook in `hooks/`, and the drawer is `components/TerminalDrawer/`
- Who is connected (host, user, credentials, profile id) is `context/connection.js`; read it with
  `useConnection()` rather than passing it down as props
- 18 feature views selected via sidebar navigation, defined in `constants.js` (plus Settings).
  `components/AppShell/views.jsx` says what each one renders, and `ViewHost.jsx` mounts them.
  All of them stay mounted once opened and are hidden with `display: none`, so any
  `setInterval` in a view keeps running unless it is gated — see `hooks/usePolling.js`
- Components in `servera-app/src/components/` — each is a self-contained feature panel (Dashboard, FileExplorer, SmartTerminal, ProcessManager, DockerManager, etc.)
- Global command palette triggered via Ctrl+K
- All Tauri backend calls use `invoke()` from `@tauri-apps/api/core`

**Backend (Rust + Tauri 2):**
- Entry: `servera-app/src-tauri/src/main.rs` — registers ~120 Tauri commands, and handles shutdown and
  crash reload. The commands are in `commands/`, one module per feature; `state.rs` holds `AppState`,
  `conn_for` and `blocking_exec`. A new command goes in its feature's module as `pub(crate)` and is
  registered by path in `main.rs`
- `russh_client.rs` — the SSH connection (`RusshExecConn`, on the `russh` crate): dial and ProxyJump chain, PTY, exec and sudo, log streams. Children: `russh_client_auth.rs` (agent, key file, password, keyboard-interactive/MFA) and `russh_client_files.rs` (SFTP and its sudo fallbacks)
- `russh_tunnel.rs` — `-L`/`-D`/`-R` tunnels over a `RusshExecConn`'s connection
- `ssh_client.rs` — types and helpers shared by the above (`RemoteOs`, `FileNode`, `CmdOutput`, sudo sentinels, shell escaping)
- `ai_provider.rs` — Multi-provider AI integration (Ollama, OpenAI, Gemini, AWS Bedrock) with streaming support
- `ai_config.rs` — AI configuration persistence to `~/.servera/ai_config.json`
- `profile_manager.rs` — SSH profile storage to `~/.servera/profiles.json`
- `local_ops.rs` — Local file ZIP/extract operations
- `vault.rs` — Secrets Vault storage
- `known_hosts.rs` — Host-key TOFU verification, prompted through the UI before any credential is sent
- `wireguard/` — WireGuard gateway; `resolve_first_hop` rewrites the dial target for wg-mode profiles
- `sudo_gate.rs` — the confirm / sudo-password dialog every privileged change waits on. `exec_command_sudo` / `_auto` are confirmed by the user before running as root; anything that only reads must use the `_read` variant (from the UI: `readOnly: true` on `exec_ssh_command`/`_sudo`), or panels and pollers will raise dialogs
- `ssh_config/`, `vscode_remote.rs`, `os_support/` — `~/.ssh/config` import, VS Code Remote launch, per-OS commands and parsers (metrics, package managers incl. apt/dnf/zypper/apk/pacman/brew/winget, `processes`, `ports`, `firewall` for ufw/firewalld, `services` for systemd/launchd/Windows services, `docker` for stats, inspect and Compose stacks)
- Credentials stored via OS keyring (`keyring` crate)
- `deploy_commands.rs` + `os_support/deploy/` — the Deployments view: finds MERN apps on the server, controls them, and deploys from git into `/srv/servera/apps/<name>/` (releases, PM2, nginx, certbot). Its shell scripts are in `os_support/deploy/scripts/`. App operations run as the login user; only server setup, nginx, certbot and other accounts' PM2 use root. PM2 and Docker env values are never sent to the UI

**Connections are per session id, not global.** `AppState.conns` maps a session id to one
`RusshExecConn` (one russh connection), and `russh_ptys` maps a terminal id to its PTY. The PTY,
every exec, the latency probe, SFTP, log streams and tunnels are all *channels* on that one
connection, so nothing queues behind a lock. Things that follow from that and are easy to get wrong:
- A split pane (`primary: false`) is a PTY channel on the host's existing connection
  (`find_conn_matching` / `dial_matches`), not a connection of its own. Closing it must close its
  channel: a dropped russh `Channel` is NOT closed on the server.
- A tunnel or log stream with no session of its own dials a connection and owns it, jump hosts
  included, for as long as it runs (`tunnel_handle` returns the owner to hold).
- Opening a channel costs a round trip, so a connection keeps two idle ones ready
  (`SPARE_CHANNELS`). Get session channels from `session_channel()`, never from russh directly.
- Commands that touch disk or block are `#[tauri::command(async)]`: a plain sync command runs on
  the UI thread and freezes the window. Terminal input stays sync to keep keystrokes in order.
- Keepalive is the transport's (russh), not the UI's: UI polling must never be what keeps a
  connection alive.
- A page that loads owns no sessions: `main.jsx` calls `disconnect_all` first, which is what
  cleans up after F5, the crash screen's Restart, and the reload `reload_after_crash` (main.rs,
  Windows only) does when the page's process dies. A command still running is left to finish
  before its connection closes, on purpose. App exit (`shutdown_all`) does not wait for it.
- There is no ssh2 any more. A russh failure is the error the user sees; nothing falls back.

**IPC Pattern:** React components call Rust functions via `invoke("command_name", { args })`. Rust functions are annotated with `#[tauri::command]` and registered in `main.rs` via `invoke_handler`.

### Website — Next.js App Router

- `servera-web/src/app/page.js` — Landing page with particle background (Three.js + GSAP)
- `servera-web/src/app/download/page.js` — Platform-aware download page
- `servera-web/src/app/feedback/page.js` — Feedback form
- API routes: `/api/downloads` and `/api/feedback` (Redis-backed via ioredis)
- `src/lib/redis.js` — Redis client singleton
- `src/lib/super_nova.js` — Three.js particle animation system

## Key Conventions

- **Frontend**: React 19 with hooks (no class components, no state management library). JSX files (not TSX).
- **Terminal typing**: `utils/terminalSpeed.js` draws typed characters before the server echoes
  them, on slow links only. It must never guess at a prompt that does not echo (passwords).
- **Styling**: A CSS file beside each component, all colours from the tokens in `index.css`
  (`--bg-*`, `--text-*`, `--border*`, `--accent-*`). A hex colour elsewhere fails `npm run lint`
  (exceptions are listed in `scripts/check-colors.mjs`). Scrollbars are styled once in `index.css`;
  do not set `scrollbar-width`, which overrides that style.
- **Accessibility**: a clickable row or card that holds buttons uses `clickable()` from
  `utils/a11y.js`; anything else clickable is a `<button>`.
- **Rust async**: Uses `tokio` runtime. SSH is async russh; `AppState` keeps its maps behind `std::sync::Mutex` (never held across an `.await`). `os_support` probes are synchronous, so commands reach them through `blocking_exec` inside `block_in_place`.
- **Linting**: ESLint for `servera-app`, Biome for `servera-web` — different tools, don't mix them.
- **Bundle targets**: Windows (NSIS), Linux (DEB + AppImage). macOS builds configured but no DMG target in current config.
- **App identifier**: `com.servera.smartdesk`
- **MSIX** (`servera-app/msix/`): `pack.ps1` wraps the built exe; the release workflow uploads it
  unsigned for the Microsoft Store. `install-local.ps1` builds, self-signs and installs it on this
  PC, with `%APPDATA%` redirection turned off so it shares data with the NSIS install. The Store
  package keeps redirection on, so its data is removed on uninstall.
- **Tests**: the Rust backend has `#[cfg(test)]` unit tests — run them with `cargo test`
  from `servera-app/src-tauri` (124 as of Dec 2026, in `known_hosts`, `os_support`, `russh_client`,
  `russh_tunnel`, `ssh_client` and `wireguard`). `cargo test --lib` fails: the crate is a
  binary, so the tests live in the `--bin servera` target. One more test, `live_rig`, is
  `#[ignore]`d: it needs three disposable Docker SSH containers (setup in the headers of
  `src/russh_client_live_test.rs` and `src/russh_client_features_live_test.rs`; `LIVE_ONLY=wg`
  also needs the WireGuard gateway container described there) and is run with
  `cargo test live_rig -- --ignored --nocapture --test-threads=1`. Never point it at a real host.
  `deploy_rig` (also `#[ignore]`d) does the same for Deployments against the container in
  `src-tauri/deploy-rig/` (setup in its Dockerfile header; run `reset.sh` before each run). Neither npm project (`servera-app` frontend, `servera-web`)
  has a JS test framework configured — no vitest/jest/playwright in either `package.json`.

## graphify

This project has a knowledge graph at graphify-out/ with god nodes, community structure, and cross-file relationships.

Rules:
- A name, string, route, or how a behaviour works: grep, then read the source.
- What uses a symbol, or how two things connect: `graphify explain "<symbol>"` or `graphify path "<A>" "<B>"`. `explain` lists only the first 20 links, so grep when you need every caller.
- When you don't know what to search for, `graphify query "<question>" --budget 600` can suggest files to start from. It can miss the right file, so confirm with grep.
- The graph can be older than the code, so read the source before changing it.
- After modifying code, run `graphify update .` to keep the graph current (AST-only, no API cost).
