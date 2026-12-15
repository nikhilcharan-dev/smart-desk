import { useState, useRef, useEffect, useMemo } from "react";
import {
    Search, Plus, Download, Zap, Waypoints, Pencil, Trash2, X, ArrowLeft, CornerDownLeft,
    User, Route, ShieldCheck, Server,
} from "lucide-react";
import {
    Titlebar, Brand, OsIcon, GatewayActions, ManualTunnelStop,
} from "./shared";
import { searchProfiles, parseQuickTarget, routeOf, visibleTags, tunnelLabel, tunnelDetail } from "./helpers";
import logo from "../../../assets/logo-32.png";
import "./constellation.css";

/* Design 3 — Constellation
   Your infrastructure drawn as the network it is (think Tailscale's machine
   map or a game's star chart). This machine sits in the middle, running
   gateways orbit it, servers sit on the outer rings and are wired to
   whatever carries them. Hover a node for details, click it to connect. */

const ELLIPSE_MARGIN_X = 124;
const ELLIPSE_MARGIN_Y = 78;

function curve(x1, y1, x2, y2, bow = 0.07) {
    const mx = (x1 + x2) / 2;
    const my = (y1 + y2) / 2;
    const dx = x2 - x1;
    const dy = y2 - y1;
    return `M${x1.toFixed(1)} ${y1.toFixed(1)} Q${(mx - dy * bow).toFixed(1)} ${(my + dx * bow).toFixed(1)} ${x2.toFixed(1)} ${y2.toFixed(1)}`;
}

