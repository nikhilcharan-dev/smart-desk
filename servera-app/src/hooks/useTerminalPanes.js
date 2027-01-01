import { invoke } from "@tauri-apps/api/core";
import { useCallback, useRef, useState } from "react";

import { MAIN_SESSION_ID } from "../utils/terminal";
import { focusedTerminalSession } from "../utils/shortcuts";
import { startDrag } from "../utils/drag";

const PRIMARY_PANE = { id: MAIN_SESSION_ID, title: "Terminal 1 (Primary)", isPrimary: true };

/**
 * The drawer's split terminals. The primary pane is always there; each other one
 * is a second shell on the same connection.
 */
export function useTerminalPanes({ connected, connection, isTerminalOpen, setTerminalOpen, terminalOnlyMode, refit }) {
    const [panes, setPanes] = useState([PRIMARY_PANE]);
    const [activeId, setActiveId] = useState(MAIN_SESSION_ID);
    const [layout, setLayout] = useState("columns"); // 'columns' | 'rows'
    const [ratio, setRatio] = useState(50); // % for first pane when 2 panes
    const containerRef = useRef(null);

    // Open a parallel split terminal session connected to the same VM.
    // `label` names the pane (and survives the renumbering on close);
    // `command` is typed into its shell once the shell is up - the Docker
    // panel's "shell into container" is this. Throws when no pane can open.
    const open = useCallback(async ({ label, command } = {}) => {
        if (!connected) throw new Error("Not connected");
        if (panes.length >= 4) {
            throw new Error("All four terminal panes are in use. Close one and try again.");
        }

        if (!isTerminalOpen && !terminalOnlyMode) {
            setTerminalOpen(true);
        }

        const newSessionId = `sub-term-${Date.now()}`;
        const newTitle = label || `Terminal ${panes.length + 1}`;
        const { ip, user, port, password, privateKey, proxyJump, profileId } = connection;

        if (profileId) {
            await invoke("connect_to_profile", {
                profileId,
                sessionId: newSessionId,
                primary: false,
            });
        } else {
            await invoke("start_ssh_session", {
                sessionId: newSessionId,
                ip,
                user,
                port: Number(port) || 22,
                password: password || null,
                privateKey: privateKey || null,
                proxyJump: proxyJump || null,
                primary: false,
            });
        }

        setPanes(prev => [...prev, { id: newSessionId, title: newTitle, label, isPrimary: false, initialCommand: command }]);
        setActiveId(newSessionId);
        refit(100);
        return newSessionId;
    }, [connected, connection, isTerminalOpen, setTerminalOpen, terminalOnlyMode, panes.length, refit]);

    const openSplit = useCallback(() => {
        open().catch((err) => console.error("Failed to open split terminal session:", err));
    }, [open]);

    // Close a secondary split terminal session
    const close = useCallback(async (paneId) => {
        if (paneId === MAIN_SESSION_ID) return;

        try {
            await invoke("close_ssh_session", { sessionId: paneId }).catch(() => {});
        } finally {
            setPanes(prev => {
                const next = prev.filter(p => p.id !== paneId);
                return next.map((p, idx) => ({
                    ...p,
                    title: p.isPrimary ? PRIMARY_PANE.title : (p.label || `Terminal ${idx + 1}`)
                }));
            });
            setActiveId(prev => (prev === paneId ? MAIN_SESSION_ID : prev));
            refit(100);
        }
    }, [refit]);

    // The terminal being typed in, else the pane last clicked; only ever a split
    // pane of this drawer, never the primary or a TermHub session.
    const closeFocused = useCallback(() => {
        const pane = focusedTerminalSession() ?? activeId;
        if (pane !== MAIN_SESSION_ID && panes.some(p => p.id === pane)) {
            close(pane);
        }
    }, [activeId, panes, close]);

    // Draggable resizer between split terminal panes
    const startResize = useCallback((e) => {
        const columns = layout === "columns";
        startDrag(e, {
            cursor: columns ? "col-resize" : "row-resize",
            onMove: (ev) => {
                if (!containerRef.current) return;
                const rect = containerRef.current.getBoundingClientRect();
                const next = columns
                    ? ((ev.clientX - rect.left) / rect.width) * 100
                    : ((ev.clientY - rect.top) / rect.height) * 100;
                setRatio(Math.max(15, Math.min(85, next)));
            },
            onEnd: () => refit(50),
        });
    }, [layout, refit]);

    const toggleLayout = useCallback(() => setLayout(l => (l === "columns" ? "rows" : "columns")), []);

    // For disconnect. The chosen columns/rows layout is kept.
    const reset = useCallback(() => {
        setPanes([PRIMARY_PANE]);
        setActiveId(MAIN_SESSION_ID);
        setRatio(50);
    }, []);

    return {
        panes, activeId, setActiveId, layout, toggleLayout, ratio,
        containerRef, open, openSplit, close, closeFocused, startResize, reset,
    };
}
