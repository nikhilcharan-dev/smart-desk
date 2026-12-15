import { Monitor, Laptop, Server, LayoutTemplate, Pencil, Trash2, Play, Square } from "lucide-react";
import WindowControls from "../../../components/Common/WindowControls";
import logo from "../../../assets/logo-32.png";
import { DESIGNS } from "./helpers";

/* ───────── Monogram / OS icon (shared by every layout) ───────── */

export function OsIcon({ os, name = "", size = 16 }) {
    if (name) {
        const cleaned = name.trim().replace(/[^a-zA-Z0-9_\-\s]/g, "");
        const words = cleaned.split(/[-_\s.]+/).filter(Boolean);
        let initials = "";
        if (words.length >= 2) {
            initials = (words[0][0] + words[1][0]).toUpperCase();
        } else if (cleaned.length >= 2) {
            initials = cleaned.slice(0, 2).toUpperCase();
        } else if (cleaned.length === 1) {
            initials = cleaned.toUpperCase();
        }

        if (initials) {
            return (
                <span
                    style={{
                        fontFamily: "'Oxanium', 'Space Grotesk', system-ui, sans-serif",
                        fontWeight: 800,
                        fontSize: `${Math.round(size * 0.72)}px`,
                        letterSpacing: "0.5px",
                        lineHeight: 1,
                        userSelect: "none",
                    }}
                >
                    {initials}
                </span>
            );
        }
    }

    if (os === "windows") return <Monitor size={size} />;
    if (os === "darwin") return <Laptop size={size} />;
    return <Server size={size} />;
}

/* ───────── Chrome ───────── */

export function Titlebar() {
    return (
        <div className="login-window-titlebar" data-tauri-drag-region>
            <div className="login-window-title">Servera</div>
            <WindowControls />
        </div>
    );
}

export function Brand({ size = 40, wordmark = true, className = "" }) {
    return (
        <div className={`ld-brand ${className}`}>
            <img src={logo} alt="" style={{ width: size, height: size }} draggable={false} />
            {wordmark && <span className="ld-brand-word" style={{ fontSize: Math.round(size * 0.62) }}>Servera</span>}
        </div>
    );
}

/* Lets the user pick their login layout. The choice is persisted by the
   caller (localStorage) and restored on next launch. Lives in the titlebar
   strip so it never collides with any layout's own chrome. */
export function DesignSwitcher({ value, onChange }) {
    return (
        <div className="ld-switcher" role="tablist" aria-label="Login layout" title="Choose your login layout. It is remembered.">
            <LayoutTemplate size={12} className="ld-switcher-icon" />
            {DESIGNS.map(d => (
                <button
                    key={d.id}
                    role="tab"
                    aria-selected={value === d.id}
                    className={value === d.id ? "active" : ""}
                    onClick={() => onChange(d.id)}
                >
                    {d.label}
                </button>
            ))}
        </div>
    );
}

/* ───────── Search helpers ───────── */

/* Wraps the first literal occurrence of the query in <mark>. */
export function Highlight({ text, query }) {
    const q = (query || "").trim();
    if (!q) return text;
    const i = text.toLowerCase().indexOf(q.toLowerCase());
    if (i === -1) return text;
    return (
        <>
            {text.slice(0, i)}
            <mark className="ld-mark">{text.slice(i, i + q.length)}</mark>
            {text.slice(i + q.length)}
        </>
    );
}

/* ───────── Gateway pieces (identical behaviour in every layout) ───────── */

export function GatewayActions({ ctx, row }) {
    const { p, isActive } = row;
    if (ctx.confirmRemoveId === p.id) {
        return (
            <div className="ld-gw-actions" key="confirm">
                <span className="ld-gw-confirm">{isActive ? "Stop and remove?" : "Remove?"}</span>
                <button className="ld-btn ld-btn--danger" onClick={() => ctx.removeGateway(p, isActive)}>Remove</button>
                <button className="ld-btn" onClick={() => ctx.setConfirmRemoveId(null)}>Cancel</button>
            </div>
        );
    }
    return (
        <div className="ld-gw-actions" key="actions">
            <button className="ld-icon-btn" title="Edit gateway" aria-label={`Edit ${p.name}`}
                onClick={() => { ctx.setError(""); ctx.setEditingGateway(p); }}>
                <Pencil size={13} />
            </button>
            <button className="ld-icon-btn danger" title="Remove gateway" aria-label={`Remove ${p.name}`}
                onClick={() => ctx.setConfirmRemoveId(p.id)}>
                <Trash2 size={13} />
            </button>
            {isActive ? (
                <button className="ld-btn ld-btn--danger" onClick={ctx.stopGateways}>
                    <Square size={11} /> Stop
                </button>
            ) : (
                <button className="ld-btn ld-btn--primary" onClick={() => ctx.startGateway(p)}>
                    <Play size={11} /> Start
                </button>
            )}
        </div>
    );
}

export function ManualTunnelStop({ ctx, tunnel }) {
    return (
        <button className="ld-btn ld-btn--danger" onClick={() => ctx.stopTunnel(tunnel.id)}>
            <Square size={11} /> Stop
        </button>
    );
}
