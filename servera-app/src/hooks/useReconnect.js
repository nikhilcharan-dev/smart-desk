import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useCallback, useEffect, useRef, useState } from "react";

import { MAIN_SESSION_ID } from "../utils/terminal";

// Ceiling on silent reconnects after a dropped session, and how long the
// connection must hold before that budget is handed back.
const AUTO_RECONNECT_MAX_ATTEMPTS = 3;
const AUTO_RECONNECT_RESET_MS = 60_000;

/** Notices a dropped session, restores it where it can, and drives the banner. */
export function useReconnect({ connected, profileId, setConnected, xtermRef, refit }) {
    const [isReconnecting, setIsReconnecting] = useState(false);
    // Set when the backend reports the transport died under us, cleared once a
    // reconnect succeeds. Drops used to be silent — the reader thread emitted
    // `ssh-error:<id>` and nothing listened, so the first sign of trouble was a
    // command failing minutes later.
    const [connectionLost, setConnectionLost] = useState(null);
    // Budget for silent reconnect attempts, so a flapping host cannot put the
    // app in a reconnect loop. Reset by a manual retry or a stable minute.
    const autoReconnectRef = useRef({ attempts: 0, lastAt: 0 });

    const reconnect = useCallback(async () => {
        if (!profileId) {
            // Quick-connect: no stored credentials — fall back to login
            await invoke("close_ssh_session", { sessionId: MAIN_SESSION_ID }).catch(() => {});
            setConnected(false);
            xtermRef.current?.dispose();
            return;
        }
        setIsReconnecting(true);
        try {
            await invoke("close_ssh_session", { sessionId: MAIN_SESSION_ID }).catch(() => {});
            await invoke("connect_to_profile", { profileId, sessionId: MAIN_SESSION_ID });
            xtermRef.current?.clear();
            refit(300);
        } catch (err) {
            console.error("Reconnect failed:", err);
            setConnected(false);
            xtermRef.current?.dispose();
        } finally {
            setIsReconnecting(false);
        }
    }, [profileId, setConnected, xtermRef, refit]);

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
            if (!profileId) return;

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
    }, [connected, profileId, reconnect]);

    // The banner's Retry button.
    const retry = useCallback(() => {
        autoReconnectRef.current.attempts = 0;
        reconnect();
    }, [reconnect]);

    const dismiss = useCallback(() => setConnectionLost(null), []);

    return { isReconnecting, connectionLost, reconnect, retry, dismiss };
}
