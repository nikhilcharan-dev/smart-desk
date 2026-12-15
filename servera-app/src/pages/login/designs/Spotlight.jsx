import { useState, useMemo, useRef, useEffect } from "react";
import {
    Search, Server, Waypoints, Zap, Pencil, Trash2, Plus, Download, ArrowLeft, ArrowUp, ArrowDown,
    CornerDownLeft, X, Clock, ChevronRight,
} from "lucide-react";
import {
    Titlebar, Brand, OsIcon, Highlight, GatewayActions, ManualTunnelStop,
} from "./shared";
import { searchProfiles, parseQuickTarget, formatAgo, tunnelLabel, tunnelDetail, visibleTags } from "./helpers";
import "./spotlight.css";

/* Design 1 — Spotlight
   Keyboard-first launcher in the spirit of Raycast / Linear's command bar:
   one search field is the whole interface. Type to filter, arrows to move,
   Enter to connect; type user@host to jump straight into Quick Connect. */

export default function Spotlight({ ctx }) {
    const { profiles, gateways, manualTunnels, tab, isEditing, recent, error } = ctx;
    const [query, setQuery] = useState("");
    const [sel, setSel] = useState(0);
    const inputRef = useRef(null);
    const listRef = useRef(null);

    const showForm = isEditing || tab === "quick";
    const showGwEditor = tab === "gateways" && !isEditing && !!ctx.editingGateway;
    const liveGateways = gateways.filter(g => g.isActive);
    const inServers = tab === "profiles" && !isEditing;
    const inGateways = tab === "gateways" && !isEditing;

    /* ── Server rows (sections + actionable rows) ── */
    const rows = useMemo(() => {
        const out = [];
        let idx = 0;
        const push = (r) => { out.push(r.type === "section" ? r : { ...r, idx: idx++ }); };
        const q = query.trim();
        const matches = searchProfiles(profiles, q);
        const target = parseQuickTarget(q);

        if (target && !matches.some(p => p.ip === target.ip && String(p.port || 22) === target.port)) {
            push({ type: "quick", target });
        }

        if (!q) {
            const lastUsed = (p) => recent[p.id] || p.last_connected || 0;
            const rec = profiles.filter(lastUsed).sort((a, b) => lastUsed(b) - lastUsed(a)).slice(0, 3);
            const recIds = new Set(rec.map(p => p.id));
            const rest = profiles.filter(p => !recIds.has(p.id)).sort((a, b) => a.name.localeCompare(b.name));
            if (rec.length) {
                push({ type: "section", label: "Recent" });
                rec.forEach(p => push({ type: "profile", p, ago: formatAgo(lastUsed(p)) }));
            }
            if (rest.length) {
                push({ type: "section", label: rec.length ? "All servers" : "Servers" });
                rest.forEach(p => push({ type: "profile", p }));
            }
        } else if (matches.length) {
            push({ type: "section", label: matches.length === 1 ? "1 result" : `${matches.length} results` });
            matches.forEach(p => push({ type: "profile", p }));
        }
        return out;
    }, [profiles, query, recent]);

    const actionable = rows.filter(r => r.type !== "section");
    const cur = Math.min(sel, Math.max(actionable.length - 1, 0));

    useEffect(() => {
        listRef.current?.querySelector('[data-sel="true"]')?.scrollIntoView({ block: "nearest" });
    }, [cur, rows]);

    // "/" focuses the search field from anywhere on the screen.
    useEffect(() => {
        const onKey = (e) => {
            if (e.key === "/" && document.activeElement?.tagName !== "INPUT" && document.activeElement?.tagName !== "SELECT") {
                e.preventDefault();
                inputRef.current?.focus();
            }
        };
        window.addEventListener("keydown", onKey);
        return () => window.removeEventListener("keydown", onKey);
    }, []);

    const activate = (row) => {
        if (!row) return;
        if (row.type === "quick") ctx.prefillQuick(row.target);
        else ctx.connect(row.p);
    };

    const onKeyDown = (e) => {
        if (!inServers) return;
        if (e.key === "ArrowDown") { e.preventDefault(); setSel(Math.min(cur + 1, actionable.length - 1)); }
        else if (e.key === "ArrowUp") { e.preventDefault(); setSel(Math.max(cur - 1, 0)); }
        else if (e.key === "Enter") { e.preventDefault(); activate(actionable[cur]); }
        else if (e.key === "Escape" && query) { setQuery(""); setSel(0); }
    };

    const go = (t) => { setQuery(""); setSel(0); ctx.goTab(t); };

    /* ── Gateway rows ── */
    const gq = query.trim().toLowerCase();
    const gwRows = inGateways && gq
        ? gateways.filter(g => g.p.name.toLowerCase().includes(gq) || (g.p.ip || "").toLowerCase().includes(gq))
        : gateways;

    /* ── Sub-panels (form / gateway editor) ── */
    const panelHeader = (title, sub, onBack) => (
        <div className="sp-panel-head">
            <button className="sp-back" onClick={onBack} aria-label="Back">
                <ArrowLeft size={16} />
            </button>
            <div>
                <div className="sp-panel-title">{title}</div>
                <div className="sp-panel-sub">{sub}</div>
            </div>
        </div>
    );

    let body;
    if (showForm) {
        body = (
            <>
                {isEditing
                    ? panelHeader(ctx.formData.id ? "Edit profile" : "New profile", "Saved to your local profile store", ctx.cancelEdit)
                    : panelHeader("Quick connect", "Connect once without saving a profile", () => go("profiles"))}
                <div className="sp-panel-body">{ctx.renderForm()}</div>
            </>
        );
    } else if (showGwEditor) {
        body = (
            <>
                {panelHeader("Edit gateway", ctx.editingGateway.name, () => ctx.setEditingGateway(null))}
                <div className="sp-panel-body">{ctx.renderGatewayEditor()}</div>
            </>
        );
    } else {
        body = (
            <>
                <div className="sp-search">
                    <Search size={18} className="sp-search-icon" />
                    <input
                        ref={inputRef}
                        autoFocus
                        spellCheck={false}
                        value={query}
                        onChange={(e) => { setQuery(e.target.value); setSel(0); }}
                        onKeyDown={onKeyDown}
                        placeholder={inGateways ? "Filter gateways" : "Search servers, or type user@host to connect"}
                        aria-label="Search"
                    />
                    {query
                        ? <button className="sp-clear" onClick={() => { setQuery(""); setSel(0); inputRef.current?.focus(); }} aria-label="Clear search"><X size={14} /></button>
                        : <kbd className="sp-kbd">/</kbd>}
                </div>

                <div className="sp-tabs">
                    <button className={`sp-tab ${inServers ? "active" : ""}`} onClick={() => go("profiles")}>
                        <Server size={13} /> Servers <span className="sp-count">{profiles.length}</span>
                    </button>
                    <button className={`sp-tab ${inGateways ? "active" : ""}`} onClick={() => go("gateways")}>
                        <Waypoints size={13} /> Gateways <span className="sp-count">{gateways.length}</span>
                        {liveGateways.length > 0 && <span className="sp-live-dot" title="A gateway is running" />}
                    </button>
                    <button className="sp-tab" onClick={() => go("quick")}>
                        <Zap size={13} /> Quick connect
                    </button>
                    {liveGateways.length > 0 && !inGateways && (
                        <button className="sp-live-chip" onClick={() => go("gateways")} title="Open gateways">
                            <span className="sp-live-dot" />
                            {liveGateways[0].p.name}
                            <ChevronRight size={12} />
                        </button>
                    )}
                </div>

                <div className="sp-list" ref={listRef}>
                    {inServers && rows.map((r, i) => {
                        if (r.type === "section") return <div key={`s${i}`} className="sp-section">{r.label}</div>;
                        const selected = r.idx === cur;
                        if (r.type === "quick") {
                            return (
                                <div key="quick" className={`sp-row sp-row--quick ${selected ? "sel" : ""}`} data-sel={selected}
                                    onMouseMove={() => setSel(r.idx)} onClick={() => activate(r)}
                                    style={{ "--pc": "#4f7cff" }}>
                                    <div className="sp-avatar"><Zap size={16} /></div>
                                    <div className="sp-row-main">
                                        <div className="sp-row-name">Quick connect to <b>{r.target.user ? `${r.target.user}@` : ""}{r.target.ip}</b></div>
                                        <div className="sp-row-sub">Port {r.target.port}. Opens the connect form with this target filled in.</div>
                                    </div>
                                    <div className="sp-enter"><span>Open</span><CornerDownLeft size={13} /></div>
                                </div>
                            );
                        }
                        const p = r.p;
                        const tags = visibleTags(p).slice(0, 2);
                        return (
                            <div key={p.id} className={`sp-row ${selected ? "sel" : ""}`} data-sel={selected}
                                onMouseMove={() => setSel(r.idx)} onClick={() => activate(r)}
                                style={{ "--pc": p.color || "#3b82f6", "--i": r.idx }}>
                                <div className="sp-avatar"><OsIcon os={p.remote_os} name={p.name} size={16} /></div>
                                <div className="sp-row-main">
                                    <div className="sp-row-name"><Highlight text={p.name} query={query} /></div>
                                    <div className="sp-row-sub">
                                        {p.user}@<Highlight text={p.ip} query={query} /><span className="sp-port">:{p.port || 22}</span>
                                    </div>
                                </div>
                                {r.ago && <span className="sp-ago"><Clock size={11} />{r.ago}</span>}
                                {tags.map(t => <span key={t} className="sp-tag">{t}</span>)}
                                <div className="sp-row-actions">
                                    <button className="ld-icon-btn" title="Edit" onClick={(e) => ctx.edit(e, p)}><Pencil size={13} /></button>
                                    <button className="ld-icon-btn danger" title="Delete" onClick={(e) => ctx.remove(e, p.id)}><Trash2 size={13} /></button>
                                </div>
                                <div className="sp-enter"><span>Connect</span><CornerDownLeft size={13} /></div>
                            </div>
                        );
                    })}

                    {inServers && actionable.length === 0 && (
                        <div className="sp-empty">
                            <Server size={30} strokeWidth={1.2} />
                            {profiles.length === 0 ? (
                                <>
                                    <b>No servers yet</b>
                                    <span>Create a profile or import your ~/.ssh/config to get started.</span>
                                </>
                            ) : (
                                <>
                                    <b>Nothing matches &ldquo;{query}&rdquo;</b>
                                    <span>Try a host, a user, or a tag. Or type user@host to connect directly.</span>
                                </>
                            )}
                        </div>
                    )}

                    {inGateways && (
                        <>
                            <div className="sp-section">Saved gateways</div>
                            {gwRows.map(g => (
                                <div key={g.p.id} className={`sp-row sp-row--gw ${g.isActive ? "live" : ""}`}>
                                    <div className={`sp-gw-dot ${g.isErrored ? "err" : g.isActive ? "on" : ""}`} />
                                    <div className="sp-row-main">
                                        <div className="sp-row-name">
                                            {g.p.name}
                                            <span className={`sp-status ${g.isErrored ? "err" : g.isActive ? "on" : ""}`}>{g.statusLabel}</span>
                                        </div>
                                        <div className="sp-row-sub">{g.detail}</div>
                                    </div>
                                    <GatewayActions ctx={ctx} row={g} />
                                </div>
                            ))}
                            {manualTunnels.length > 0 && <div className="sp-section">Manual tunnels</div>}
                            {manualTunnels.map(t => (
                                <div key={t.id} className="sp-row sp-row--gw live">
                                    <div className="sp-gw-dot on" />
                                    <div className="sp-row-main">
                                        <div className="sp-row-name">{tunnelLabel(t)}<span className="sp-status on">Manual</span></div>
                                        <div className="sp-row-sub">{tunnelDetail(t)}</div>
                                    </div>
                                    <ManualTunnelStop ctx={ctx} tunnel={t} />
                                </div>
                            ))}
                            {gwRows.length === 0 && manualTunnels.length === 0 && (
                                <div className="sp-empty">
                                    <Waypoints size={30} strokeWidth={1.2} />
                                    <b>{gateways.length === 0 ? "No gateways yet" : `No gateway matches “${query}”`}</b>
                                    <span>A gateway is a tunnel you bring up first so private-IP servers become reachable.</span>
                                </div>
                            )}
                        </>
                    )}
                </div>

                {error && <div className="error-text sp-error">{error}</div>}

                <div className="sp-footer">
                    {inServers ? (
                        <div className="sp-hints">
                            <span><ArrowUp size={12} /><ArrowDown size={12} /> Navigate</span>
                            <span><CornerDownLeft size={12} /> Connect</span>
                            <span><kbd>/</kbd> Search</span>
                        </div>
                    ) : (
                        <div className="sp-hints">
                            <span>{liveGateways.length ? `${liveGateways.length} gateway running` : "No gateway running"}</span>
                        </div>
                    )}
                    <div className="sp-footer-actions">
                        {inServers ? (
                            <>
                                <button className="sp-btn" onClick={ctx.openImport}><Download size={14} /> Import</button>
                                <button className="sp-btn sp-btn--primary" onClick={ctx.startNewProfile}><Plus size={14} /> New profile</button>
                            </>
                        ) : (
                            <>
                                <button className="sp-btn" onClick={() => go("quick")}><Plus size={14} /> Manual tunnel</button>
                                <button className="sp-btn sp-btn--primary" onClick={ctx.importGateway}><Download size={14} /> Start from .conf</button>
                            </>
                        )}
                    </div>
                </div>
            </>
        );
    }

    return (
        <div className={`sp-root${ctx.isEntering ? " sp-entering" : ""}`}>
            <Titlebar />
            <div className="sp-bg" aria-hidden="true">
                <span className="sp-blob sp-blob--a" />
                <span className="sp-blob sp-blob--b" />
                <span className="sp-blob sp-blob--c" />
                <span className="sp-grid" />
            </div>

            <div className={`sp-stage${showForm || showGwEditor ? " sp-stage--panel" : ""}`}>
                <header className="sp-hero" data-tauri-drag-region>
                    <Brand size={46} />
                    <p>Agentless. Secure. Visual.</p>
                </header>
                <main className={`sp-palette ${showForm || showGwEditor ? "sp-palette--panel" : ""}`}>
                    {body}
                </main>
            </div>
        </div>
    );
}
