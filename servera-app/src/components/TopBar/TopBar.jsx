import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Wifi, WifiOff, Shield, KeyRound, LogOut, Search, Settings, Cpu, MemoryStick, HardDrive, ArrowUp, ArrowDown } from "lucide-react";
import WindowControls from "../Common/WindowControls";
import { VAULT_SHORTCUT } from "../../utils/shortcuts";
import { useServerMetrics } from "../../utils/serverMetrics";
import "./TopBar.css";

const WG_STATUS_LABELS = {
    starting: "Starting…",
    running: "Connected",
    active: "Active",
    restarting: "Restarting…",
    error: "Error",
};

/** Samples the latency badge takes its minimum over (probe runs every 5s). */
const LATENCY_WINDOW = 8;

/** Returns a CSS class name and label for a latency value (ms). */
function latencyClass(ms) {
    if (ms === null || ms === undefined) return { cls: "lat-unknown", label: "—" };
    if (ms < 60)  return { cls: "lat-good",    label: `${ms}ms` };
    if (ms < 150) return { cls: "lat-medium",  label: `${ms}ms` };
    return              { cls: "lat-poor",     label: `${ms}ms` };
}

const loadClass = (pct) => (pct > 80 ? "high" : pct > 60 ? "warn" : "");

/** The System Monitor numbers, for the other tabs. Clicking it opens System Monitor. */
function MetricsStrip({ onOpen }) {
    const m = useServerMetrics();
    if (!m) return null;
    const gauges = [
        ["CPU", Cpu, m.cpu],
        ["Memory", MemoryStick, m.mem],
        ["Disk", HardDrive, m.disk],
    ].filter(([, , pct]) => pct != null);

    return (
        <button className="topbar-metrics" onClick={onOpen} title="Open System Monitor">
            {gauges.map((gauge) => {
                const [name, Icon, pct] = gauge;
                return (
                    <span key={name} className={`topbar-metric ${loadClass(pct)}`} title={`${name} ${pct}%`}>
                        <Icon size={11} aria-label={name} />
                        {pct}%
                    </span>
                );
            })}
            {m.rx != null && (
                <span className="topbar-metric topbar-metric-net" title="Network, MB/s up and down">
                    <ArrowUp size={10} />{m.tx.toFixed(2)}
                    <ArrowDown size={10} />{m.rx.toFixed(2)}
                </span>
            )}
        </button>
    );
}

