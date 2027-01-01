import { useState, useMemo } from "react";
import {
    Server, Waypoints, Zap, Search, Plus, Download, LayoutList, LayoutGrid, Pencil, Trash2,
    ArrowUpRight, ArrowLeft, Clock, User, Laptop, X, ShieldCheck, Route,
} from "lucide-react";
import {
    Titlebar, Brand, OsIcon, GatewayActions, ManualTunnelStop,
} from "./shared";
import { searchProfiles, formatAgo, routeOf, visibleTags, tunnelLabel, tunnelDetail } from "./helpers";
import "./workspace.css";
import { clickable } from "../../../utils/a11y";

/* Design 2 — Workspace
   A proper app shell, the way Termius / Tailscale's admin console / Vercel
   lay things out: a persistent sidebar (navigation + live network status)
   and a content area of rich, scannable cards. */

function NetworkCard({ ctx }) {
    const live = ctx.gateways.filter(g => g.isActive);
    const first = live[0];
    return (
        <button className={`ws-net ${first ? "live" : ""}`} onClick={() => ctx.goTab("gateways")}>
            <div className="ws-net-head">
                <span className="ws-net-label">Network</span>
                <span className={`ws-net-state ${first ? "on" : ""}`}>
                    <span className="ws-net-dot" />
                    {first ? "Tunnel up" : "Direct"}
                </span>
            </div>
            <div className="ws-net-path" aria-hidden="true">
                <span className="ws-net-node"><Laptop size={13} /></span>
                <span className="ws-net-wire" />
                {first && (
                    <>
                        <span className="ws-net-node ws-net-node--gw"><Waypoints size={13} /></span>
                        <span className="ws-net-wire" />
                    </>
                )}
                <span className="ws-net-node"><Server size={13} /></span>
            </div>
            <div className="ws-net-text">
                {first ? (
                    <>
                        <b>{first.p.name}</b>
                        <span>{live.length > 1 ? `+${live.length - 1} more running` : first.statusLabel}</span>
                    </>
                ) : (
                    <>
                        <b>No gateway running</b>
                        <span>{ctx.gateways.length ? `${ctx.gateways.length} saved. Start one to reach private hosts.` : "Add one to reach private hosts."}</span>
                    </>
                )}
            </div>
        </button>
    );
}

