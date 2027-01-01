import { invoke } from "@tauri-apps/api/core";
import { memo, useCallback, useEffect, useRef, useState } from "react";
import { RefreshCw } from "lucide-react";

import "./App.css";
import { MAIN_SESSION_ID } from "./utils/terminal";
import { focusedTerminalSession } from "./utils/shortcuts";
import { startDrag } from "./utils/drag";
import { ConnectionContext, NO_CONNECTION } from "./context/connection";
import { useMainTerminal } from "./hooks/useMainTerminal";
import { useTerminalPanes } from "./hooks/useTerminalPanes";
import { useReconnect } from "./hooks/useReconnect";
import { usePortForward } from "./hooks/usePortForward";
import { useGlobalShortcuts } from "./hooks/useGlobalShortcuts";
import { useSidebarItems } from "./hooks/useSidebarItems";
import { DEFAULT_SIDEBAR_ITEMS } from "./constants";
import ConnectionHub from "./pages/login/Login.jsx";
import ViewHost from "./components/AppShell/ViewHost";
import TerminalDrawer from "./components/TerminalDrawer/TerminalDrawer";
import TopBarView from "./components/TopBar/TopBar";
import Sidebar from "./components/Sidebar/Sidebar";
import CommandPalette from "./components/CommandPalette/CommandPalette";
import QuickVaultModal from "./components/Vault/QuickVaultModal";
import Modal from "./components/Common/Modal";
import MfaModal from "./components/Common/MfaModal";
import SudoModal from "./components/Common/SudoModal";
import HostKeyModal from "./components/Common/HostKeyModal";
import StartupAnimation from "./components/StartupAnimation/StartupAnimation";

const TopBar = memo(TopBarView);

// How OpsPilot and the terminal sit together.
const SMART_LAYOUT = "side-by-side";

