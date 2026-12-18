import { useCallback, useEffect, useMemo, useState } from "react";
import { Rocket, RefreshCw, Search, Plus, Users, X, AlertCircle, Info } from "lucide-react";
import { usePolling } from "../../hooks/usePolling";
import { call, describe, domainUrl, formatUptime, isCancelled, SUPERVISOR } from "./api";
import AppDetail from "./AppDetail";
import DeployWizard from "./DeployWizard";
import "./Deployments.css";

// MERN apps on the connected server: the ones already there and the ones
// deployed from here. Finding, controlling and deploying all live in the
// backend (`os_support::deploy`); PM2 runs the Node processes and nginx serves
// the built front ends.

const STACK = [["mongo", "M", "MongoDB"], ["express", "E", "Express or another Node server"], ["react", "R", "React"]];

function AppCard({ app, selected, onSelect }) {
    const uptime = Math.max(...app.procs.map((p) => p.uptime_secs ?? -1), -1);
    const port = app.procs.flatMap((p) => p.ports)[0];
    const supervisors = [...new Set(app.procs.map((p) => SUPERVISOR[p.supervisor]))];
    return (
        <button className={`dp-card ${selected ? "selected" : ""}`} onClick={onSelect}>
            <div className="dp-row">
                <span className={`dp-dot ${app.status}`} />
                <span className="dp-card-name">{app.name}</span>
                <span className="dp-stack">
                    {STACK.map(([key, letter, title]) => (
                        <i key={key} className={app[key] ? "on" : ""} title={app[key] ? title : `No ${title}`}>{letter}</i>
                    ))}
                </span>
            </div>
            <div className="dp-card-line mono">
                {app.domains[0] ? domainUrl(app.domains[0]) : port ? `port ${port}` : app.root}
            </div>
            <div className="dp-card-line">
                {app.managed && <span className="dp-tag accent">Servera</span>}
                {supervisors.map((s) => <span key={s} className="dp-tag">{s}</span>)}
                <span className="dp-muted">{app.status === "idle" ? "not running" : app.status}</span>
                {uptime >= 0 && <span className="dp-muted">up {formatUptime(uptime)}</span>}
            </div>
        </button>
    );
}

export default function Deployments({ active = true, onOpenPort }) {
    const [scan, setScan] = useState(null);
    const [loading, setLoading] = useState(false);
    const [error, setError] = useState(null);
    const [search, setSearch] = useState("");
    const [allUsers, setAllUsers] = useState(false);
    const [autoRefresh, setAutoRefresh] = useState(false);
    const [selected, setSelected] = useState(null);
    const [wizard, setWizard] = useState(null); // { editing: name | null }

    const load = useCallback(async () => {
        setLoading(true);
        try {
            setScan(await call("apps_scan", { allUsers }));
            setError(null);
        } catch (err) {
            if (!isCancelled(err)) setError(describe(err, "Looking for apps"));
        } finally {
            setLoading(false);
        }
    }, [allUsers]);

    useEffect(() => {
        load();
    }, [load]);

    usePolling(load, 15000, active && autoRefresh && !wizard);

    const apps = useMemo(() => {
        const q = search.trim().toLowerCase();
        return (scan?.apps ?? []).filter((a) =>
            !q || a.name.toLowerCase().includes(q) || a.root.toLowerCase().includes(q) || a.domains.some((d) => d.name.includes(q)));
    }, [scan, search]);
    const current = scan?.apps.find((a) => a.key === selected) ?? null;

    return (
        <div className="dp-container">
            <div className="dp-header">
                <div className="dp-row">
                    <Rocket size={20} className="dp-title-icon" />
                    <h2>Deployments</h2>
                    {scan && <span className="dp-count">{scan.apps.length} apps</span>}
                    <span className="dp-spacer" />
                    <div className="dp-search">
                        <Search size={14} />
                        <input placeholder="Filter apps" value={search} onChange={(e) => setSearch(e.target.value)} />
                    </div>
                    <button className={`dp-btn ${allUsers ? "active" : ""}`} onClick={() => setAllUsers(!allUsers)} title="Scan as root: other accounts' PM2 and Docker">
                        <Users size={14} /> All users
                    </button>
                    <button className={`dp-btn ${autoRefresh ? "active" : ""}`} onClick={() => setAutoRefresh(!autoRefresh)} title="Refresh every 15s while this view is open">
                        Auto
                    </button>
                    <button className="dp-btn" onClick={load} disabled={loading}>
                        <RefreshCw size={14} className={loading ? "spin" : ""} /> Scan
                    </button>
                    <button className="dp-btn primary" onClick={() => setWizard({ editing: null })}>
                        <Plus size={14} /> New deployment
                    </button>
                </div>
            </div>

            {error && (
                <div className="dp-error">
                    <AlertCircle size={14} />
                    <span>{error}</span>
                    <button className="dp-icon-btn" onClick={() => setError(null)}><X size={12} /></button>
                </div>
            )}
            {scan?.notes.map((n) => <div key={n} className="dp-note"><Info size={13} /> {n}</div>)}

            {wizard ? (
                <DeployWizard editing={wizard.editing} active={active} onClose={() => { setWizard(null); load(); }} onChanged={load} />
            ) : (
                <div className={`dp-body ${current ? "with-detail" : ""}`}>
                    <div className="dp-list">
                        {apps.map((a) => (
                            <AppCard key={a.key} app={a} selected={a.key === selected} onSelect={() => setSelected(a.key === selected ? null : a.key)} />
                        ))}
                        {!apps.length && (
                            <div className="dp-empty">
                                {loading ? <RefreshCw size={20} className="spin" /> : scan?.apps.length ? "No apps match" : (
                                    <>
                                        <Rocket size={36} />
                                        <p>No Node or React apps were found on this server.</p>
                                        <button className="dp-btn primary" onClick={() => setWizard({ editing: null })}><Plus size={14} /> New deployment</button>
                                    </>
                                )}
                            </div>
                        )}
                    </div>
                    {current && (
                        <AppDetail
                            key={current.key}
                            app={current}
                            active={active}
                            onClose={() => setSelected(null)}
                            onChanged={load}
                            onOpenPort={onOpenPort}
                            onEdit={(name) => setWizard({ editing: name })}
                        />
                    )}
                </div>
            )}
        </div>
    );
}