export default function Workspace({ ctx }) {
    const { profiles, gateways, manualTunnels, tab, isEditing, recent, error } = ctx;
    const [query, setQuery] = useState("");
    const [viewMode, setViewMode] = useState(() => localStorage.getItem("profileViewMode") || "grid");

    const view = isEditing ? "edit" : tab;
    const showGwEditor = view === "gateways" && !!ctx.editingGateway;
    const liveCount = gateways.filter(g => g.isActive).length;

    const setView = (m) => { setViewMode(m); localStorage.setItem("profileViewMode", m); };

    const sections = useMemo(() => {
        const q = query.trim();
        if (q) return [{ label: `${searchProfiles(profiles, q).length} matching`, items: searchProfiles(profiles, q) }];
        const lastUsed = (p) => recent[p.id] || p.last_connected || 0;
        const rec = profiles.filter(lastUsed).sort((a, b) => lastUsed(b) - lastUsed(a)).slice(0, 3);
        const ids = new Set(rec.map(p => p.id));
        const rest = profiles.filter(p => !ids.has(p.id)).sort((a, b) => a.name.localeCompare(b.name));
        const out = [];
        if (rec.length) out.push({ label: "Jump back in", items: rec });
        if (rest.length) out.push({ label: rec.length ? "All servers" : "Servers", items: rest });
        return out;
    }, [profiles, query, recent]);

    const lastUsed = (p) => formatAgo(recent[p.id] || p.last_connected);

    /* ── header per view ── */
    let title = "Servers";
    let sub = `${profiles.length} profile${profiles.length === 1 ? "" : "s"}`;
    let back = null;
    if (view === "gateways") {
        title = showGwEditor ? "Edit gateway" : "Gateways";
        sub = showGwEditor ? ctx.editingGateway.name : "Bring a tunnel up first to reach servers on private networks.";
        if (showGwEditor) back = () => ctx.setEditingGateway(null);
    } else if (view === "quick") {
        title = "Quick connect";
        sub = "Connect once without saving a profile.";
        back = () => ctx.goTab("profiles");
    } else if (view === "edit") {
        title = ctx.formData.id ? "Edit profile" : "New profile";
        sub = "Saved to your local profile store. Secrets go to the OS keyring.";
        back = ctx.cancelEdit;
    }

    const card = (p, i) => {
        const route = routeOf(p, gateways);
        const tags = visibleTags(p).slice(0, 2);
        const ago = lastUsed(p);
        return (
            <div key={p.id} className="ws-card" style={{ "--pc": p.color || "#3b82f6", "--i": i }} {...clickable(() => ctx.connect(p))}>
                <div className="ws-card-top">
                    <div className="ws-avatar"><OsIcon os={p.remote_os} name={p.name} size={20} /></div>
                    <div className="ws-card-actions">
                        <button className="ld-icon-btn" title="Edit" onClick={(e) => ctx.edit(e, p)}><Pencil size={13} /></button>
                        <button className="ld-icon-btn danger" title="Delete" onClick={(e) => ctx.remove(e, p.id)}><Trash2 size={13} /></button>
                    </div>
                </div>
                <div className="ws-card-name" title={p.name}>{p.name}</div>
                <div className="ws-card-host">{p.ip}<span>:{p.port || 22}</span></div>
                <div className="ws-chips">
                    <span className="ws-chip"><User size={11} />{p.user}</span>
                    {route.kind !== "direct" && (
                        <span className={`ws-chip ws-chip--route ${route.via?.isActive ? "live" : ""}`}>
                            {route.kind === "wg" ? <ShieldCheck size={11} /> : <Route size={11} />}{route.label}
                        </span>
                    )}
                    {tags.map(t => <span key={t} className="ws-chip">{t}</span>)}
                </div>
                <div className="ws-card-foot">
                    <span className="ws-ago">{ago ? <><Clock size={11} />{ago}</> : "Not opened yet"}</span>
                    <span className="ws-go">Connect <ArrowUpRight size={13} /></span>
                </div>
            </div>
        );
    };

    const row = (p, i) => {
        const route = routeOf(p, gateways);
        const ago = lastUsed(p);
        return (
            <div key={p.id} className="ws-trow" style={{ "--pc": p.color || "#3b82f6", "--i": i }} {...clickable(() => ctx.connect(p))}>
                <div className="ws-tcell ws-tcell--name">
                    <div className="ws-avatar ws-avatar--sm"><OsIcon os={p.remote_os} name={p.name} size={14} /></div>
                    <span title={p.name}>{p.name}</span>
                </div>
                <div className="ws-tcell ws-mono">{p.ip}<span className="ws-dim">:{p.port || 22}</span></div>
                <div className="ws-tcell ws-mono">{p.user}</div>
                <div className="ws-tcell">
                    <span className={`ws-chip ${route.kind !== "direct" ? "ws-chip--route" : ""} ${route.via?.isActive ? "live" : ""}`}>{route.label}</span>
                </div>
                <div className="ws-tcell ws-dim">{ago || "Not opened yet"}</div>
                <div className="ws-tcell ws-tcell--end">
                    <span className="ws-row-actions">
                        <button className="ld-icon-btn" title="Edit" onClick={(e) => ctx.edit(e, p)}><Pencil size={13} /></button>
                        <button className="ld-icon-btn danger" title="Delete" onClick={(e) => ctx.remove(e, p.id)}><Trash2 size={13} /></button>
                    </span>
                    <ArrowUpRight size={15} className="ws-row-go" />
                </div>
            </div>
        );
    };

    let content;
    if (view === "edit" || view === "quick") {
        content = <div className="ws-formcard">{ctx.renderForm()}</div>;
    } else if (showGwEditor) {
        content = <div className="ws-formcard">{ctx.renderGatewayEditor()}</div>;
    } else if (view === "gateways") {
        content = (
            <>
                <div className="ws-topo">
                    <div className="ws-topo-node">
                        <span className="ws-topo-icon"><Laptop size={18} /></span>
                        <b>This machine</b>
                    </div>
                    <span className={`ws-topo-wire ${liveCount ? "live" : ""}`} />
                    <div className="ws-topo-gws">
                        {gateways.length === 0 && <span className="ws-topo-none">No gateways</span>}
                        {gateways.slice(0, 3).map(g => (
                            <span key={g.p.id} className={`ws-topo-gw ${g.isActive ? "live" : ""}`}>
                                <Waypoints size={12} />{g.p.name}
                            </span>
                        ))}
                        {gateways.length > 3 && <span className="ws-topo-none">+{gateways.length - 3} more</span>}
                    </div>
                    <span className={`ws-topo-wire ${liveCount ? "live" : ""}`} />
                    <div className="ws-topo-node">
                        <span className="ws-topo-icon"><Server size={18} /></span>
                        <b>{profiles.length} servers</b>
                    </div>
                </div>

                <div className="ws-gw-list">
                    {gateways.map(g => (
                        <div key={g.p.id} className={`ws-gcard ${g.isActive ? "live" : ""} ${g.isErrored ? "err" : ""}`}>
                            <div className="ws-gcard-icon"><Waypoints size={18} /></div>
                            <div className="ws-gcard-main">
                                <div className="ws-gcard-name">
                                    {g.p.name}
                                    <span className={`ws-status ${g.isErrored ? "err" : g.isActive ? "on" : ""}`}>{g.statusLabel}</span>
                                </div>
                                <div className="ws-gcard-detail">{g.detail}</div>
                                <div className="ws-chips">
                                    <span className="ws-chip">{g.isWg ? "WireGuard" : "SSH tunnel"}</span>
                                    {g.forwards > 0 && <span className="ws-chip">{g.forwards} forward{g.forwards === 1 ? "" : "s"}</span>}
                                </div>
                            </div>
                            <GatewayActions ctx={ctx} row={g} />
                        </div>
                    ))}
                    {manualTunnels.map(t => (
                        <div key={t.id} className="ws-gcard live">
                            <div className="ws-gcard-icon"><Route size={18} /></div>
                            <div className="ws-gcard-main">
                                <div className="ws-gcard-name">{tunnelLabel(t)}<span className="ws-status on">Manual</span></div>
                                <div className="ws-gcard-detail">{tunnelDetail(t)}</div>
                            </div>
                            <ManualTunnelStop ctx={ctx} tunnel={t} />
                        </div>
                    ))}
                    {gateways.length === 0 && manualTunnels.length === 0 && (
                        <div className="ws-empty">
                            <Waypoints size={34} strokeWidth={1.2} />
                            <b>No gateways yet</b>
                            <span>Import a WireGuard .conf to bring up a tunnel, or forward a single port manually.</span>
                        </div>
                    )}
                </div>
            </>
        );
    } else if (profiles.length === 0) {
        content = (
            <div className="ws-empty">
                <Server size={34} strokeWidth={1.2} />
                <b>No servers yet</b>
                <span>Create a profile, or import the hosts from your ~/.ssh/config.</span>
                <div className="ws-empty-actions">
                    <button className="ws-btn ws-btn--primary" onClick={ctx.startNewProfile}><Plus size={14} /> New profile</button>
                    <button className="ws-btn" onClick={ctx.openImport}><Download size={14} /> Import</button>
                </div>
            </div>
        );
    } else if (sections.every(s => s.items.length === 0)) {
        content = (
            <div className="ws-empty">
                <Search size={34} strokeWidth={1.2} />
                <b>Nothing matches &ldquo;{query}&rdquo;</b>
                <span>Try a name, host, user or tag.</span>
            </div>
        );
    } else {
        let n = 0;
        content = sections.map(sec => (
            <section key={sec.label} className="ws-section">
                <h2 className="ws-section-title">{sec.label}<span>{sec.items.length}</span></h2>
                {viewMode === "grid" ? (
                    <div className="ws-grid">{sec.items.map(p => card(p, n++))}</div>
                ) : (
                    <div className="ws-table">
                        <div className="ws-thead">
                            <span>Server</span><span>Host</span><span>User</span><span>Route</span><span>Last opened</span><span />
                        </div>
                        {sec.items.map(p => row(p, n++))}
                    </div>
                )}
            </section>
        ));
    }

    const isServers = view === "profiles";
    const isGateways = view === "gateways" && !showGwEditor;

    return (
        <div className={`ws-root${ctx.isEntering ? " ws-entering" : ""}`}>
            <Titlebar />
            <aside className="ws-side">
                <div className="ws-side-brand" data-tauri-drag-region><Brand size={34} /></div>
                <nav className="ws-nav">
                    <button className={`ws-nav-item ${view === "profiles" || view === "edit" ? "active" : ""}`} onClick={() => ctx.goTab("profiles")}>
                        <Server size={16} /> Servers <span className="ws-nav-count">{profiles.length}</span>
                    </button>
                    <button className={`ws-nav-item ${view === "gateways" ? "active" : ""}`} onClick={() => ctx.goTab("gateways")}>
                        <Waypoints size={16} /> Gateways <span className="ws-nav-count">{gateways.length}</span>
                        {liveCount > 0 && <span className="ws-nav-live" />}
                    </button>
                    <button className={`ws-nav-item ${view === "quick" ? "active" : ""}`} onClick={() => ctx.goTab("quick")}>
                        <Zap size={16} /> Quick connect
                    </button>
                </nav>
                <div className="ws-side-spacer" />
                <NetworkCard ctx={ctx} />
                <div className="ws-side-actions">
                    <button className="ws-btn ws-btn--primary ws-btn--block" onClick={ctx.startNewProfile}><Plus size={15} /> New profile</button>
                    <button className="ws-btn ws-btn--block" onClick={ctx.openImport}><Download size={14} /> Import ssh config</button>
                </div>
            </aside>

            <section className="ws-main">
                <header className="ws-head" data-tauri-drag-region>
                    <div className="ws-head-title">
                        {back && <button className="ws-back" onClick={back} aria-label="Back"><ArrowLeft size={16} /></button>}
                        <div>
                            <h1>{title}</h1>
                            <p>{sub}</p>
                        </div>
                    </div>
                    <div className="ws-head-tools">
                        {isServers && profiles.length > 0 && (
                            <>
                                <label className="ws-search">
                                    <Search size={14} />
                                    <input value={query} onChange={(e) => setQuery(e.target.value)} placeholder="Search servers" spellCheck={false} aria-label="Search servers" />
                                    {query && <button onClick={() => setQuery("")} aria-label="Clear search"><X size={12} /></button>}
                                </label>
                                <div className="ws-seg">
                                    <button className={viewMode === "list" ? "active" : ""} onClick={() => setView("list")} title="List view"><LayoutList size={14} /></button>
                                    <button className={viewMode === "grid" ? "active" : ""} onClick={() => setView("grid")} title="Grid view"><LayoutGrid size={14} /></button>
                                </div>
                            </>
                        )}
                        {isGateways && (
                            <>
                                <button className="ws-btn" onClick={() => ctx.goTab("quick")}><Plus size={14} /> Manual tunnel</button>
                                <button className="ws-btn ws-btn--primary" onClick={ctx.importGateway}><Download size={14} /> Start from .conf</button>
                            </>
                        )}
                    </div>
                </header>
                {error && <div className="error-text ws-error">{error}</div>}
                <div className={`ws-content ${view === "edit" || view === "quick" || showGwEditor ? "ws-content--form" : ""}`}>
                    {content}
                </div>
            </section>
        </div>
    );
}
