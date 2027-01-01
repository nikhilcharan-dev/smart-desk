import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { lazy, memo, Suspense, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import "@xterm/xterm/css/xterm.css";
import { Terminal as TerminalIcon, RefreshCw, Sparkles, Palette, KeyRound, Plus, Columns2, Rows, Clock } from "lucide-react";

import "./App.css";
import { MAIN_SESSION_ID, fitAndResize, followSize } from "./utils/terminal";
import { enableGpuRenderer, predictEcho } from "./utils/terminalSpeed";
import {
    VAULT_SHORTCUT, isVaultShortcut, isSplitTerminalShortcut, isCloseSplitShortcut, isAppShortcut,
    focusedTerminalSession, acceptTerminalPastes,
} from "./utils/shortcuts";
import ConnectionHub from "./pages/login/Login.jsx";
import FileExplorerLayoutView from "./components/FileExplorer/FileExplorerLayout";
import DashboardView from "./components/Dashboard/Dashboard";
import SmartTerminalView from "./components/SmartTerminal/SmartTerminal";
import TerminalSplitPane from "./components/SmartTerminal/TerminalSplitPane";
import CommandHistoryPanel from "./components/SmartTerminal/CommandHistoryPanel";

// Views stay mounted once opened, so without `memo` anything that changes in
// App (a panel being dragged, a tab switch) would re-render every one of them.
// Pass them stable props: an inline function defeats it.
const lazyView = (load) => lazy(() => load().then((m) => ({ default: memo(m.default) })));
const Dashboard = memo(DashboardView);
const FileExplorerLayout = memo(FileExplorerLayoutView);
const SmartTerminal = memo(SmartTerminalView);
const TopBar = memo(TopBarView);

const TermHub = lazyView(() => import("./components/TermHub/TermHub"));
const SettingsHub = lazyView(() => import("./components/Settings/SettingsHub"));
import ErrorBoundary from "./components/ErrorBoundary";

// New Phase 2 Components
import CommandPalette from "./components/CommandPalette/CommandPalette";
const ProcessManager = lazyView(() => import("./components/ProcessManager/ProcessManager"));
const ServiceManager = lazyView(() => import("./components/ServiceManager/ServiceManager"));
const PortScanner = lazyView(() => import("./components/PortScanner/PortScanner"));
const Snippets = lazyView(() => import("./components/Snippets/Snippets"));
const LogViewer = lazyView(() => import("./components/LogViewer/LogViewer"));
const DockerManager = lazyView(() => import("./components/DockerManager/DockerManager"));
const Deployments = lazyView(() => import("./components/Deployments/Deployments"));
const FirewallManager = lazyView(() => import("./components/FirewallManager/FirewallManager"));
const PackageManager = lazyView(() => import("./components/PackageManager/PackageManager"));
import PermissionModal from "./components/FileExplorer/PermissionModal";
import MfaModal from "./components/Common/MfaModal";
import SudoModal from "./components/Common/SudoModal";
import HostKeyModal from "./components/Common/HostKeyModal";
const TunnelManager = lazyView(() => import("./components/TunnelManager/TunnelManager"));
const FleetRunner = lazyView(() => import("./components/FleetRunner/FleetRunner"));
const PlaybookRunner = lazyView(() => import("./components/PlaybookRunner/PlaybookRunner"));
const CloudBrowser = lazyView(() => import("./components/CloudBrowser/CloudBrowser"));
import TopBarView from "./components/TopBar/TopBar";
import Sidebar from "./components/Sidebar/Sidebar";
import QuickVaultModal from "./components/Vault/QuickVaultModal";
const VaultManager = lazyView(() => import("./components/Vault/VaultManager"));
import Modal from "./components/Common/Modal";
import { DEFAULT_SIDEBAR_ITEMS } from "./constants";
import StartupAnimation from "./components/StartupAnimation/StartupAnimation";

// Shown while a view's code chunk loads on first visit.
function ViewFallback() {
    return (
        <div style={{ flex: 1, display: "flex", alignItems: "center", justifyContent: "center", color: "#6b7280" }}>
            <RefreshCw size={18} style={{ animation: "spin 1s linear infinite" }} />
        </div>
    );
}

// Matches "localhost:PORT" / "127.0.0.1:PORT" printed by dev servers in
// terminal output, so they can be forwarded and opened in Cloud Browser.
const LOCAL_LINK_RE = /\b(?:localhost|127\.0\.0\.1):(\d{2,5})\b/g;

// Only these views mount on connect. Every other view mounts the first time it
// is opened (see the activeView effect) and, once mounted, never unmounts —
// scroll position, filters and open panels survive a tab switch. Their code is
// a React.lazy chunk, so nothing else is parsed or run, and none of their
// mount-time commands (ufw status, ss, docker ps, apt list, ...) reach the
// server, until the user actually opens them.
//
// 'terminal' is in the list deliberately and is never unmounted or gated: the
// shell has to stay alive for the whole login session so in-progress work is
// never lost.
const WARMUP_VIEWS = ["dashboard", "files", "terminal"];
// Only long enough to let the dashboard paint first: commands run side by side,
// so the views do not wait for one another.
const WARMUP_STAGGER_MS = 150;

// Ceiling on silent reconnects after a dropped session, and how long the
// connection must hold before that budget is handed back.
const AUTO_RECONNECT_MAX_ATTEMPTS = 3;
const AUTO_RECONNECT_RESET_MS = 60_000;

/* ─────────────────────────────────────
   TERMINAL THEMES
───────────────────────────────────── */
const TERMINAL_THEMES = [
    {
        id: "hacker",
        name: "Hacker Green",
        swatch: "#0b0e14", accent: "#4af626",
        theme: { background: "#0b0e14", foreground: "#4af626", cursor: "#4af626", selection: "#1c2230",
            black: "#0b0e14", red: "#ff5555", green: "#4af626", yellow: "#f1fa8c",
            blue: "#6272a4", magenta: "#ff79c6", cyan: "#8be9fd", white: "#f8f8f2",
            brightBlack: "#44475a", brightRed: "#ff6e6e", brightGreen: "#69ff47", brightYellow: "#ffffa5",
            brightBlue: "#d6acff", brightMagenta: "#ff92df", brightCyan: "#a4ffff", brightWhite: "#ffffff" },
    },
    {
        id: "github-dark",
        name: "GitHub Dark",
        swatch: "#0d1117", accent: "#58a6ff",
        theme: { background: "#0d1117", foreground: "#c9d1d9", cursor: "#58a6ff", selection: "#1c2a42",
            black: "#0d1117", red: "#ff7b72", green: "#3fb950", yellow: "#d29922",
            blue: "#58a6ff", magenta: "#bc8cff", cyan: "#39c5cf", white: "#b1bac4",
            brightBlack: "#6e7681", brightRed: "#ffa198", brightGreen: "#56d364", brightYellow: "#e3b341",
            brightBlue: "#79c0ff", brightMagenta: "#d2a8ff", brightCyan: "#56d4dd", brightWhite: "#f0f6fc" },
    },
    {
        id: "dracula",
        name: "Dracula",
        swatch: "#282a36", accent: "#bd93f9",
        theme: { background: "#282a36", foreground: "#f8f8f2", cursor: "#f8f8f0", selection: "#44475a",
            black: "#21222c", red: "#ff5555", green: "#50fa7b", yellow: "#f1fa8c",
            blue: "#bd93f9", magenta: "#ff79c6", cyan: "#8be9fd", white: "#f8f8f2",
            brightBlack: "#6272a4", brightRed: "#ff6e6e", brightGreen: "#69ff47", brightYellow: "#ffffa5",
            brightBlue: "#d6acff", brightMagenta: "#ff92df", brightCyan: "#a4ffff", brightWhite: "#ffffff" },
    },
    {
        id: "nord",
        name: "Nord",
        swatch: "#2e3440", accent: "#88c0d0",
        theme: { background: "#2e3440", foreground: "#d8dee9", cursor: "#d8dee9", selection: "#434c5e",
            black: "#3b4252", red: "#bf616a", green: "#a3be8c", yellow: "#ebcb8b",
            blue: "#81a1c1", magenta: "#b48ead", cyan: "#88c0d0", white: "#e5e9f0",
            brightBlack: "#4c566a", brightRed: "#bf616a", brightGreen: "#a3be8c", brightYellow: "#ebcb8b",
            brightBlue: "#81a1c1", brightMagenta: "#b48ead", brightCyan: "#8fbcbb", brightWhite: "#eceff4" },
    },
    {
        id: "monokai",
        name: "Monokai",
        swatch: "#272822", accent: "#a6e22e",
        theme: { background: "#272822", foreground: "#f8f8f2", cursor: "#f8f8f0", selection: "#49483e",
            black: "#272822", red: "#f92672", green: "#a6e22e", yellow: "#f4bf75",
            blue: "#66d9e8", magenta: "#ae81ff", cyan: "#a1efe4", white: "#f8f8f2",
            brightBlack: "#75715e", brightRed: "#f92672", brightGreen: "#a6e22e", brightYellow: "#f4bf75",
            brightBlue: "#66d9e8", brightMagenta: "#ae81ff", brightCyan: "#a1efe4", brightWhite: "#f9f8f5" },
    },
    {
        id: "solarized",
        name: "Solarized Dark",
        swatch: "#002b36", accent: "#268bd2",
        theme: { background: "#002b36", foreground: "#839496", cursor: "#839496", selection: "#073642",
            black: "#073642", red: "#dc322f", green: "#859900", yellow: "#b58900",
            blue: "#268bd2", magenta: "#d33682", cyan: "#2aa198", white: "#eee8d5",
            brightBlack: "#002b36", brightRed: "#cb4b16", brightGreen: "#586e75", brightYellow: "#657b83",
            brightBlue: "#839496", brightMagenta: "#6c71c4", brightCyan: "#93a1a1", brightWhite: "#fdf6e3" },
    },
    {
        id: "one-dark",
        name: "One Dark",
        swatch: "#282c34", accent: "#61afef",
        theme: { background: "#282c34", foreground: "#abb2bf", cursor: "#528bff", selection: "#3e4451",
            black: "#282c34", red: "#e06c75", green: "#98c379", yellow: "#e5c07b",
            blue: "#61afef", magenta: "#c678dd", cyan: "#56b6c2", white: "#abb2bf",
            brightBlack: "#5c6370", brightRed: "#e06c75", brightGreen: "#98c379", brightYellow: "#e5c07b",
            brightBlue: "#61afef", brightMagenta: "#c678dd", brightCyan: "#56b6c2", brightWhite: "#ffffff" },
    },
];

export default function App() {
    const [showStartup, setShowStartup] = useState(true);
    const [loginEntering, setLoginEntering] = useState(false);
    const [connected, setConnected] = useState(false);
    const [ip, setIp] = useState("");
    const [user, setUser] = useState("");
    const [profileName, setProfileName] = useState("");
    const [connectedProfileId, setConnectedProfileId] = useState(null);
    // Held only for the lifetime of the session so TunnelManager can open
    // new tunnels with the same credentials used to connect.
    const [connPort, setConnPort] = useState(22);
    const [connPassword, setConnPassword] = useState("");
    const [connPrivateKey, setConnPrivateKey] = useState("");
    const [connProxyJump, setConnProxyJump] = useState("");
    const [isReconnecting, setIsReconnecting] = useState(false);
    // Set when the backend reports the transport died under us, cleared once a
    // reconnect succeeds. Drops used to be silent — the reader thread emitted
    // `ssh-error:<id>` and nothing listened, so the first sign of trouble was a
    // command failing minutes later.
    const [connectionLost, setConnectionLost] = useState(null);
    // Budget for silent reconnect attempts, so a flapping host cannot put the
    // app in a reconnect loop. Reset by a manual retry or a stable minute.
    const autoReconnectRef = useRef({ attempts: 0, lastAt: 0 });
    // eslint-disable-next-line no-unused-vars
    const [hostFingerprint, setHostFingerprint] = useState("");

    // Views: 'dashboard' | 'files' | 'terminal' | 'termhub' | 'processes' | 'ports' | 'logs' | 'snippets' | 'ai-settings'
    const [activeView, setActiveView] = useState("dashboard");

    // Which views have been mounted. A view is added when it is first opened
    // and never removed, so its state (scroll position, filters, an open
    // terminal) survives switching away. See WARMUP_VIEWS.
    const [mountedViews, setMountedViews] = useState(() => new Set());

    // On connect only the warm views mount, the visible one first.
    useEffect(() => {
        if (!connected) {
            setMountedViews(new Set());
            return;
        }
        setMountedViews(new Set([WARMUP_VIEWS[0]]));

        const mount = (id) =>
            setMountedViews(prev => (prev.has(id) ? prev : new Set(prev).add(id)));

        const timers = WARMUP_VIEWS.slice(1).map((id, i) =>
            setTimeout(() => mount(id), (i + 1) * WARMUP_STAGGER_MS)
        );
        return () => timers.forEach(clearTimeout);
    }, [connected]);

    // Opening a view mounts it (first visit) right away.
    useEffect(() => {
        if (!connected) return;
        setMountedViews(prev => (prev.has(activeView) ? prev : new Set(prev).add(activeView)));
    }, [connected, activeView]);
    const [isConnecting, setIsConnecting] = useState(false);
    const [cmdOpen, setCmdOpen] = useState(false);
    const [quickVaultOpen, setQuickVaultOpen] = useState(false);
    // The terminal a secret picked in the Quick Vault is pasted into: the one
    // that had focus when the vault opened, or the one whose Vault button
    // opened it. Null (opened from anywhere else) means copy only.
    const [vaultPasteTarget, setVaultPasteTarget] = useState(null);
    const quickVaultOpenRef = useRef(false);
    quickVaultOpenRef.current = quickVaultOpen;
    const openQuickVault = useCallback((target) => {
        setVaultPasteTarget(target ?? focusedTerminalSession());
        setQuickVaultOpen(true);
    }, []);

    // Sidebar customization — persisted to localStorage
    // Merges any newly added DEFAULT_SIDEBAR_ITEMS so existing users see new features
    const [sidebarItems, setSidebarItemsRaw] = useState(() => {
        const allIds = DEFAULT_SIDEBAR_ITEMS.map(i => i.id);
        try {
            const saved = localStorage.getItem('sidebarItems');
            if (saved) {
                const parsed = JSON.parse(saved);
                if (Array.isArray(parsed) && parsed.length > 0) {
                    const savedSet = new Set(parsed);
                    const missing = allIds.filter(id => !savedSet.has(id));
                    if (missing.length > 0) {
                        const merged = [...parsed, ...missing];
                        localStorage.setItem('sidebarItems', JSON.stringify(merged));
                        return merged;
                    }
                    return parsed;
                }
            }
        } catch { /* ignore parse errors */ }
        return allIds;
    });
    const setSidebarItems = useCallback((items) => {
        setSidebarItemsRaw(items);
        localStorage.setItem('sidebarItems', JSON.stringify(items));
    }, []);

    // Multi-pane Terminal State
    const [terminalPanes, setTerminalPanes] = useState([
        { id: MAIN_SESSION_ID, title: "Terminal 1 (Primary)", isPrimary: true },
    ]);
    const [activeTermPaneId, setActiveTermPaneId] = useState(MAIN_SESSION_ID);
    const [termSplitLayout, setTermSplitLayout] = useState("columns"); // 'columns' | 'rows'
    const [termSplitRatio, setTermSplitRatio] = useState(50); // % for first pane when 2 panes
    const activeTermPaneIdRef = useRef(activeTermPaneId);
    activeTermPaneIdRef.current = activeTermPaneId;
    const terminalPanesRef = useRef(terminalPanes);
    terminalPanesRef.current = terminalPanes;

    const termSplitResizerDragging = useRef(false);
    const termMultiPanesRef = useRef(null);
    const openSplitTerminalRef = useRef(null);
    const closeSplitTerminalRef = useRef(null);

    // Global listeners: Command Palette (Ctrl+K), Quick Vault (Ctrl+Shift+S),
    // Split Terminal (Alt+T / Alt+W). The only place these act: terminals just
    // swallow them (see utils/shortcuts.js).
    useEffect(() => {
        const handleKeyDown = (e) => {
            if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') {
                e.preventDefault();
                setCmdOpen(prev => !prev);
            }
            if (isVaultShortcut(e)) {
                e.preventDefault();
                if (quickVaultOpenRef.current) setQuickVaultOpen(false);
                else openQuickVault();
            }
            if (isSplitTerminalShortcut(e)) {
                e.preventDefault();
                openSplitTerminalRef.current?.();
            }
            if (isCloseSplitShortcut(e)) {
                e.preventDefault();
                // The terminal being typed in, else the pane last clicked; only
                // ever a split pane of this drawer, never the primary or a
                // TermHub session.
                const pane = focusedTerminalSession() ?? activeTermPaneIdRef.current;
                if (pane !== MAIN_SESSION_ID && terminalPanesRef.current.some(p => p.id === pane)) {
                    closeSplitTerminalRef.current?.(pane);
                }
            }
        };
        const handleOpenVaultEvent = (e) => openQuickVault(e.detail?.sessionId);
        const handleOpenSplitEvent = () => openSplitTerminalRef.current?.();
        window.addEventListener('keydown', handleKeyDown);
        window.addEventListener('open-quick-vault', handleOpenVaultEvent);
        window.addEventListener('open-split-terminal', handleOpenSplitEvent);
        return () => {
            window.removeEventListener('keydown', handleKeyDown);
            window.removeEventListener('open-quick-vault', handleOpenVaultEvent);
            window.removeEventListener('open-split-terminal', handleOpenSplitEvent);
        };
    }, [openQuickVault]);

    // XTerm Refs for Bottom Manual Drawer
    const terminalRef = useRef(null);
    const xtermRef = useRef(null);
    const fitAddonRef = useRef(null);
    const [isTerminalOpen, setTerminalOpen] = useState(false);
    const [smartLayout] = useState("side-by-side");
    const [splitRatio, setSplitRatio] = useState(50); // terminal takes this % of space
    const [showOpsPilot, setShowOpsPilot] = useState(false); // whether OpsPilot panel is visible

    // Cloud Browser — the currently-shown forwarded URL, plus terminal
    // link-click auto-tunneling state.
    const [cloudBrowserUrl, setCloudBrowserUrl] = useState(null);
    const [portConfirm, setPortConfirm] = useState(null); // { port } | null
    const confirmedPortsRef = useRef(new Set());
    // Always-fresh snapshot of connection params, read by the terminal link
    // handler so its closure (captured once when the xterm instance is
    // created) never sees stale credentials.
    const connParamsRef = useRef({});
    connParamsRef.current = { ip, user, connPort, connPassword, connPrivateKey, connProxyJump, connectedProfileId };

    // Stable handlers for the memoized views and the top bar.
    const closeOpsPilot = useCallback(() => setShowOpsPilot(false), []);
    const closeCloudBrowser = useCallback(() => setCloudBrowserUrl(null), []);
    const showTunnels = useCallback(() => setActiveView("tunnels"), []);
    const showSettings = useCallback(() => setActiveView("settings"), []);
    const showSystemMonitor = useCallback(() => setActiveView("dashboard"), []);
    const showCommands = useCallback(() => setCmdOpen(true), []);
    const showQuickVault = useCallback(() => openQuickVault(), [openQuickVault]);

    // Command History panel in manual user terminal
    const [isTermHistoryOpen, setIsTermHistoryOpen] = useState(false);

    // Terminal theme
    const [termThemeId, setTermThemeId] = useState(() => localStorage.getItem("term_theme") || "hacker");
    const termThemeIdRef = useRef(termThemeId);
    useEffect(() => {
        termThemeIdRef.current = termThemeId;
    }, [termThemeId]);
    const [termThemePickerOpen, setTermThemePickerOpen] = useState(false);
    const appMainRef = useRef(null);
    const resizerDragging = useRef(false);

    useEffect(() => {
        if (!connected) return;

        const initialTheme = TERMINAL_THEMES.find(t => t.id === termThemeIdRef.current)?.theme
            ?? TERMINAL_THEMES[0].theme;

        const term = new Terminal({
            cursorBlink: true,
            fontFamily: "JetBrains Mono, monospace",
            fontSize: 14,
            theme: initialTheme,
            allowProposedApi: true, // decorations, for predictEcho
        });
        const echo = predictEcho(term);

        const fitAddon = new FitAddon();
        term.loadAddon(fitAddon);
        fitAddonRef.current = fitAddon;

        setTimeout(() => {
            if (terminalRef.current) {
                term.open(terminalRef.current);
                enableGpuRenderer(term);
            }
        }, 10);

        const handleResize = () => {
            if (!fitAddonRef.current || !xtermRef.current) return;
            fitAndResize(fitAddonRef.current, MAIN_SESSION_ID);
        };

        setTimeout(handleResize, 200);
        window.addEventListener("resize", handleResize);
        window.addEventListener("focus", handleResize);

        const stopFollowing = terminalRef.current
            ? followSize(terminalRef.current, term, fitAddon, MAIN_SESSION_ID)
            : null;

        term.onData(data => {
            echo.input(data);
            invoke("send_ssh_input", { sessionId: MAIN_SESSION_ID, input: data });
        });

        // Clipboard integration: Ctrl+C copies selection (no SIGINT), Ctrl+V pastes
        term.attachCustomKeyEventHandler((e) => {
            if (e.type !== 'keydown') return true;

            // Vault / split shortcuts: keep them from the shell and let the
            // window listener act on them, once.
            if (isAppShortcut(e)) return false;

            const ctrl = e.ctrlKey || e.metaKey;
            if (!ctrl) return true;

            // Ctrl+C with active selection → copy, don't send SIGINT
            if (e.key === 'c' && !e.shiftKey && term.hasSelection()) {
                navigator.clipboard.writeText(term.getSelection()).catch(() => {});
                return false;
            }
            // Ctrl+Shift+C → copy selection (always)
            if (e.key === 'C' && e.shiftKey) {
                if (term.hasSelection()) {
                    navigator.clipboard.writeText(term.getSelection()).catch(() => {});
                }
                return false;
            }
            // Ctrl+V / Ctrl+Shift+V → paste from clipboard into terminal
            if (e.key === 'v' || e.key === 'V') {
                e.preventDefault();
                navigator.clipboard.readText().then(text => {
                    if (!text) return;
                    echo.input(text);
                    invoke("send_ssh_input", { sessionId: MAIN_SESSION_ID, input: text });
                }).catch(() => {});
                return false;
            }
            return true;
        });

        xtermRef.current = term;

        // Detect "localhost:PORT" / "127.0.0.1:PORT" in terminal output and
        // make it clickable — activating it auto-forwards the port and opens
        // it in Cloud Browser (see handleLocalLinkClick).
        term.registerLinkProvider({
            provideLinks(bufferLineNumber, callback) {
                const line = term.buffer.active.getLine(bufferLineNumber - 1);
                if (!line) { callback(undefined); return; }
                const text = line.translateToString(true);
                const links = [];
                LOCAL_LINK_RE.lastIndex = 0;
                let match;
                while ((match = LOCAL_LINK_RE.exec(text)) !== null) {
                    const port = parseInt(match[1], 10);
                    links.push({
                        range: {
                            start: { x: match.index + 1, y: bufferLineNumber },
                            end: { x: match.index + match[0].length + 1, y: bufferLineNumber },
                        },
                        text: match[0],
                        activate: () => handleLocalLinkClickRef.current(port),
                    });
                }
                callback(links.length ? links : undefined);
            },
        });

        // Single SSH output listener — shared with SmartTerminal via xtermRef
        let unlisten;
        let cancelled = false;
        // `cancelled` closes the gap between registering the listener and the
        // promise resolving: an unmount in that window used to leave `unlisten`
        // undefined, so the handler stayed attached for the rest of the session.
        listen(`ssh-output:${MAIN_SESSION_ID}`, e => {
            xtermRef.current?.write(e.payload, echo.settle);
        }).then(fn => { if (cancelled) fn(); else unlisten = fn; });

        const stopPastes = acceptTerminalPastes(term, MAIN_SESSION_ID);

        return () => {
            window.removeEventListener("resize", handleResize);
            window.removeEventListener("focus", handleResize);
            stopFollowing?.();
            echo.dispose();
            stopPastes();
            cancelled = true;
            if (unlisten) unlisten();
            term.dispose();
            fitAddonRef.current = null;
        };
    }, [connected]);

    // Apply terminal theme dynamically when changed
    useEffect(() => {
        localStorage.setItem("term_theme", termThemeId);
        const t = TERMINAL_THEMES.find(t => t.id === termThemeId);
        if (t && xtermRef.current) {
            xtermRef.current.options.theme = t.theme;
        }
    }, [termThemeId]);

    const currentTermTheme = useMemo(() => {
        return TERMINAL_THEMES.find(t => t.id === termThemeId)?.theme ?? TERMINAL_THEMES[0].theme;
    }, [termThemeId]);

    const openInCloudBrowser = useCallback((url) => {
        setCloudBrowserUrl(url);
        setActiveView("cloudbrowser");
    }, []);

    // Ensures a local port-forward to 127.0.0.1:<port> on the connected VM
    // exists (reusing one if already active), then opens it in Cloud Browser.
    const forwardPortToCloudBrowser = useCallback(async (port) => {
        const { ip, user, connPort, connPassword, connPrivateKey, connProxyJump, connectedProfileId } = connParamsRef.current;
        try {
            const active = await invoke("get_active_tunnels").catch(() => []);
            const existing = (active || []).find(t =>
                t.tunnel_type === "local" &&
                t.remote_port === port &&
                (t.remote_host === "127.0.0.1" || t.remote_host === "localhost")
            );
            if (existing) {
                openInCloudBrowser(`http://localhost:${existing.local_port}`);
                return;
            }

            const tryCreate = async (localPort) => invoke("create_tunnel", {
                sessionId: MAIN_SESSION_ID,
                tunnelId: `cloud-${port}-${Date.now()}`,
                tunnelType: "local",
                localPort,
                remoteHost: "127.0.0.1",
                remotePort: port,
                ip, user,
                port: connPort || 22,
                password: connPassword || null,
                privateKey: connPrivateKey || null,
                proxyJump: connProxyJump || null,
                profileId: connectedProfileId || null,
            });

            let info;
            try {
                info = await tryCreate(port);
            } catch {
                // Local port already taken by something else — retry once on a random free-ish port.
                const fallbackPort = 20000 + Math.floor(Math.random() * 20000);
                info = await tryCreate(fallbackPort);
            }
            openInCloudBrowser(`http://localhost:${info.local_port}`);
        } catch (err) {
            console.error("Failed to forward port to Cloud Browser:", err);
        }
    }, [openInCloudBrowser]);

    // First click on a given remote port asks for confirmation; afterwards
    // (for this session) it forwards straight through. Exposed via a ref so
    // the terminal's link provider (registered once per xterm instance) always
    // calls the latest version without needing to be in that effect's deps.
    const handleLocalLinkClickRef = useRef(() => {});
    handleLocalLinkClickRef.current = (port) => {
        if (confirmedPortsRef.current.has(port)) {
            forwardPortToCloudBrowser(port);
        } else {
            setPortConfirm({ port });
        }
    };

    const isSmartTerminalActive = activeView === "terminal" && showOpsPilot;
    // Terminal-only mode: terminal tab active but OpsPilot closed → xterm goes fullscreen
    const terminalOnlyMode = activeView === "terminal" && !showOpsPilot;

    // Re-fit terminal when layout/split changes
    useEffect(() => {
        if (connected && fitAddonRef.current && isTerminalOpen) {
            // Dragging a divider changes the ratio on every mouse move: only
            // the last one is worth a refit.
            const timer = setTimeout(() => {
                fitAndResize(fitAddonRef.current, MAIN_SESSION_ID);
            }, 300);
            return () => clearTimeout(timer);
        }
    }, [isTerminalOpen, connected, activeView, smartLayout, splitRatio, showOpsPilot, terminalPanes.length, termSplitLayout, termSplitRatio]);

    // Draggable resizer between terminal and AI IDE
    const handleResizerMouseDown = useCallback((e) => {
        e.preventDefault();
        resizerDragging.current = true;
        document.body.style.cursor = "col-resize";
        document.body.style.userSelect = "none";

        const onMouseMove = (ev) => {
            if (!resizerDragging.current || !appMainRef.current) return;
            const rect = appMainRef.current.getBoundingClientRect();
            const ratio = ((ev.clientX - rect.left) / rect.width) * 100;
            setSplitRatio(Math.max(20, Math.min(80, ratio)));
        };

        const onMouseUp = () => {
            resizerDragging.current = false;
            document.body.style.cursor = "";
            document.body.style.userSelect = "";
            document.removeEventListener("mousemove", onMouseMove);
            document.removeEventListener("mouseup", onMouseUp);
            // Refit after drag ends
            if (fitAddonRef.current) {
                setTimeout(() => fitAndResize(fitAddonRef.current, MAIN_SESSION_ID), 50);
            }
        };

        document.addEventListener("mousemove", onMouseMove);
        document.addEventListener("mouseup", onMouseUp);
    }, []);

    // Open a parallel split terminal session connected to the same VM.
    // `label` names the pane (and survives the renumbering on close);
    // `command` is typed into its shell once the shell is up - the Docker
    // panel's "shell into container" is this. Throws when no pane can open.
    const openTerminalPane = useCallback(async ({ label, command } = {}) => {
        if (!connected) throw new Error("Not connected");
        if (terminalPanes.length >= 4) {
            throw new Error("All four terminal panes are in use. Close one and try again.");
        }

        if (!isTerminalOpen && !terminalOnlyMode) {
            setTerminalOpen(true);
        }

        const newSessionId = `sub-term-${Date.now()}`;
        const newTitle = label || `Terminal ${terminalPanes.length + 1}`;

        if (connectedProfileId) {
            await invoke("connect_to_profile", {
                profileId: connectedProfileId,
                sessionId: newSessionId,
                primary: false,
            });
        } else {
            const { ip, user, connPort, connPassword, connPrivateKey, connProxyJump } = connParamsRef.current;
            await invoke("start_ssh_session", {
                sessionId: newSessionId,
                ip,
                user,
                port: Number(connPort) || 22,
                password: connPassword || null,
                privateKey: connPrivateKey || null,
                proxyJump: connProxyJump || null,
                primary: false,
            });
        }

        setTerminalPanes(prev => [...prev, { id: newSessionId, title: newTitle, label, isPrimary: false, initialCommand: command }]);
        setActiveTermPaneId(newSessionId);

        if (fitAddonRef.current) {
            setTimeout(() => fitAndResize(fitAddonRef.current, MAIN_SESSION_ID), 100);
        }
        return newSessionId;
    }, [connected, connectedProfileId, isTerminalOpen, terminalOnlyMode, terminalPanes.length]);

    const openSplitTerminal = useCallback(() => {
        openTerminalPane().catch((err) => console.error("Failed to open split terminal session:", err));
    }, [openTerminalPane]);

    // Close a secondary split terminal session
    const closeSplitTerminal = useCallback(async (paneId) => {
        if (paneId === MAIN_SESSION_ID) return;

        try {
            await invoke("close_ssh_session", { sessionId: paneId }).catch(() => {});
        } finally {
            setTerminalPanes(prev => {
                const next = prev.filter(p => p.id !== paneId);
                return next.map((p, idx) => ({
                    ...p,
                    title: p.isPrimary ? "Terminal 1 (Primary)" : (p.label || `Terminal ${idx + 1}`)
                }));
            });
            setActiveTermPaneId(prev => (prev === paneId ? MAIN_SESSION_ID : prev));
            if (fitAddonRef.current) {
                setTimeout(() => fitAndResize(fitAddonRef.current, MAIN_SESSION_ID), 100);
            }
        }
    }, []);

    // Draggable resizer between split terminal panes
    const handleTermSplitResizerMouseDown = useCallback((e) => {
        e.preventDefault();
        termSplitResizerDragging.current = true;
        document.body.style.cursor = termSplitLayout === "columns" ? "col-resize" : "row-resize";
        document.body.style.userSelect = "none";

        const onMouseMove = (ev) => {
            if (!termSplitResizerDragging.current || !termMultiPanesRef.current) return;
            const rect = termMultiPanesRef.current.getBoundingClientRect();
            if (termSplitLayout === "columns") {
                const ratio = ((ev.clientX - rect.left) / rect.width) * 100;
                setTermSplitRatio(Math.max(15, Math.min(85, ratio)));
            } else {
                const ratio = ((ev.clientY - rect.top) / rect.height) * 100;
                setTermSplitRatio(Math.max(15, Math.min(85, ratio)));
            }
        };

        const onMouseUp = () => {
            termSplitResizerDragging.current = false;
            document.body.style.cursor = "";
            document.body.style.userSelect = "";
            document.removeEventListener("mousemove", onMouseMove);
            document.removeEventListener("mouseup", onMouseUp);
            if (fitAddonRef.current) {
                setTimeout(() => fitAndResize(fitAddonRef.current, MAIN_SESSION_ID), 50);
            }
        };

        document.addEventListener("mousemove", onMouseMove);
        document.addEventListener("mouseup", onMouseUp);
    }, [termSplitLayout]);

    openSplitTerminalRef.current = openSplitTerminal;
    closeSplitTerminalRef.current = closeSplitTerminal;

    const reconnect = useCallback(async () => {
        if (!connectedProfileId) {
            // Quick-connect: no stored credentials — fall back to login
            await invoke("close_ssh_session", { sessionId: MAIN_SESSION_ID }).catch(() => {});
            setConnected(false);
            xtermRef.current?.dispose();
            return;
        }
        setIsReconnecting(true);
        try {
            await invoke("close_ssh_session", { sessionId: MAIN_SESSION_ID }).catch(() => {});
            await invoke("connect_to_profile", { profileId: connectedProfileId, sessionId: MAIN_SESSION_ID });
            xtermRef.current?.clear();
            if (fitAddonRef.current) {
                setTimeout(() => fitAndResize(fitAddonRef.current, MAIN_SESSION_ID), 300);
            }
        } catch (err) {
            console.error("Reconnect failed:", err);
            setConnected(false);
            xtermRef.current?.dispose();
        } finally {
            setIsReconnecting(false);
        }
    }, [connectedProfileId]);

    // Clear the banner as soon as a reconnect lands.
    useEffect(() => {
        if (!isReconnecting && connected) setConnectionLost(null);
    }, [isReconnecting, connected]);

    // Surface a dropped session immediately and try to restore it, within the
    // attempt budget above.
    useEffect(() => {
        if (!connected) return;
        let unlisten;
        // This effect re-runs whenever `reconnect` changes identity, so the
        // register/unregister race is live here, not just on unmount.
        let cancelled = false;
        listen(`ssh-error:${MAIN_SESSION_ID}`, (e) => {
            setConnectionLost(String(e.payload || "Connection lost"));
            // Only a saved profile can be restored silently — reconnect() has no
            // credentials for a quick-connect session and would drop the user
            // back to the login screen, so there we just offer Retry.
            if (!connectedProfileId) return;

            // Each reconnect starts a fresh reader thread, which will emit
            // another ssh-error if the host is flapping — so this would retry
            // forever without a ceiling. Give up after a few rapid attempts and
            // leave the banner's Retry button to the user. A session that has
            // been stable for a minute resets the budget.
            const now = Date.now();
            const tracker = autoReconnectRef.current;
            if (now - tracker.lastAt > AUTO_RECONNECT_RESET_MS) tracker.attempts = 0;
            tracker.lastAt = now;
            if (tracker.attempts >= AUTO_RECONNECT_MAX_ATTEMPTS) return;
            tracker.attempts += 1;
            reconnect();
        }).then(fn => { if (cancelled) fn(); else unlisten = fn; });
        return () => { cancelled = true; if (unlisten) unlisten(); };
    }, [connected, connectedProfileId, reconnect]);

    const disconnect = async () => {
        // Tear down every backend session — the main terminal, TermHub panes,
        // log streams and tunnels. Closing only the main session left readers
        // and forwards attached to the old host, so its output kept arriving
        // after connecting to a different server.
        await invoke("disconnect_all").catch(() => {});
        setConnected(false);
        setLoginEntering(false);
        // Connection identity
        setConnectedProfileId(null);
        setIp("");
        setUser("");
        setProfileName("");
        setHostFingerprint("");
        setConnPort(22);
        setConnPassword("");
        setConnPrivateKey("");
        setConnProxyJump("");
        // Per-connection UI state
        setActiveView("dashboard");
        setTerminalOpen(false);
        setShowOpsPilot(false);
        setCloudBrowserUrl(null);
        setPortConfirm(null);
        confirmedPortsRef.current = new Set();
        setTerminalPanes([{ id: MAIN_SESSION_ID, title: "Terminal 1 (Primary)", isPrimary: true }]);
        setActiveTermPaneId(MAIN_SESSION_ID);
        setTermSplitRatio(50);
        xtermRef.current?.dispose();
        xtermRef.current = null;
    };

    if (!connected) {
        return (
            <>
                {/* ConnectionHub always rendered — startup animation overlays on top */}
                <ConnectionHub
                    isEntering={loginEntering}
                    setConnected={setConnected}
                    ip={ip}
                    user={user}
                    setIp={setIp}
                    setUser={setUser}
                    setProfileName={setProfileName}
                    setHostFingerprint={setHostFingerprint}
                    userProp={user}
                    ipProp={ip}
                    setIsConnecting={setIsConnecting}
                    setProfileId={setConnectedProfileId}
                    setConnPort={setConnPort}
                    setConnPassword={setConnPassword}
                    setConnPrivateKey={setConnPrivateKey}
                    setConnProxyJump={setConnProxyJump}
                />
                {/* Startup sits on top (position:fixed z-index:9999), fades to reveal ConnectionHub */}
                {showStartup && (
                    <StartupAnimation
                        onFadingStart={() => setLoginEntering(true)}
                        onDone={() => setShowStartup(false)}
                    />
                )}
                {isConnecting && (
                    <div className="loading-overlay">
                        <div className="spinner"></div>
                        <div className="loading-text">Connecting to Server...</div>
                        <div className="loading-subtext">Establishing secure SSH handshake</div>
                    </div>
                )}
                {/* Prompts fire during the initial handshake, before `connected`
                    flips — so they must be mounted on the login screen too. */}
                <HostKeyModal />
                <MfaModal />
                <SudoModal />
                <QuickVaultModal
                    isOpen={quickVaultOpen}
                    onClose={() => setQuickVaultOpen(false)}
                />
            </>
        );
    }

    return (
        <div className="app-shell" onDragOver={(e) => e.preventDefault()}>
            {connectionLost && (
                <div className="conn-lost-banner">
                    <RefreshCw size={13} style={isReconnecting ? { animation: 'spin 1s linear infinite' } : {}} />
                    <span>
                        {isReconnecting
                            ? "Connection dropped — reconnecting…"
                            : `Connection dropped: ${connectionLost}`}
                    </span>
                    {!isReconnecting && (
                        <button onClick={() => { autoReconnectRef.current.attempts = 0; reconnect(); }}>Retry</button>
                    )}
                    <button className="conn-lost-dismiss" onClick={() => setConnectionLost(null)}>Dismiss</button>
                </div>
            )}
            <TopBar
                ip={ip}
                user={user}
                profileName={profileName}
                sessionId={ip ? MAIN_SESSION_ID : null}
                onOpenVault={showQuickVault}
                onOpenCmd={showCommands}
                onOpenSettings={showSettings}
                isSettingsActive={activeView === "settings"}
                onDisconnect={disconnect}
                showMetrics={activeView !== "dashboard"}
                onOpenMetrics={showSystemMonitor}
            />
            <div className="app-shell-row">
            <Sidebar
                items={DEFAULT_SIDEBAR_ITEMS.filter(item => sidebarItems.includes(item.id))}
                activeView={activeView}
                onSelect={(id) => {
                    setActiveView(id);
                    if (id === "terminal") setTerminalOpen(true);
                }}
            />

            {/* Main Content — all views stay mounted via display:none for state preservation */}
            <div ref={appMainRef} className={`app-main ${isSmartTerminalActive ? `smart-terminal-layout ${smartLayout}` : ""}`} onDragOver={(e) => e.preventDefault()}>
                <div className="view-container" onDragOver={(e) => e.preventDefault()}
                    style={terminalOnlyMode ? { display: "none" } : isSmartTerminalActive && isTerminalOpen ? {
                        flex: `${100 - splitRatio} 1 0`,
                        minHeight: 0,
                        minWidth: 0,
                        overflow: "hidden",
                    } : undefined}>
                    <div style={{ display: activeView === "dashboard" ? "flex" : "none", flexDirection: "column", height: "100%", width: "100%" }}>
                        {mountedViews.has("dashboard") && (
                            <ErrorBoundary>
                                <Dashboard user={user} ip={ip} profileName={profileName} active={activeView === "dashboard"} />
                            </ErrorBoundary>
                        )}
                    </div>
                    <div style={{ display: activeView === "files" ? "flex" : "none", flexDirection: "column", height: "100%", width: "100%" }}>
                        {mountedViews.has("files") && (
                            <ErrorBoundary>
                                <FileExplorerLayout profileId={connectedProfileId} />
                            </ErrorBoundary>
                        )}
                    </div>
                    {/* Never gated on visibility: the shell stays live for the whole
                        session so running work is never interrupted by a tab switch. */}
                    <div style={{ display: activeView === "terminal" ? "flex" : "none", flexDirection: "column", flex: "1 1 0", minHeight: 0, minWidth: 0 }}>
                        {mountedViews.has("terminal") && (
                            <ErrorBoundary>
                                <SmartTerminal
                                    xtermRef={xtermRef}
                                    onClose={closeOpsPilot}
                                    layout={smartLayout}
                                    ip={ip}
                                    user={user}
                                    port={connPort}
                                    password={connPassword}
                                    privateKey={connPrivateKey}
                                    proxyJump={connProxyJump}
                                    profileId={connectedProfileId}
                                    onOpenCloudBrowser={openInCloudBrowser}
                                />
                            </ErrorBoundary>
                        )}
                    </div>
                    <div style={{ display: activeView === "cloudbrowser" ? "flex" : "none", flexDirection: "column", height: "100%", width: "100%" }}>
                        {mountedViews.has("cloudbrowser") && (
                            <ErrorBoundary>
                                <Suspense fallback={<ViewFallback />}>
                                    <CloudBrowser
                                        active={activeView === "cloudbrowser"}
                                        url={cloudBrowserUrl}
                                        onClose={closeCloudBrowser}
                                        onCreateTunnel={showTunnels}
                                    />
                                </Suspense>
                            </ErrorBoundary>
                        )}
                    </div>
                    <div style={{ display: activeView === "termhub" ? "flex" : "none", flexDirection: "column", height: "100%", width: "100%" }}>
                        {mountedViews.has("termhub") && (
                            <ErrorBoundary>
                                <Suspense fallback={<ViewFallback />}>
                                    <TermHub />
                                </Suspense>
                            </ErrorBoundary>
                        )}
                    </div>
                    <div style={{ display: activeView === "deployments" ? "flex" : "none", flexDirection: "column", height: "100%", width: "100%" }}>
                        {mountedViews.has("deployments") && (
                            <ErrorBoundary>
                                <Suspense fallback={<ViewFallback />}>
                                    <Deployments active={activeView === "deployments"} onOpenPort={forwardPortToCloudBrowser} />
                                </Suspense>
                            </ErrorBoundary>
                        )}
                    </div>
                    <div style={{ display: activeView === "processes" ? "flex" : "none", flexDirection: "column", height: "100%", width: "100%" }}>
                        {mountedViews.has("processes") && (
                            <ErrorBoundary>
                                <Suspense fallback={<ViewFallback />}>
                                    <ProcessManager active={activeView === "processes"} />
                                </Suspense>
                            </ErrorBoundary>
                        )}
                    </div>
                    <div style={{ display: activeView === "services" ? "flex" : "none", flexDirection: "column", height: "100%", width: "100%" }}>
                        {mountedViews.has("services") && (
                            <ErrorBoundary>
                                <Suspense fallback={<ViewFallback />}>
                                    <ServiceManager active={activeView === "services"} />
                                </Suspense>
                            </ErrorBoundary>
                        )}
                    </div>
                    <div style={{ display: activeView === "ports" ? "flex" : "none", flexDirection: "column", height: "100%", width: "100%" }}>
                        {mountedViews.has("ports") && (
                            <ErrorBoundary>
                                <Suspense fallback={<ViewFallback />}>
                                    <PortScanner />
                                </Suspense>
                            </ErrorBoundary>
                        )}
                    </div>
                    <div style={{ display: activeView === "logs" ? "flex" : "none", flexDirection: "column", height: "100%", width: "100%" }}>
                        {mountedViews.has("logs") && (
                            <ErrorBoundary>
                                <Suspense fallback={<ViewFallback />}>
                                    <LogViewer profileId={connectedProfileId} ip={ip} user={user} port={connPort} password={connPassword} privateKey={connPrivateKey} proxyJump={connProxyJump} active={activeView === "logs"} />
                                </Suspense>
                            </ErrorBoundary>
                        )}
                    </div>
                    <div style={{ display: activeView === "snippets" ? "flex" : "none", flexDirection: "column", height: "100%", width: "100%" }}>
                        {mountedViews.has("snippets") && (
                            <ErrorBoundary>
                                <Suspense fallback={<ViewFallback />}>
                                    <Snippets />
                                </Suspense>
                            </ErrorBoundary>
                        )}
                    </div>
                    <div style={{ display: activeView === "vault" ? "flex" : "none", flexDirection: "column", height: "100%", width: "100%" }}>
                        {mountedViews.has("vault") && (
                            <ErrorBoundary>
                                <Suspense fallback={<ViewFallback />}>
                                    <VaultManager />
                                </Suspense>
                            </ErrorBoundary>
                        )}
                    </div>
                    <div style={{ display: activeView === "docker" ? "flex" : "none", flexDirection: "column", height: "100%", width: "100%" }}>
                        {mountedViews.has("docker") && (
                            <ErrorBoundary>
                                <Suspense fallback={<ViewFallback />}>
                                    <DockerManager active={activeView === "docker"} onOpenTerminal={openTerminalPane} />
                                </Suspense>
                            </ErrorBoundary>
                        )}
                    </div>
                    <div style={{ display: activeView === "tunnels" ? "flex" : "none", flexDirection: "column", height: "100%", width: "100%" }}>
                        {mountedViews.has("tunnels") && (
                            <ErrorBoundary>
                                <Suspense fallback={<ViewFallback />}>
                                    <TunnelManager
                                        ip={ip}
                                        user={user}
                                        port={connPort}
                                        password={connPassword}
                                        privateKey={connPrivateKey}
                                        proxyJump={connProxyJump}
                                        profileId={connectedProfileId}
                                        onOpenCloudBrowser={openInCloudBrowser}
                                    />
                                </Suspense>
                            </ErrorBoundary>
                        )}
                    </div>
                    <div style={{ display: activeView === "fleet" ? "flex" : "none", flexDirection: "column", height: "100%", width: "100%" }}>
                        {mountedViews.has("fleet") && (
                            <ErrorBoundary>
                                <Suspense fallback={<ViewFallback />}>
                                    <FleetRunner />
                                </Suspense>
                            </ErrorBoundary>
                        )}
                    </div>
                    <div style={{ display: activeView === "playbooks" ? "flex" : "none", flexDirection: "column", height: "100%", width: "100%" }}>
                        {mountedViews.has("playbooks") && (
                            <ErrorBoundary>
                                <Suspense fallback={<ViewFallback />}>
                                    <PlaybookRunner />
                                </Suspense>
                            </ErrorBoundary>
                        )}
                    </div>
                    <div style={{ display: activeView === "ufw" ? "flex" : "none", flexDirection: "column", height: "100%", width: "100%" }}>
                        {mountedViews.has("ufw") && (
                            <ErrorBoundary>
                                <Suspense fallback={<ViewFallback />}>
                                    <FirewallManager />
                                </Suspense>
                            </ErrorBoundary>
                        )}
                    </div>
                    <div style={{ display: activeView === "apt" ? "flex" : "none", flexDirection: "column", height: "100%", width: "100%" }}>
                        {mountedViews.has("apt") && (
                            <ErrorBoundary>
                                <Suspense fallback={<ViewFallback />}>
                                    <PackageManager />
                                </Suspense>
                            </ErrorBoundary>
                        )}
                    </div>
                    <div style={{ display: activeView === "permissions" ? "flex" : "none", flexDirection: "column", height: "100%", width: "100%" }}>
                        {mountedViews.has("permissions") && (
                            <ErrorBoundary>
                                <PermissionModal
                                    isOpen={activeView === "permissions"}
                                    sessionId={MAIN_SESSION_ID}
                                    onClose={() => setActiveView("dashboard")}
                                />
                            </ErrorBoundary>
                        )}
                    </div>
                    <div style={{ display: activeView === "settings" ? "flex" : "none", flexDirection: "column", height: "100%", width: "100%" }}>
                        {mountedViews.has("settings") && (
                            <ErrorBoundary>
                                <Suspense fallback={<ViewFallback />}>
                                    <SettingsHub sidebarItems={sidebarItems} setSidebarItems={setSidebarItems} active={activeView === "settings"} />
                                </Suspense>
                            </ErrorBoundary>
                        )}
                    </div>
                </div>

                {/* Draggable resizer between panels */}
                {isSmartTerminalActive && isTerminalOpen && (
                    <div
                        className={`split-resizer ${smartLayout}`}
                        onMouseDown={handleResizerMouseDown}
                    />
                )}

                {/* Terminal Drawer — forced open & larger when SmartTerminal active */}
                <div className={`terminal-drawer ${(isTerminalOpen || terminalOnlyMode) ? "open" : "closed"} ${(isSmartTerminalActive || terminalOnlyMode) ? "smart-terminal-mode" : ""}`}
                    style={terminalOnlyMode ? {
                        flex: "1 1 0",
                        minHeight: 0,
                        minWidth: 0,
                        height: "auto",
                    } : isSmartTerminalActive && isTerminalOpen ? {
                        flex: `${splitRatio} 1 0`,
                        minHeight: 0,
                        minWidth: 0,
                    } : undefined}>
                    <div className="drawer-handle" onClick={() => {
                        if (!isSmartTerminalActive && !terminalOnlyMode) setTerminalOpen(!isTerminalOpen);
                    }}>
                        <div className="handle-title">
                            <TerminalIcon size={14} />
                            <span style={{ marginLeft: 8 }}>Terminal</span>
                            {(isSmartTerminalActive || terminalOnlyMode) && <span className="handle-live-badge">LIVE</span>}
                        </div>
                        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                            <div className="handle-status">{user}@{ip}</div>

                            {/* Terminal Theme Swatches — inline when open */}
                            {termThemePickerOpen && (
                                <div style={{ display: 'flex', alignItems: 'center', gap: 5 }}>
                                    {TERMINAL_THEMES.map(t => (
                                        <button
                                            key={t.id}
                                            title={t.name}
                                            className={`term-swatch-btn ${termThemeId === t.id ? 'active' : ''}`}
                                            onClick={(e) => { e.stopPropagation(); setTermThemeId(t.id); setTermThemePickerOpen(false); }}
                                            style={{
                                                width: 14, height: 14,
                                                background: t.swatch,
                                                border: `2px solid ${termThemeId === t.id ? t.accent : 'transparent'}`,
                                                boxShadow: termThemeId === t.id ? `0 0 0 2px ${t.accent}55` : 'none',
                                            }}
                                        />
                                    ))}
                                </div>
                            )}
                            <button
                                title="Terminal Theme"
                                onClick={(e) => { e.stopPropagation(); setTermThemePickerOpen(p => !p); }}
                                style={{ background: termThemePickerOpen ? '#1c2230' : 'none', border: 'none', color: termThemePickerOpen ? '#c9d1d9' : '#9ca3af', cursor: 'pointer', padding: '2px 4px', display: 'flex', alignItems: 'center', borderRadius: 4 }}
                            >
                                <Palette size={12} />
                            </button>

                            <button
                                title={isReconnecting ? "Reconnecting..." : "Reconnect SSH"}
                                style={{ background: 'none', border: 'none', color: '#9ca3af', cursor: 'pointer', padding: '2px 4px', display: 'flex', alignItems: 'center' }}
                                onClick={(e) => { e.stopPropagation(); reconnect(); }}
                                disabled={isReconnecting}
                            >
                                <RefreshCw size={12} style={isReconnecting ? { animation: 'spin 1s linear infinite' } : {}} />
                            </button>

                            <button
                                title={`Secrets Vault (${VAULT_SHORTCUT}) — copy a credential and paste it into this terminal`}
                                style={{
                                    background: 'rgba(79, 124, 255, 0.15)',
                                    border: '1px solid rgba(79, 124, 255, 0.3)',
                                    borderRadius: '4px',
                                    color: '#c9d1d9',
                                    cursor: 'pointer',
                                    padding: '2px 6px',
                                    display: 'flex',
                                    alignItems: 'center',
                                    gap: '4px',
                                    fontSize: '11px',
                                }}
                                onClick={(e) => { e.stopPropagation(); openQuickVault(activeTermPaneIdRef.current || MAIN_SESSION_ID); }}
                            >
                                <KeyRound size={12} style={{ color: '#4f7cff' }} />
                                <span>Vault</span>
                            </button>

                            <button
                                title="Split Terminal (Alt+T) — Open parallel terminal to same VM"
                                style={{
                                    background: 'rgba(56, 139, 253, 0.15)',
                                    border: '1px solid rgba(56, 139, 253, 0.3)',
                                    borderRadius: '4px',
                                    color: '#c9d1d9',
                                    cursor: 'pointer',
                                    padding: '2px 7px',
                                    display: 'flex',
                                    alignItems: 'center',
                                    gap: '4px',
                                    fontSize: '11px',
                                    fontWeight: 500,
                                }}
                                onClick={(e) => { e.stopPropagation(); openSplitTerminal(); }}
                            >
                                <Plus size={12} style={{ color: '#58a6ff' }} />
                                <span>Split</span>
                            </button>

                            <button
                                title="Command History — Previous sessions, host & other users' command history"
                                style={{
                                    background: isTermHistoryOpen ? 'rgba(56, 189, 248, 0.25)' : 'rgba(56, 189, 248, 0.15)',
                                    border: `1px solid ${isTermHistoryOpen ? 'rgba(56, 189, 248, 0.5)' : 'rgba(56, 189, 248, 0.3)'}`,
                                    borderRadius: '4px',
                                    color: '#c9d1d9',
                                    cursor: 'pointer',
                                    padding: '2px 7px',
                                    display: 'flex',
                                    alignItems: 'center',
                                    gap: '4px',
                                    fontSize: '11px',
                                    fontWeight: 500,
                                }}
                                onClick={(e) => { e.stopPropagation(); setIsTermHistoryOpen(p => !p); }}
                            >
                                <Clock size={12} style={{ color: '#38bdf8' }} />
                                <span>History</span>
                            </button>

                            {terminalPanes.length > 1 && (
                                <button
                                    title={`Switch layout to ${termSplitLayout === 'columns' ? 'Rows' : 'Columns'}`}
                                    style={{
                                        background: 'none',
                                        border: 'none',
                                        color: '#9ca3af',
                                        cursor: 'pointer',
                                        padding: '2px 4px',
                                        display: 'flex',
                                        alignItems: 'center',
                                    }}
                                    onClick={(e) => {
                                        e.stopPropagation();
                                        setTermSplitLayout(l => l === 'columns' ? 'rows' : 'columns');
                                    }}
                                >
                                    {termSplitLayout === 'columns' ? <Rows size={13} /> : <Columns2 size={13} />}
                                </button>
                            )}

                            {terminalOnlyMode && (
                                <button
                                    title="Open OpsPilot AI"
                                    onClick={(e) => { e.stopPropagation(); setShowOpsPilot(true); }}
                                    style={{
                                        background: 'linear-gradient(135deg, #1f6feb, #388bfd)',
                                        border: 'none',
                                        borderRadius: '6px',
                                        color: 'white',
                                        cursor: 'pointer',
                                        padding: '3px 10px',
                                        display: 'flex',
                                        alignItems: 'center',
                                        gap: '5px',
                                        fontSize: '11px',
                                        fontWeight: 700,
                                        letterSpacing: '0.02em',
                                    }}
                                >
                                    <Sparkles size={11} />
                                    OpsPilot
                                </button>
                            )}
                        </div>
                    </div>
                    <div
                        className={`term-multi-panes ${termSplitLayout}`}
                        ref={termMultiPanesRef}
                        style={{ display: (isTerminalOpen || isSmartTerminalActive || terminalOnlyMode) ? "flex" : "none" }}
                    >
                        <div
                            className={`term-split-pane ${activeTermPaneId === MAIN_SESSION_ID ? "active" : ""}`}
                            style={terminalPanes.length > 1 ? { flex: terminalPanes.length === 2 ? `${termSplitRatio} 1 0` : "1 1 0" } : { flex: "1 1 0" }}
                            onClick={() => setActiveTermPaneId(MAIN_SESSION_ID)}
                        >
                            {terminalPanes.length > 1 && (
                                <div className="term-split-pane-bar">
                                    <div className="term-split-pane-tag">
                                        <TerminalIcon size={12} className="term-split-icon" />
                                        <span className="term-split-title">{terminalPanes[0]?.title || "Terminal 1 (Primary)"}</span>
                                        <span className="term-split-dot primary" />
                                    </div>
                                </div>
                            )}
                            <div className="terminal-container" ref={terminalRef} data-terminal-session={MAIN_SESSION_ID} style={{ flex: 1, minHeight: 0, height: "100%", width: "100%" }}></div>
                        </div>

                        {terminalPanes.length > 1 && (
                            <div
                                className={`term-pane-resizer ${termSplitLayout}`}
                                onMouseDown={handleTermSplitResizerMouseDown}
                            />
                        )}

                        {terminalPanes.slice(1).map((pane) => (
                            <TerminalSplitPane
                                key={pane.id}
                                sessionId={pane.id}
                                title={pane.title}
                                isPrimary={false}
                                isActive={activeTermPaneId === pane.id}
                                theme={currentTermTheme}
                                style={{ flex: terminalPanes.length === 2 ? `${100 - termSplitRatio} 1 0` : "1 1 0" }}
                                onFocus={() => setActiveTermPaneId(pane.id)}
                                onClose={() => closeSplitTerminal(pane.id)}
                                onOpenCloudBrowser={handleLocalLinkClickRef.current}
                                initialCommand={pane.initialCommand}
                            />
                        ))}

                        {/* Dedicated Command History Panel for Manual User Terminal */}
                        <CommandHistoryPanel
                            isOpen={isTermHistoryOpen}
                            onClose={() => setIsTermHistoryOpen(false)}
                            onRun={(cmd) => {
                                invoke("send_ssh_input", { sessionId: activeTermPaneId || MAIN_SESSION_ID, input: cmd + "\n" });
                            }}
                            user={user}
                            ip={ip}
                            profileId={connectedProfileId}
                            sessionId={MAIN_SESSION_ID}
                        />
                    </div>
                </div>
            </div>
            </div>

            <div className="drag-underlay" onDragOver={(e) => e.preventDefault()} />

            <CommandPalette
                isOpen={cmdOpen}
                onClose={() => setCmdOpen(false)}
                onAction={(action, value) => {
                    if (action === 'setView') setActiveView(value);
                    if (action === 'disconnect') disconnect();
                    if (action === 'openQuickVault') openQuickVault();
                    if (action === 'openSplitTerminal') openSplitTerminal();
                }}
            />

            <QuickVaultModal
                isOpen={quickVaultOpen}
                onClose={() => setQuickVaultOpen(false)}
                pasteTarget={vaultPasteTarget}
                onOpenFullVault={() => {
                    setQuickVaultOpen(false);
                    setActiveView("vault");
                }}
            />

            <HostKeyModal />
            <MfaModal />
            <SudoModal />

            <Modal
                isOpen={!!portConfirm}
                title="Forward to Cloud Browser?"
                type="confirm"
                confirmText="Open"
                cancelText="Cancel"
                onCancel={() => setPortConfirm(null)}
                onConfirm={() => {
                    const port = portConfirm.port;
                    confirmedPortsRef.current.add(port);
                    setPortConfirm(null);
                    forwardPortToCloudBrowser(port);
                }}
            >
                Forward <strong>localhost:{portConfirm?.port}</strong> through this SSH session and open it in Cloud Browser?
            </Modal>
        </div>
    );
}