// macOS/mobile-style Control Center: a WiFi-shaped icon in the top-right
// that reflects the active gateway's live status, and opens a
// popover to switch gateways on/off without leaving whatever view is open.
export default function TopBar({
    ip,
    user,
    profileName,
    sessionId,
    onOpenVault,
    onOpenCmd,
    onOpenSettings,
    isSettingsActive,
    onDisconnect,
    showMetrics,
    onOpenMetrics,
}) {
    const [profiles, setProfiles] = useState([]);
    const [wgStatus, setWgStatus] = useState(null); // null = no active wireguard gateway
    const [tunnels, setTunnels] = useState([]);
    const [open, setOpen] = useState(false);
    const [busyId, setBusyId] = useState(null);
    const [error, setError] = useState(null);
    const anchorRef = useRef(null);

    // ── Latency probe ─────────────────────────────────────────────────────────
    // The probe is an SSH round trip, so every sample is network RTT plus
    // whatever queued it (a transfer on the same connection, a busy server).
    // That only ever adds time, so the badge shows the minimum of the last
    // LATENCY_WINDOW samples, which is the closest to the real path RTT; the
    // newest sample is kept for the tooltip.
    const [latency, setLatency] = useState(null); // { min, last, count } or null
    const latencyTimerRef = useRef(null);
    const latencySamplesRef = useRef([]);

    const probeLatency = useCallback(async () => {
        if (!sessionId) return;
        try {
            const ms = await invoke("get_connection_latency", { sessionId });
            // null = connection busy, sample skipped; keep the last reading.
            if (ms == null) return;
            const samples = [...latencySamplesRef.current, ms].slice(-LATENCY_WINDOW);
            latencySamplesRef.current = samples;
            setLatency({ min: Math.min(...samples), last: ms, count: samples.length });
        } catch {
            latencySamplesRef.current = [];
            setLatency(null);
        }
    }, [sessionId]);

    useEffect(() => {
        latencySamplesRef.current = [];       // a new session is a new path
        if (!sessionId) { setLatency(null); return; }
        probeLatency();                       // probe immediately on mount/reconnect
        latencyTimerRef.current = setInterval(probeLatency, 5000);
        return () => clearInterval(latencyTimerRef.current);
    }, [sessionId, probeLatency]);
    // ─────────────────────────────────────────────────────────────────────────

    const loadProfiles = useCallback(async () => {
        try {
            const list = await invoke("load_profiles");
            setProfiles(list || []);
        } catch { /* ignore */ }
    }, []);

    const loadStatus = useCallback(async () => {
        try {
            const status = await invoke("get_wireguard_status");
            setWgStatus(status || null);
        } catch { /* ignore */ }
    }, []);

    const loadTunnels = useCallback(async () => {
        try {
            const list = await invoke("get_active_tunnels");
            setTunnels(list || []);
        } catch { /* ignore */ }
    }, []);

    const refreshAll = useCallback(() => {
        loadProfiles();
        loadStatus();
        loadTunnels();
    }, [loadProfiles, loadStatus, loadTunnels]);

    useEffect(() => {
        refreshAll();
    }, [refreshAll]);

    useEffect(() => {
        if (open) {
            refreshAll();
        }
    }, [open, refreshAll]);

    useEffect(() => {
        let unlisten;
        let cancelled = false;
        listen("tunnel-status", (e) => {
            if (e.payload?.type !== "wireguard") return;
            setWgStatus(e.payload.status === "stopped" ? null : e.payload);
            loadTunnels();
        }).then(fn => { if (cancelled) fn(); else unlisten = fn; });
        return () => { cancelled = true; if (unlisten) unlisten(); };
    }, [loadTunnels]);

    useEffect(() => {
        if (!open) return;
        const onClick = (e) => {
            if (anchorRef.current && !anchorRef.current.contains(e.target)) setOpen(false);
        };
        document.addEventListener("mousedown", onClick);
        return () => document.removeEventListener("mousedown", onClick);
    }, [open]);

    const gateways = profiles.filter(p => p.wg_config || p.tags?.includes("gateway"));

    const isGatewayActive = useCallback((g) => {
        if (g.wg_config) {
            const matchesId = wgStatus?.profileId === g.id;
            const matchesEndpoint = wgStatus?.endpoint && g.wg_config?.endpoint && wgStatus.endpoint === g.wg_config.endpoint;
            return !!(wgStatus && (matchesId || matchesEndpoint) && wgStatus.status !== "stopped" && wgStatus.status !== "error");
        }
        return tunnels.some(t => t.id.includes(g.ip) || (g.id && t.id.includes(g.id)));
    }, [wgStatus, tunnels]);

    const isAnyWgActive = wgStatus && wgStatus.status !== "stopped" && wgStatus.status !== "error";
    const isAnySshActive = tunnels.some(t => !t.id.startsWith("wg-"));
    const isAnyActive = isAnyWgActive || isAnySshActive;

    const status = wgStatus?.status || null;
    const iconClass = status === "error"
        ? "error"
        : isAnyActive
            ? (status === "starting" || status === "restarting" ? "connecting" : "connected")
            : "";

    const handleToggle = async (profile) => {
        setBusyId(profile.id);
        setError(null);
        const active = isGatewayActive(profile);
        try {
            if (active) {
                await invoke("stop_all_tunnels");
                setWgStatus(null);
                setTunnels([]);
            } else {
                await invoke("start_gateway_from_profile", { profileId: profile.id });
            }
            await loadStatus();
            await loadTunnels();
        } catch (err) {
            setError(String(err));
        } finally {
            setBusyId(null);
        }
    };

    const { cls: latCls, label: latLabel } = latencyClass(latency ? latency.min : null);
    const latTitle = latency
        ? `Lowest of the last ${latency.count} SSH round trips: ${latency.min}ms\nLatest: ${latency.last}ms`
        : "Measuring connection…";
    const showLatency = !!(ip || profileName) && sessionId;

    return (
        <div className="topbar" data-tauri-drag-region>
            <div className="topbar-left">
                {(ip || profileName) && (
                    <span className="topbar-conn">
                        {profileName || `${user}@${ip}`}
                    </span>
                )}
                {showLatency && (
                    <span
                        className={`topbar-latency ${latCls}`}
                        title={latTitle}
                    >
                        <span className="topbar-latency-dot" />
                        <span className="topbar-latency-val">{latLabel}</span>
                    </span>
                )}
                {showMetrics && <MetricsStrip onOpen={onOpenMetrics} />}
            </div>
            {onOpenCmd ? (
                <button
                    className="topbar-cmd-btn"
                    onClick={onOpenCmd}
                    title="Command Palette (Ctrl+K)"
                >
                    <Search size={13} />
                    <span className="topbar-cmd-text">Search commands</span>
                    <kbd className="topbar-cmd-kbd">Ctrl+K</kbd>
                </button>
            ) : <span />}
            <div className="topbar-right" ref={anchorRef}>
                {onOpenVault && (
                    <button
                        className="topbar-icon-btn"
                        onClick={onOpenVault}
                        title={`Secrets Vault (${VAULT_SHORTCUT}) — Quick Copy`}
                    >
                        <KeyRound size={15} />
                    </button>
                )}

                <button
                    className={`topbar-icon-btn ${open ? "active" : ""} ${iconClass}`}
                    onClick={() => setOpen(p => !p)}
                    title={
                        status && status !== "stopped"
                            ? `WireGuard: ${WG_STATUS_LABELS[status] || status}`
                            : isAnySshActive
                                ? "SSH Gateway: Active"
                                : "Gateways: Off"
                    }
                >
                    {isAnyActive && status !== "error" ? <Wifi size={15} /> : <WifiOff size={15} />}
                </button>

                {onOpenSettings && (
                    <button
                        className={`topbar-icon-btn ${isSettingsActive ? "active" : ""}`}
                        onClick={onOpenSettings}
                        title="Settings & Tools"
                    >
                        <Settings size={15} />
                    </button>
                )}

                {onDisconnect && (
                    <button
                        className="topbar-icon-btn topbar-disconnect"
                        onClick={onDisconnect}
                        title={`Disconnect from ${profileName || ip}`}
                        aria-label="Disconnect"
                    >
                        <LogOut size={15} />
                    </button>
                )}

                <div className="topbar-divider" />
                <WindowControls />

                {open && (
                    <div className="topbar-popover">
                        <div className="topbar-popover-title">
                            <Shield size={13} /> Gateways & Tunnels
                        </div>
                        {gateways.length === 0 ? (
                            <div className="topbar-popover-empty">
                                No gateway profiles yet — import or configure a gateway from the Gateways tab.
                            </div>
                        ) : (
                            <div className="topbar-popover-list">
                                {gateways.map(g => {
                                    const isWg = !!g.wg_config;
                                    const isLiveWg = isWg && (wgStatus?.profileId === g.id || (wgStatus?.endpoint && g.wg_config?.endpoint && wgStatus.endpoint === g.wg_config.endpoint));
                                    const isLiveSsh = !isWg && tunnels.some(t => t.id.includes(g.ip) || (g.id && t.id.includes(g.id)));
                                    const active = isWg
                                        ? !!(isLiveWg && wgStatus?.status !== "stopped" && wgStatus?.status !== "error")
                                        : isLiveSsh;
                                    const isErrored = isWg && isLiveWg && wgStatus?.status === "error";

                                    let label = "Off";
                                    if (busyId === g.id) {
                                        label = "…";
                                    } else if (isErrored) {
                                        label = "Error";
                                    } else if (isWg && isLiveWg) {
                                        label = WG_STATUS_LABELS[wgStatus.status] || wgStatus.status;
                                    } else if (isLiveSsh) {
                                        label = "Active";
                                    }

                                    return (
                                        <button
                                            key={g.id}
                                            className={`topbar-gw-row ${active ? "active" : ""}`}
                                            onClick={() => handleToggle(g)}
                                            disabled={busyId === g.id}
                                            title={g.wg_config ? `WireGuard: ${g.wg_config.endpoint}` : `SSH Gateway: ${g.ip}`}
                                        >
                                            <span className={`topbar-gw-dot ${isErrored ? "error" : active ? "on" : ""}`} />
                                            <span className="topbar-gw-name">{g.name || g.ip}</span>
                                            <span className="topbar-gw-status">{label}</span>
                                        </button>
                                    );
                                })}
                            </div>
                        )}
                        {error && <div className="topbar-popover-error">{error}</div>}
                    </div>
                )}
            </div>
        </div>
    );
}
