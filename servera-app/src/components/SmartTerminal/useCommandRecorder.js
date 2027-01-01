import { useCallback, useEffect } from "react";

/**
 * Appends to, or updates, the command history under `cmdHistoryKey` that the
 * drawer's history panel reads. Also records commands announced elsewhere in the
 * app with a "servera-command-executed" event.
 */
export function useCommandRecorder(cmdHistoryKey) {
    const recordExecutedCommand = useCallback(({
        id = null,
        command,
        status = "completed",
        exitCode = null,
        duration = null,
        source = "plan",
    }) => {
        if (!command || !command.trim()) return null;
        const trimmed = command.trim();
        const entryId = id || (Date.now().toString(36) + Math.random().toString(36).slice(2, 6));

        try {
            const raw = localStorage.getItem(cmdHistoryKey);
            let prev = [];
            if (raw) {
                const parsed = JSON.parse(raw);
                if (Array.isArray(parsed)) prev = parsed;
            }
            const existingIdx = prev.findIndex(item => item.id === entryId);
            let updated;
            if (existingIdx >= 0) {
                updated = [...prev];
                updated[existingIdx] = {
                    ...updated[existingIdx],
                    command: trimmed,
                    status,
                    exitCode: exitCode !== null ? exitCode : updated[existingIdx].exitCode,
                    duration: duration !== null ? duration : updated[existingIdx].duration,
                    source: source || updated[existingIdx].source,
                };
            } else {
                const newEntry = {
                    id: entryId,
                    command: trimmed,
                    status,
                    exitCode,
                    duration,
                    source,
                    timestamp: new Date().toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' }),
                };
                updated = [newEntry, ...prev.slice(0, 199)];
            }
            localStorage.setItem(cmdHistoryKey, JSON.stringify(updated.slice(0, 150)));
        } catch (err) {
            console.warn("Failed to persist command history", err);
        }

        return entryId;
    }, [cmdHistoryKey]);

    // Global listener for commands dispatched from elsewhere in the app
    useEffect(() => {
        const handler = (e) => {
            if (e.detail?.command) {
                recordExecutedCommand({
                    command: e.detail.command,
                    status: e.detail.status || "executed",
                    source: e.detail.source || "external",
                });
            }
        };
        window.addEventListener("servera-command-executed", handler);
        return () => window.removeEventListener("servera-command-executed", handler);
    }, [recordExecutedCommand]);

    return recordExecutedCommand;
}