export default function App() {
    const [showStartup, setShowStartup] = useState(true);
    const [loginEntering, setLoginEntering] = useState(false);
    const [connected, setConnected] = useState(false);
    const [isConnecting, setIsConnecting] = useState(false);
    const [connection, setConnection] = useState(NO_CONNECTION);
    const { ip, user, profileName, profileId } = connection;

    // A sidebar id, or "settings" / "cloudbrowser".
    const [activeView, setActiveView] = useState("dashboard");
    const [sidebarItems, setSidebarItems] = useSidebarItems();

    const [cmdOpen, setCmdOpen] = useState(false);
    const [quickVaultOpen, setQuickVaultOpen] = useState(false);
    // The terminal a secret picked in the Quick Vault is pasted into: the one
    // that had focus when the vault opened, or the one whose Vault button
    // opened it. Null (opened from anywhere else) means copy only.
    const [vaultPasteTarget, setVaultPasteTarget] = useState(null);
    const openQuickVault = useCallback((target) => {
        setVaultPasteTarget(target ?? focusedTerminalSession());
        setQuickVaultOpen(true);
    }, []);

    const [isTerminalOpen, setTerminalOpen] = useState(false);
    const [splitRatio, setSplitRatio] = useState(50); // terminal takes this % of space
    const [showOpsPilot, setShowOpsPilot] = useState(false); // whether OpsPilot panel is visible
    const appMainRef = useRef(null);

    const isSmartTerminalActive = activeView === "terminal" && showOpsPilot;
    // Terminal-only mode: terminal tab active but OpsPilot closed → xterm goes fullscreen
    const terminalOnlyMode = activeView === "terminal" && !showOpsPilot;

    // Stable handlers for the memoized views and the top bar.
    const closeOpsPilot = useCallback(() => setShowOpsPilot(false), []);
    const openPilot = useCallback(() => setShowOpsPilot(true), []);
    const showTunnels = useCallback(() => setActiveView("tunnels"), []);
    const showCloudBrowser = useCallback(() => setActiveView("cloudbrowser"), []);
    const showSettings = useCallback(() => setActiveView("settings"), []);
    const showSystemMonitor = useCallback(() => setActiveView("dashboard"), []);
    const showCommands = useCallback(() => setCmdOpen(true), []);
    const showQuickVault = useCallback(() => openQuickVault(), [openQuickVault]);

    const portForward = usePortForward(connection, showCloudBrowser);
    const terminal = useMainTerminal(connected, portForward.openLocalPort);
    const panes = useTerminalPanes({
        connected, connection, isTerminalOpen, setTerminalOpen, terminalOnlyMode, refit: terminal.refit,
    });
    const link = useReconnect({
        connected, profileId, setConnected, xtermRef: terminal.xtermRef, refit: terminal.refit,
    });

    useGlobalShortcuts({
        toggleCommandPalette: () => setCmdOpen(prev => !prev),
        toggleQuickVault: () => (quickVaultOpen ? setQuickVaultOpen(false) : openQuickVault()),
        openQuickVault,
        openSplit: panes.openSplit,
        closeSplit: panes.closeFocused,
    });

    // Re-fit terminal when layout/split changes. Dragging a divider changes the
    // ratio on every mouse move: only the last one is worth a refit.
    const { refit } = terminal;
    useEffect(() => {
        if (connected && isTerminalOpen) {
            const timer = setTimeout(() => refit(0), 300);
            return () => clearTimeout(timer);
        }
    }, [refit, isTerminalOpen, connected, activeView, splitRatio, showOpsPilot, panes.panes.length, panes.layout, panes.ratio]);

    // Draggable resizer between terminal and AI IDE
    const startResize = useCallback((e) => {
        startDrag(e, {
            cursor: "col-resize",
            onMove: (ev) => {
                if (!appMainRef.current) return;
                const rect = appMainRef.current.getBoundingClientRect();
                const ratio = ((ev.clientX - rect.left) / rect.width) * 100;
                setSplitRatio(Math.max(20, Math.min(80, ratio)));
            },
            onEnd: () => refit(50),
        });
    }, [refit]);

    const handleConnected = useCallback((next) => {
        setConnection(next);
        setConnected(true);
    }, []);

    const disconnect = async () => {
        // Tear down every backend session — the main terminal, TermHub panes,
        // log streams and tunnels. Closing only the main session left readers
        // and forwards attached to the old host, so its output kept arriving
        // after connecting to a different server.
        await invoke("disconnect_all").catch(() => {});
        setConnected(false);
        setLoginEntering(false);
        setConnection(NO_CONNECTION);
        // Per-connection UI state
        setActiveView("dashboard");
        setTerminalOpen(false);
        setShowOpsPilot(false);
        portForward.reset();
        panes.reset();
        terminal.dispose();
    };

    if (!connected) {
        return (
            <>
                {/* ConnectionHub always rendered — startup animation overlays on top */}
                <ConnectionHub
                    isEntering={loginEntering}
                    ip={ip}
                    user={user}
                    setIsConnecting={setIsConnecting}
                    onConnected={handleConnected}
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
        <ConnectionContext value={connection}>
        <div className="app-shell" onDragOver={(e) => e.preventDefault()}>
            {link.connectionLost && (
                <div className="conn-lost-banner">
                    <RefreshCw size={13} style={link.isReconnecting ? { animation: 'spin 1s linear infinite' } : {}} />
                    <span>
                        {link.isReconnecting
                            ? "Connection dropped — reconnecting…"
                            : `Connection dropped: ${link.connectionLost}`}
                    </span>
                    {!link.isReconnecting && (
                        <button onClick={link.retry}>Retry</button>
                    )}
                    <button className="conn-lost-dismiss" onClick={link.dismiss}>Dismiss</button>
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
            <div ref={appMainRef} className={`app-main ${isSmartTerminalActive ? `smart-terminal-layout ${SMART_LAYOUT}` : ""}`} onDragOver={(e) => e.preventDefault()}>
                <div className="view-container" onDragOver={(e) => e.preventDefault()}
                    style={terminalOnlyMode ? { display: "none" } : isSmartTerminalActive && isTerminalOpen ? {
                        flex: `${100 - splitRatio} 1 0`,
                        minHeight: 0,
                        minWidth: 0,
                        overflow: "hidden",
                    } : undefined}>
                    <ViewHost
                        activeView={activeView}
                        connection={connection}
                        xtermRef={terminal.xtermRef}
                        smartLayout={SMART_LAYOUT}
                        closeOpsPilot={closeOpsPilot}
                        cloudBrowserUrl={portForward.url}
                        openCloudBrowser={portForward.openUrl}
                        closeCloudBrowser={portForward.closeUrl}
                        forwardPort={portForward.forward}
                        openTerminalPane={panes.open}
                        showTunnels={showTunnels}
                        showSystemMonitor={showSystemMonitor}
                        sidebarItems={sidebarItems}
                        setSidebarItems={setSidebarItems}
                    />
                </div>

                {/* Draggable resizer between panels */}
                {isSmartTerminalActive && isTerminalOpen && (
                    <div
                        className={`split-resizer ${SMART_LAYOUT}`}
                        onMouseDown={startResize}
                    />
                )}

                <TerminalDrawer
                    terminal={terminal}
                    panes={panes}
                    isOpen={isTerminalOpen}
                    onToggle={setTerminalOpen}
                    terminalOnlyMode={terminalOnlyMode}
                    isSmartTerminalActive={isSmartTerminalActive}
                    splitRatio={splitRatio}
                    isReconnecting={link.isReconnecting}
                    onReconnect={link.reconnect}
                    onOpenVault={openQuickVault}
                    onOpenPilot={openPilot}
                    onOpenLocalPort={portForward.openLocalPort}
                />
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
                    if (action === 'openSplitTerminal') panes.openSplit();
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
                isOpen={!!portForward.portConfirm}
                title="Forward to Cloud Browser?"
                type="confirm"
                confirmText="Open"
                cancelText="Cancel"
                onCancel={portForward.cancelPort}
                onConfirm={portForward.confirmPort}
            >
                Forward <strong>localhost:{portForward.portConfirm?.port}</strong> through this SSH session and open it in Cloud Browser?
            </Modal>
        </div>
        </ConnectionContext>
    );
}
