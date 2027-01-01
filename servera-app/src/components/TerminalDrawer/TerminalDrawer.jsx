import { invoke } from "@tauri-apps/api/core";
import { useState } from "react";
import { Terminal as TerminalIcon, RefreshCw, Sparkles, Palette, KeyRound, Plus, Columns2, Rows, Clock } from "lucide-react";

import { useConnection } from "../../context/connection";
import { MAIN_SESSION_ID } from "../../utils/terminal";
import { VAULT_SHORTCUT } from "../../utils/shortcuts";
import { TERMINAL_THEMES } from "../../utils/terminalThemes";
import TerminalSplitPane from "../SmartTerminal/TerminalSplitPane";
import CommandHistoryPanel from "../SmartTerminal/CommandHistoryPanel";

/**
 * The shell at the bottom of the window: its header and its split panes. The
 * primary terminal's element stays mounted whether the drawer is open or not.
 *
 * `terminal` is useMainTerminal's result and `panes` useTerminalPanes'.
 */
export default function TerminalDrawer({
    terminal, panes, isOpen, onToggle, terminalOnlyMode, isSmartTerminalActive, splitRatio,
    isReconnecting, onReconnect, onOpenVault, onOpenPilot, onOpenLocalPort,
}) {
    const { ip, user, profileId } = useConnection();
    const [isHistoryOpen, setHistoryOpen] = useState(false);
    const [themePickerOpen, setThemePickerOpen] = useState(false);
    const { terminalRef, themeId, setThemeId, theme } = terminal;
    const {
        panes: list, activeId, setActiveId, layout, toggleLayout, ratio,
        containerRef, openSplit, close, startResize,
    } = panes;
    const isSplit = list.length > 1;
    // Full height: the Smart Terminal view, with or without OpsPilot beside it.
    const isLive = isSmartTerminalActive || terminalOnlyMode;

    return (
        // Forced open & larger when SmartTerminal active
        <div className={`terminal-drawer ${(isOpen || terminalOnlyMode) ? "open" : "closed"} ${isLive ? "smart-terminal-mode" : ""}`}
            style={terminalOnlyMode ? {
                flex: "1 1 0",
                minHeight: 0,
                minWidth: 0,
                height: "auto",
            } : isSmartTerminalActive && isOpen ? {
                flex: `${splitRatio} 1 0`,
                minHeight: 0,
                minWidth: 0,
            } : undefined}>
            <div className="drawer-handle" onClick={() => {
                if (!isLive) onToggle(!isOpen);
            }}>
                <div className="handle-title">
                    <TerminalIcon size={14} />
                    <span style={{ marginLeft: 8 }}>Terminal</span>
                    {isLive && <span className="handle-live-badge">LIVE</span>}
                </div>
                <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                    <div className="handle-status">{user}@{ip}</div>

                    {/* Terminal Theme Swatches — inline when open */}
                    {themePickerOpen && (
                        <div style={{ display: 'flex', alignItems: 'center', gap: 5 }}>
                            {TERMINAL_THEMES.map(t => (
                                <button
                                    key={t.id}
                                    title={t.name}
                                    className={`term-swatch-btn ${themeId === t.id ? 'active' : ''}`}
                                    onClick={(e) => { e.stopPropagation(); setThemeId(t.id); setThemePickerOpen(false); }}
                                    style={{
                                        width: 14, height: 14,
                                        background: t.swatch,
                                        border: `2px solid ${themeId === t.id ? t.accent : 'transparent'}`,
                                        boxShadow: themeId === t.id ? `0 0 0 2px ${t.accent}55` : 'none',
                                    }}
                                />
                            ))}
                        </div>
                    )}
                    <button
                        className={`drawer-btn ${themePickerOpen ? "is-open" : ""}`}
                        title="Terminal Theme"
                        onClick={(e) => { e.stopPropagation(); setThemePickerOpen(p => !p); }}
                    >
                        <Palette size={12} />
                    </button>

                    <button
                        className="drawer-btn"
                        title={isReconnecting ? "Reconnecting..." : "Reconnect SSH"}
                        onClick={(e) => { e.stopPropagation(); onReconnect(); }}
                        disabled={isReconnecting}
                    >
                        <RefreshCw size={12} style={isReconnecting ? { animation: 'spin 1s linear infinite' } : {}} />
                    </button>

                    <button
                        className="drawer-btn drawer-btn--tinted"
                        title={`Secrets Vault (${VAULT_SHORTCUT}) — copy a credential and paste it into this terminal`}
                        onClick={(e) => { e.stopPropagation(); onOpenVault(activeId || MAIN_SESSION_ID); }}
                    >
                        <KeyRound size={12} />
                        <span>Vault</span>
                    </button>

                    <button
                        className="drawer-btn drawer-btn--tinted"
                        title="Split Terminal (Alt+T) — Open parallel terminal to same VM"
                        onClick={(e) => { e.stopPropagation(); openSplit(); }}
                    >
                        <Plus size={12} />
                        <span>Split</span>
                    </button>

                    <button
                        className={`drawer-btn drawer-btn--tinted ${isHistoryOpen ? "is-open" : ""}`}
                        title="Command History — Previous sessions, host & other users' command history"
                        onClick={(e) => { e.stopPropagation(); setHistoryOpen(p => !p); }}
                    >
                        <Clock size={12} />
                        <span>History</span>
                    </button>

                    {isSplit && (
                        <button
                            className="drawer-btn"
                            title={`Switch layout to ${layout === 'columns' ? 'Rows' : 'Columns'}`}
                            onClick={(e) => { e.stopPropagation(); toggleLayout(); }}
                        >
                            {layout === 'columns' ? <Rows size={13} /> : <Columns2 size={13} />}
                        </button>
                    )}

                    {terminalOnlyMode && (
                        <button
                            className="drawer-btn drawer-btn--pilot"
                            title="Open OpsPilot AI"
                            onClick={(e) => { e.stopPropagation(); onOpenPilot(); }}
                        >
                            <Sparkles size={11} />
                            OpsPilot
                        </button>
                    )}
                </div>
            </div>
            <div
                className={`term-multi-panes ${layout}`}
                ref={containerRef}
                style={{ display: (isOpen || isLive) ? "flex" : "none" }}
            >
                <div
                    className={`term-split-pane ${activeId === MAIN_SESSION_ID ? "active" : ""}`}
                    style={isSplit ? { flex: list.length === 2 ? `${ratio} 1 0` : "1 1 0" } : { flex: "1 1 0" }}
                    onClick={() => setActiveId(MAIN_SESSION_ID)}
                >
                    {isSplit && (
                        <div className="term-split-pane-bar">
                            <div className="term-split-pane-tag">
                                <TerminalIcon size={12} className="term-split-icon" />
                                <span className="term-split-title">{list[0]?.title || "Terminal 1 (Primary)"}</span>
                                <span className="term-split-dot primary" />
                            </div>
                        </div>
                    )}
                    <div className="terminal-container" ref={terminalRef} data-terminal-session={MAIN_SESSION_ID} style={{ flex: 1, minHeight: 0, height: "100%", width: "100%" }}></div>
                </div>

                {isSplit && (
                    <div
                        className={`term-pane-resizer ${layout}`}
                        onMouseDown={startResize}
                    />
                )}

                {list.slice(1).map((pane) => (
                    <TerminalSplitPane
                        key={pane.id}
                        sessionId={pane.id}
                        title={pane.title}
                        isPrimary={false}
                        isActive={activeId === pane.id}
                        theme={theme}
                        style={{ flex: list.length === 2 ? `${100 - ratio} 1 0` : "1 1 0" }}
                        onFocus={() => setActiveId(pane.id)}
                        onClose={() => close(pane.id)}
                        onOpenCloudBrowser={onOpenLocalPort}
                        initialCommand={pane.initialCommand}
                    />
                ))}

                {/* Dedicated Command History Panel for Manual User Terminal */}
                <CommandHistoryPanel
                    isOpen={isHistoryOpen}
                    onClose={() => setHistoryOpen(false)}
                    onRun={(cmd) => {
                        invoke("send_ssh_input", { sessionId: activeId || MAIN_SESSION_ID, input: cmd + "\n" });
                    }}
                    user={user}
                    ip={ip}
                    profileId={profileId}
                    sessionId={MAIN_SESSION_ID}
                />
            </div>
        </div>
    );
}
