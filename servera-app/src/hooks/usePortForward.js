import { invoke } from "@tauri-apps/api/core";
import { useCallback, useRef, useState } from "react";

import { MAIN_SESSION_ID } from "../utils/terminal";

/**
 * Cloud Browser's current URL, and getting a port of the connected server into
 * it. `showCloudBrowser` switches to that view.
 */
export function usePortForward(connection, showCloudBrowser) {
    const [url, setUrl] = useState(null);
    const [portConfirm, setPortConfirm] = useState(null); // { port } | null
    const confirmedPortsRef = useRef(new Set());

    const openUrl = useCallback((next) => {
        setUrl(next);
        showCloudBrowser();
    }, [showCloudBrowser]);

    const closeUrl = useCallback(() => setUrl(null), []);

    // Ensures a local port-forward to 127.0.0.1:<port> on the connected VM
    // exists (reusing one if already active), then opens it in Cloud Browser.
    const forward = useCallback(async (port) => {
        const { ip, user, port: sshPort, password, privateKey, proxyJump, profileId } = connection;
        try {
            const active = await invoke("get_active_tunnels").catch(() => []);
            const existing = (active || []).find(t =>
                t.tunnel_type === "local" &&
                t.remote_port === port &&
                (t.remote_host === "127.0.0.1" || t.remote_host === "localhost")
            );
            if (existing) {
                openUrl(`http://localhost:${existing.local_port}`);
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
                port: sshPort || 22,
                password: password || null,
                privateKey: privateKey || null,
                proxyJump: proxyJump || null,
                profileId: profileId || null,
            });

            let info;
            try {
                info = await tryCreate(port);
            } catch {
                // Local port already taken by something else — retry once on a random free-ish port.
                const fallbackPort = 20000 + Math.floor(Math.random() * 20000);
                info = await tryCreate(fallbackPort);
            }
            openUrl(`http://localhost:${info.local_port}`);
        } catch (err) {
            console.error("Failed to forward port to Cloud Browser:", err);
        }
    }, [connection, openUrl]);

    // What a click on a localhost link in a terminal does. First click on a
    // given remote port asks for confirmation; afterwards (for this session) it
    // forwards straight through.
    const openLocalPort = useCallback((port) => {
        if (confirmedPortsRef.current.has(port)) {
            forward(port);
        } else {
            setPortConfirm({ port });
        }
    }, [forward]);

    const confirmPort = () => {
        const port = portConfirm.port;
        confirmedPortsRef.current.add(port);
        setPortConfirm(null);
        forward(port);
    };

    const cancelPort = useCallback(() => setPortConfirm(null), []);

    // For disconnect.
    const reset = useCallback(() => {
        setUrl(null);
        setPortConfirm(null);
        confirmedPortsRef.current = new Set();
    }, []);

    return { url, openUrl, closeUrl, forward, openLocalPort, portConfirm, confirmPort, cancelPort, reset };
}