export default function Constellation({ ctx }) {
    const { profiles, gateways, manualTunnels, tab, isEditing, error } = ctx;
    const stageRef = useRef(null);
    const [size, setSize] = useState({ w: 1000, h: 560 });
    const [query, setQuery] = useState("");

    const showForm = isEditing || tab === "quick";
    const showGateways = tab === "gateways" && !isEditing;
    const drawerOpen = showForm || showGateways;
    const liveCount = gateways.filter(g => g.isActive).length;

    useEffect(() => {
        const el = stageRef.current;
        if (!el) return undefined;
        const ro = new ResizeObserver(([entry]) => {
            const { width, height } = entry.contentRect;
            setSize({ w: Math.max(width, 320), h: Math.max(height, 300) });
        });
        ro.observe(el);
        return () => ro.disconnect();
    }, []);

    /* ── Geometry ── */
    const layout = useMemo(() => {
        const { w, h } = size;
        const cx = w / 2;
        const cy = h / 2;
        const rx = Math.max(150, Math.min(w / 2 - ELLIPSE_MARGIN_X, 840));
        const ry = Math.max(100, Math.min(h / 2 - ELLIPSE_MARGIN_Y, 400));
        const at = (scale, angle) => ({ x: cx + rx * scale * Math.cos(angle), y: cy + ry * scale * Math.sin(angle) });

        const n = profiles.length;
        const twoRings = n > 12;
        const outerCount = twoRings ? Math.ceil(n * 0.6) : n;
        const innerCount = n - outerCount;
        const nodes = profiles.map((p, i) => {
            const outer = i < outerCount;
            const count = outer ? outerCount : innerCount;
            const k = outer ? i : i - outerCount;
            const scale = outer ? 1 : 0.62;
            const offset = outer ? 0 : Math.PI / count;
            const angle = -Math.PI / 2 + offset + (2 * Math.PI * k) / Math.max(count, 1);
            return { p, ...at(scale, angle), scale, tipDown: Math.sin(angle) < 0.15 };
        });

        const gwCount = gateways.length;
        const gwScale = twoRings ? 0.3 : n > 0 ? 0.4 : 0.55;
        const gwNodes = gateways.map((g, i) => {
            const angle = -Math.PI / 2 + Math.PI / 4 + (2 * Math.PI * i) / Math.max(gwCount, 1);
            return { g, ...at(gwScale, angle) };
        });

        return { cx, cy, rx, ry, nodes, gwNodes, rings: twoRings ? [1, 0.62] : [1] };
    }, [size, profiles, gateways]);

    const gwPos = useMemo(() => {
        const m = new Map();
        layout.gwNodes.forEach(n => m.set(n.g.p.id, n));
        return m;
    }, [layout.gwNodes]);

    /* ── Search ── */
    const q = query.trim();
    const matchIds = useMemo(() => new Set(searchProfiles(profiles, q).map(p => p.id)), [profiles, q]);
    const ranked = useMemo(() => searchProfiles(profiles, q), [profiles, q]);
    const target = parseQuickTarget(q);

    const onSearchKey = (e) => {
        if (e.key === "Enter") {
            e.preventDefault();
            if (!q) return;
            if (ranked.length) ctx.connect(ranked[0]);
            else if (target) ctx.prefillQuick(target);
        } else if (e.key === "Escape") {
            setQuery("");
        }
    };

    const searchHint = !q ? null
        : ranked.length ? `Enter to connect to ${ranked[0].name}`
            : target ? `Enter for quick connect to ${target.ip}`
                : "No match";

    /* ── Edges ── */
    const edges = layout.nodes.map(node => {
        const r = routeOf(node.p, gateways);
        const gw = r.via ? gwPos.get(r.via.p.id) : null;
        const live = !!(r.via && r.via.isActive);
        if (gw) {
            return { key: node.p.id, kind: live ? "via live" : "via", d: curve(gw.x, gw.y, node.x, node.y, 0.05), dim: q && !matchIds.has(node.p.id) };
        }
        return { key: node.p.id, kind: "direct", d: curve(layout.cx, layout.cy, node.x, node.y), dim: q && !matchIds.has(node.p.id) };
    });
    const gwEdges = layout.gwNodes.map(n => ({
        key: `g${n.g.p.id}`,
        kind: n.g.isActive ? "gw live" : "gw",
        d: curve(layout.cx, layout.cy, n.x, n.y, -0.06),
    }));

    /* ── Drawer ── */
    let drawer = null;
    if (drawerOpen) {
        let title, sub, back;
        let bodyEl;
        if (showForm) {
            title = isEditing ? (ctx.formData.id ? "Edit profile" : "New profile") : "Quick connect";
            sub = isEditing ? "Saved to your local profile store" : "Connect once without saving a profile";
            back = isEditing ? ctx.cancelEdit : () => ctx.goTab("profiles");
            bodyEl = ctx.renderForm();
        } else if (ctx.editingGateway) {
            title = "Edit gateway";
            sub = ctx.editingGateway.name;
            back = () => ctx.setEditingGateway(null);
            bodyEl = ctx.renderGatewayEditor();
        } else {
            title = "Gateways";
            sub = "Bring a tunnel up to reach private networks";
            back = () => ctx.goTab("profiles");
            bodyEl = (
                <div className="cn-gwlist">
                    {gateways.map(g => (
                        <div key={g.p.id} className={`cn-gw ${g.isActive ? "live" : ""} ${g.isErrored ? "err" : ""}`}>
                            <div className="cn-gw-head">
                                <span className="cn-gw-icon"><Waypoints size={16} /></span>
                                <div className="cn-gw-name">
                                    {g.p.name}
                                    <span className={`cn-status ${g.isErrored ? "err" : g.isActive ? "on" : ""}`}>{g.statusLabel}</span>
                                </div>
                            </div>
                            <div className="cn-gw-detail">{g.detail}</div>
                            <GatewayActions ctx={ctx} row={g} />
                        </div>
                    ))}
                    {manualTunnels.map(t => (
                        <div key={t.id} className="cn-gw live">
                            <div className="cn-gw-head">
                                <span className="cn-gw-icon"><Route size={16} /></span>
                                <div className="cn-gw-name">{tunnelLabel(t)}<span className="cn-status on">Manual</span></div>
                            </div>
                            <div className="cn-gw-detail">{tunnelDetail(t)}</div>
                            <ManualTunnelStop ctx={ctx} tunnel={t} />
                        </div>
                    ))}
                    {gateways.length === 0 && manualTunnels.length === 0 && (
                        <div className="cn-gw-empty">
                            <Waypoints size={30} strokeWidth={1.2} />
                            <b>No gateways yet</b>
                            <span>Import a WireGuard .conf to bring up a tunnel, or forward one port manually.</span>
                        </div>
                    )}
                    <div className="cn-gw-foot">
                        <button className="cn-btn" onClick={() => ctx.goTab("quick")}><Plus size={14} /> Manual tunnel</button>
                        <button className="cn-btn cn-btn--primary" onClick={ctx.importGateway}><Download size={14} /> Start from .conf</button>
                    </div>
                </div>
            );
        }
        drawer = (
            <aside className="cn-drawer" key={`${title}-${ctx.editingGateway?.id || ""}`}>
                <div className="cn-drawer-head">
                    <button className="cn-back" onClick={back} aria-label="Close panel"><ArrowLeft size={16} /></button>
                    <div>
                        <div className="cn-drawer-title">{title}</div>
                        <div className="cn-drawer-sub">{sub}</div>
                    </div>
                </div>
                <div className="cn-drawer-body">{bodyEl}</div>
            </aside>
        );
    }

    return (
        <div className={`cn-root${ctx.isEntering ? " cn-entering" : ""}${drawerOpen ? " cn-root--drawer" : ""}`}>
            <Titlebar />
            <div className="cn-bg" aria-hidden="true"><span className="cn-stars" /><span className="cn-vignette" /></div>

            <div className="cn-brandbar" data-tauri-drag-region>
                <Brand size={38} />
                <div className="cn-summary">
                    <span><Server size={12} />{profiles.length} server{profiles.length === 1 ? "" : "s"}</span>
                    <span className={liveCount ? "live" : ""}>
                        <Waypoints size={12} />{liveCount ? `${liveCount} gateway${liveCount === 1 ? "" : "s"} live` : `${gateways.length} gateway${gateways.length === 1 ? "" : "s"}`}
                    </span>
                </div>
            </div>

            <div className="cn-stage" ref={stageRef}>
                <svg className="cn-lines" width={size.w} height={size.h} viewBox={`0 0 ${size.w} ${size.h}`} aria-hidden="true">
                    {layout.rings.map(s => (
                        <ellipse key={s} cx={layout.cx} cy={layout.cy} rx={layout.rx * s} ry={layout.ry * s} className="cn-ring" />
                    ))}
                    {gateways.length > 0 && (
                        <ellipse cx={layout.cx} cy={layout.cy} rx={layout.rx * (profiles.length > 12 ? 0.3 : 0.4)} ry={layout.ry * (profiles.length > 12 ? 0.3 : 0.4)} className="cn-ring cn-ring--gw" />
                    )}
                    {edges.map(e => <path key={e.key} d={e.d} className={`cn-edge ${e.kind}${e.dim ? " dim" : ""}`} />)}
                    {gwEdges.map(e => <path key={e.key} d={e.d} className={`cn-edge ${e.kind}`} />)}
                </svg>

                {/* hub */}
                <div className="cn-hub" style={{ left: layout.cx, top: layout.cy }}>
                    <span className="cn-hub-wave" /><span className="cn-hub-wave cn-hub-wave--2" />
                    <div className="cn-hub-core"><img src={logo} alt="" draggable={false} /></div>
                    <div className="cn-hub-label">This machine</div>
                </div>

                {/* gateways */}
                {layout.gwNodes.map(({ g, x, y }, i) => (
                    <button key={g.p.id} className={`cn-gwnode ${g.isActive ? "live" : ""} ${g.isErrored ? "err" : ""}`}
                        style={{ left: x, top: y, "--i": i }} onClick={() => ctx.goTab("gateways")} title={`${g.p.name}: ${g.statusLabel}`}>
                        <span className="cn-gwnode-hex"><Waypoints size={18} /></span>
                        <span className="cn-gwnode-label">{g.p.name}</span>
                        <span className="cn-gwnode-state">{g.statusLabel}</span>
                    </button>
                ))}

                {/* servers */}
                {layout.nodes.map(({ p, x, y, tipDown }, i) => {
                    const r = routeOf(p, gateways);
                    const tags = visibleTags(p).slice(0, 2);
                    const dim = q && !matchIds.has(p.id);
                    const top = ranked[0]?.id === p.id && q;
                    return (
                        <div key={p.id} className={`cn-node ${dim ? "dim" : ""} ${top ? "top" : ""}`}
                            style={{ left: x, top: y, "--pc": p.color || "#3b82f6", "--i": i }}
                            tabIndex={0} role="button" aria-label={`Connect to ${p.name}`}
                            onClick={() => ctx.connect(p)}
                            onKeyDown={(e) => { if (e.key === "Enter" && e.target === e.currentTarget) ctx.connect(p); }}>
                            <div className="cn-node-avatar"><OsIcon os={p.remote_os} name={p.name} size={19} /></div>
                            <div className="cn-node-label" title={p.name}>{p.name}</div>
                            <div className="cn-node-host">{p.ip}</div>
                            <div className={`cn-tipwrap ${tipDown ? "down" : "up"}`}>
                                <div className="cn-tip">
                                    <div className="cn-tip-name">{p.name}</div>
                                    <div className="cn-tip-host">{p.user}@{p.ip}<span>:{p.port || 22}</span></div>
                                    <div className="cn-tip-chips">
                                        <span><User size={10} />{p.user}</span>
                                        {r.kind !== "direct" && <span className="route">{r.kind === "wg" ? <ShieldCheck size={10} /> : <Route size={10} />}{r.label}{r.via ? ` via ${r.via.p.name}` : ""}</span>}
                                        {tags.map(t => <span key={t}>{t}</span>)}
                                    </div>
                                    <div className="cn-tip-actions">
                                        <span className="cn-tip-go">Connect <CornerDownLeft size={12} /></span>
                                        <button className="ld-icon-btn" title="Edit" onClick={(e) => ctx.edit(e, p)}><Pencil size={12} /></button>
                                        <button className="ld-icon-btn danger" title="Delete" onClick={(e) => ctx.remove(e, p.id)}><Trash2 size={12} /></button>
                                    </div>
                                </div>
                            </div>
                        </div>
                    );
                })}

                {profiles.length === 0 && (
                    <div className="cn-empty" style={{ top: layout.cy + 92 }}>
                        <b>Nothing in orbit yet</b>
                        <span>Add a server or import your ~/.ssh/config to populate the map.</span>
                    </div>
                )}
            </div>

            {drawer}

            {error && !drawerOpen && <div className="error-text cn-error">{error}</div>}

            <div className="cn-dock" role="toolbar" aria-label="Actions">
                <label className={`cn-search ${q && !ranked.length && !target ? "none" : ""}`}>
                    <Search size={15} />
                    <input value={query} onChange={(e) => setQuery(e.target.value)} onKeyDown={onSearchKey}
                        placeholder="Find a server or user@host" spellCheck={false} aria-label="Find a server" />
                    {q ? <button onClick={() => setQuery("")} aria-label="Clear search"><X size={13} /></button> : null}
                    {searchHint && <span className="cn-search-hint">{searchHint}</span>}
                </label>
                <span className="cn-dock-sep" />
                <button className={`cn-dock-btn ${showGateways ? "active" : ""}`} onClick={() => ctx.goTab("gateways")}>
                    <Waypoints size={15} /> Gateways
                    {liveCount > 0 && <span className="cn-dock-live" />}
                </button>
                <button className={`cn-dock-btn ${tab === "quick" && !isEditing ? "active" : ""}`} onClick={() => ctx.goTab("quick")}>
                    <Zap size={15} /> Quick connect
                </button>
                <span className="cn-dock-sep" />
                <button className="cn-dock-btn" onClick={ctx.openImport}><Download size={15} /> Import</button>
                <button className="cn-dock-btn cn-dock-btn--primary" onClick={ctx.startNewProfile}><Plus size={15} /> New profile</button>
            </div>
        </div>
    );
}
