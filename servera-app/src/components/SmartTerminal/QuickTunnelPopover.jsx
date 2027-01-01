import { invoke } from "@tauri-apps/api/core";
import { useCallback, useEffect, useState } from "react";
import { ArrowRightLeft, ChevronRight, Cloud, Plus, X } from "lucide-react";

import { useConnection } from "../../context/connection";
import { MAIN_SESSION_ID } from "../../utils/terminal";

/** Forwarding and viewing ports without leaving the terminal. */
export default function QuickTunnelPopover({ onOpenCloudBrowser }) {
    const { ip, user, port, password, privateKey, proxyJump, profileId } = useConnection();
    const [open, setOpen] = useState(false);
    const [tunnels, setTunnels] = useState([]);
    const [localPort, setLocalPort] = useState("");
    const [remotePort, setRemotePort] = useState("");
    const [busy, setBusy] = useState(false);
    const [error, setError] = useState(null);

    const refresh = useCallback(async () => {
        try {
            const list = await invoke("get_active_tunnels");
            setTunnels(list || []);
        } catch { /* ignore */ }
    }, []);

    useEffect(() => {
        if (open) refresh();
    }, [open, refresh]);

    const create = async () => {
        if (!localPort || !remotePort) return;
        setBusy(true);
        setError(null);
        try {
            await invoke("create_tunnel", {
                sessionId: MAIN_SESSION_ID,
                tunnelId: `quick-${Date.now()}`,
                tunnelType: "local",
                localPort: parseInt(localPort, 10),
                remoteHost: "127.0.0.1",
                remotePort: parseInt(remotePort, 10),
                ip, user,
                port: port || 22,
                password: password || null,
                privateKey: privateKey || null,
                proxyJump: proxyJump || null,
                profileId: profileId || null,
            });
            setLocalPort("");
            setRemotePort("");
            refresh();
        } catch (err) {
            setError(String(err));
        } finally {
            setBusy(false);
        }
    };

    const close = async (tunnelId) => {
        try {
            await invoke("close_tunnel", { tunnelId });
            refresh();
        } catch { /* ignore */ }
    };

    return (
        <div className="op-popover-anchor">
            <button
                className={`op-icon-btn ${open ? "active" : ""}`}
                onClick={() => setOpen(p => !p)}
                title="Other Tunnels"
            >
                <ArrowRightLeft size={14} />
            </button>
            {open && (
                <div className="op-tunnel-popover">
                    <div className="op-tunnel-popover-title">Quick Tunnels</div>

                    <div className="op-tunnel-popover-form">
                        <input
                            type="number"
                            placeholder="Local"
                            value={localPort}
                            onChange={e => setLocalPort(e.target.value)}
                        />
                        <ChevronRight size={12} />
                        <input
                            type="number"
                            placeholder="Remote"
                            value={remotePort}
                            onChange={e => setRemotePort(e.target.value)}
                        />
                        <button
                            className="op-icon-btn"
                            onClick={create}
                            disabled={busy || !localPort || !remotePort}
                            title="Create tunnel"
                        >
                            <Plus size={14} />
                        </button>
                    </div>
                    {error && <div className="op-tunnel-popover-error">{error}</div>}

                    <div className="op-tunnel-popover-list">
                        {tunnels.length === 0 ? (
                            <div className="op-tunnel-popover-empty">No active tunnels</div>
                        ) : tunnels.map(t => (
                            <div key={t.id} className="op-tunnel-popover-item">
                                <span>
                                    {t.tunnel_type === "dynamic" ? `SOCKS5 :${t.local_port}` : `:${t.local_port} → ${t.remote_host}:${t.remote_port}`}
                                </span>
                                <div className="op-tunnel-popover-item-actions">
                                    {t.tunnel_type === "local" && onOpenCloudBrowser && (
                                        <button
                                            className="op-icon-btn"
                                            title="Open in Cloud Browser"
                                            onClick={() => { onOpenCloudBrowser(`http://localhost:${t.local_port}`); setOpen(false); }}
                                        >
                                            <Cloud size={13} />
                                        </button>
                                    )}
                                    <button className="op-icon-btn" title="Close tunnel" onClick={() => close(t.id)}>
                                        <X size={13} />
                                    </button>
                                </div>
                            </div>
                        ))}
                    </div>
                </div>
            )}
        </div>
    );
}
