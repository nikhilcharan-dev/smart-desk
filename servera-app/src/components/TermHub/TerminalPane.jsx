import React, { useEffect, useRef } from 'react';
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { X } from 'lucide-react';
import "@xterm/xterm/css/xterm.css";
import { followSize } from '../../utils/terminal';
import { enableGpuRenderer, predictEcho } from '../../utils/terminalSpeed';
import { isVaultShortcut, acceptTerminalPastes } from '../../utils/shortcuts';
import './TerminalPane.css';

export default function TerminalPane({ sessionId, profile, isActive, onFocus, onClose, showCloseBtn }) {
    const terminalRef = useRef(null);
    const xtermRef = useRef(null);
    const fitAddonRef = useRef(null);

    useEffect(() => {
        if (!sessionId) return;

        const term = new Terminal({
            cursorBlink: true,
            fontFamily: "JetBrains Mono, monospace",
            fontSize: 13,
            theme: {
                background: "#0a0e17",
                foreground: "#c9d1d9",
                cursor: "#3b82f6",
                selection: "#1c2a42",
                black: "#0a0e17",
                red: "#ef4444",
                green: "#10b981",
                yellow: "#f59e0b",
                blue: "#3b82f6",
                magenta: "#8b5cf6",
                cyan: "#06b6d4",
                white: "#e8edf5",
            },
            allowProposedApi: true, // decorations, for predictEcho
        });
        const echo = predictEcho(term);

        const fitAddon = new FitAddon();
        term.loadAddon(fitAddon);
        fitAddonRef.current = fitAddon;

        if (terminalRef.current) {
            term.open(terminalRef.current);
            enableGpuRenderer(term);
        }

        const handleResize = () => {
            if (!fitAddonRef.current || !xtermRef.current) return;
            try {
                fitAddon.fit();
                const dims = fitAddon.proposeDimensions();
                if (dims && dims.cols > 0 && dims.rows > 0) {
                    invoke("resize_terminal", {
                        sessionId: sessionId,
                        cols: dims.cols,
                        rows: dims.rows
                    }).catch(console.error);
                }
            } catch (e) {
                console.warn("Pane resize failed:", e);
            }
        };

        // Listen for SSH output for this session
        let unlisten;
        let cancelled = false;
        // `cancelled` closes the gap between registering the listener and the
        // promise resolving: an unmount in that window used to leave `unlisten`
        // undefined, so the handler stayed attached for the rest of the session.
        listen(`ssh-output:${sessionId}`, (e) => {
            term.write(e.payload, echo.settle);
        }).then(fn => { if (cancelled) fn(); else unlisten = fn; });

        // Handle user input
        term.onData(data => {
            echo.input(data);
            invoke("send_ssh_input", { sessionId, input: data })
                .catch(err => {
                    term.write(`\r\n\x1b[31m[Error] ${err}\x1b[0m\r\n`);
                });
        });

        // Clipboard integration: Ctrl+C copies selection (no SIGINT), Ctrl+V pastes
        term.attachCustomKeyEventHandler((e) => {
            if (e.type !== 'keydown') return true;

            // Quick Vault shortcut: kept from the shell, opened by App's
            // window listener with this pane as the paste target.
            if (isVaultShortcut(e)) return false;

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
                    invoke("send_ssh_input", { sessionId, input: text });
                }).catch(() => {});
                return false;
            }
            return true;
        });

        xtermRef.current = term;
        const stopPastes = acceptTerminalPastes(term, sessionId);

        // Initial fit
        setTimeout(handleResize, 150);
        const stopFollowing = terminalRef.current
            ? followSize(terminalRef.current, term, fitAddon, sessionId)
            : null;

        return () => {
            stopPastes();
            cancelled = true;
            unlisten && unlisten();
            stopFollowing?.();
            echo.dispose();
            term.dispose();
        };
    }, [sessionId]);

    // Re-fit when pane becomes active
    useEffect(() => {
        if (isActive && fitAddonRef.current && xtermRef.current) {
            setTimeout(() => {
                try {
                    fitAddonRef.current.fit();
                    const dims = fitAddonRef.current.proposeDimensions();
                    if (dims && dims.cols > 0 && dims.rows > 0) {
                        invoke("resize_terminal", {
                            sessionId: sessionId,
                            cols: dims.cols,
                            rows: dims.rows
                        }).catch(console.error);
                    }
                } catch (e) {
                    console.warn("Fit on activate failed:", e);
                }
            }, 100);
        }
    }, [isActive, sessionId]);

    return (
        <div
            className={`tp ${isActive ? 'tp--active' : ''}`}
            data-terminal-session={sessionId}
            onClick={onFocus}
        >
            <div className="tp__header">
                <div className="tp__header-left">
                    <span className="tp__indicator" />
                    <span className="tp__title">
                        {profile ? profile.name : 'Terminal'}
                    </span>
                </div>
                <div className="tp__header-right">
                    <span className="tp__session-id">
                        {profile ? `${profile.user}@${profile.ip}` : sessionId}
                    </span>
                    {showCloseBtn && onClose && (
                        <button
                            className="tp__close-btn"
                            onClick={(e) => { e.stopPropagation(); onClose(); }}
                            title="Close session"
                        >
                            <X size={11} />
                        </button>
                    )}
                </div>
            </div>
            <div className="tp__body" ref={terminalRef} />
        </div>
    );
}
