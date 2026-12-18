import { useState } from "react";
import { X, Play, Square, RotateCcw, RefreshCw, ExternalLink, GitBranch, PlusCircle, Trash2, Download, TriangleAlert } from "lucide-react";
import Modal from "../Common/Modal";
import { call, controlProc, describe, domainUrl, formatBytes, formatUptime, isCancelled, logPathOf, serviceNames, SUPERVISOR } from "./api";
import EnvEditor from "./EnvEditor";
import DeployPanel from "./DeployPanel";
import LogPane from "./LogPane";

/** A PM2 name made from a folder name. */
const pm2Name = (name) => name.replace(/[^A-Za-z0-9._-]/g, "-").replace(/^-+/, "") || "app";

export default function AppDetail({ app, active, onClose, onChanged, onOpenPort, onEdit }) {
    const [tab, setTab] = useState("overview");
    const [pending, setPending] = useState(null);
    const [error, setError] = useState(null);
    const [logOf, setLogOf] = useState(null);
    const [deleting, setDeleting] = useState(null);

    const loggable = app.procs.filter(logPathOf);
    const logProc = loggable.find((p) => `${p.supervisor}:${p.name}` === logOf) ?? loggable[0];

    const run = async (key, label, action) => {
        setPending(key);
        setError(null);
        try {
            await action();
        } catch (err) {
            if (!isCancelled(err)) setError(describe(err, label));
        } finally {
            setPending(null);
            onChanged();
        }
    };

    const control = (proc, action) =>
        run(`${proc.name}:${action}`, `${action} ${proc.name}`, () => controlProc(app, proc, action));

    const all = (action) => run(`all:${action}`, `${action} ${app.name}`, async () => {
        const names = serviceNames(app);
        if (app.managed && names.length) {
            await call("app_control", { request: { kind: "managed", action, names, app: app.name } });
            return;
        }
        for (const proc of app.procs.filter((p) => p.supervisor !== "process")) await controlProc(app, proc, action);
    });

    const adopt = (proc) => run(`${proc.name}:adopt`, "Moving it under PM2", () => call("app_adopt", {
        dir: proc.cwd,
        name: pm2Name(app.name),
        pid: proc.pid,
        args: proc.entry,
    }));

    const update = () => run("update", "Pull and rebuild", () => call("app_update", {
        root: app.root,
        dirs: app.parts.map((p) => p.dir),
        processes: app.procs.filter((p) => p.supervisor === "pm2" && !p.user).map((p) => p.name),
    }));

    const spinning = (key, icon) => (pending === key ? <RefreshCw size={13} className="spin" /> : icon);
    const controllable = app.procs.some((p) => p.supervisor !== "process");
    const tabs = [
        ["overview", "Overview"],
        ["env", "Environment"],
        ["logs", "Logs"],
        ...(app.managed ? [["deploy", "Deploy"]] : []),
    ];

    return (
        <div className="dp-detail">
            <div className="dp-detail-head">
                <div className="dp-row">
                    <span className={`dp-dot ${app.status}`} />
                    <h3>{app.name}</h3>
                    <span className="dp-muted">{app.status}</span>
                    <span className="dp-spacer" />
                    {controllable && (
                        <>
                            <button className="dp-btn small" disabled={!!pending} onClick={() => all("start")}>{spinning("all:start", <Play size={13} />)} Start</button>
                            <button className="dp-btn small" disabled={!!pending} onClick={() => all("restart")}>{spinning("all:restart", <RotateCcw size={13} />)} Restart</button>
                            <button className="dp-btn small danger" disabled={!!pending} onClick={() => all("stop")}>{spinning("all:stop", <Square size={13} />)} Stop</button>
                        </>
                    )}
                    <button className="dp-icon-btn" onClick={onClose} title="Close"><X size={14} /></button>
                </div>
                <div className="dp-muted mono" title={app.root}>{app.root}</div>
                <div className="dp-tabs">
                    {tabs.map(([id, label]) => (
                        <button key={id} className={tab === id ? "active" : ""} onClick={() => setTab(id)}>{label}</button>
                    ))}
                </div>
            </div>

            {error && <div className="dp-error">{error}</div>}

            <div className="dp-detail-body">
                {tab === "overview" && (
                    <>
                        <section className="dp-section">
                            <h4>Processes</h4>
                            {app.procs.map((p) => (
                                <div key={`${p.supervisor}:${p.user}:${p.name}`} className="dp-proc">
                                    <div className="dp-row">
                                        <span className={`dp-dot ${p.online ? "running" : "stopped"}`} />
                                        <span className="dp-proc-name" title={p.entry}>{p.name}</span>
                                        <span className="dp-tag">{SUPERVISOR[p.supervisor]}{p.user ? ` (${p.user})` : ""}</span>
                                        <span className="dp-muted">{p.status}</span>
                                        <span className="dp-spacer" />
                                        {p.supervisor === "process" ? (
                                            !p.user && (
                                                <button className="dp-btn small" disabled={!!pending} onClick={() => adopt(p)} title="Restart it under PM2 so it can be controlled and survives crashes">
                                                    {spinning(`${p.name}:adopt`, <PlusCircle size={13} />)} Move under PM2
                                                </button>
                                            )
                                        ) : (
                                            <>
                                                <button className="dp-icon-btn start" title="Start" disabled={!!pending || p.online} onClick={() => control(p, "start")}>{spinning(`${p.name}:start`, <Play size={13} />)}</button>
                                                <button className="dp-icon-btn danger" title="Stop" disabled={!!pending || !p.online} onClick={() => control(p, "stop")}>{spinning(`${p.name}:stop`, <Square size={13} />)}</button>
                                                <button className="dp-icon-btn" title="Restart" disabled={!!pending} onClick={() => control(p, "restart")}>{spinning(`${p.name}:restart`, <RotateCcw size={13} />)}</button>
                                                {p.supervisor === "pm2" && !app.managed && (
                                                    <button className="dp-icon-btn danger" title="Remove from PM2" disabled={!!pending} onClick={() => setDeleting(p)}><Trash2 size={13} /></button>
                                                )}
                                            </>
                                        )}
                                    </div>
                                    <div className="dp-stats">
                                        <span>Up {formatUptime(p.uptime_secs)}</span>
                                        {p.restarts !== null && <span>{p.restarts} restarts</span>}
                                        {p.cpu !== null && <span>CPU {p.cpu}%</span>}
                                        {p.memory !== null && <span>{formatBytes(p.memory)}</span>}
                                        {p.ports.map((port) => (
                                            <button key={port} className="dp-link" onClick={() => onOpenPort?.(port)} title="Open through an SSH tunnel">
                                                :{port} <ExternalLink size={10} />
                                            </button>
                                        ))}
                                    </div>
                                </div>
                            ))}
                            {!app.procs.length && (
                                <div className="dp-muted">
                                    {app.parts.every((p) => p.role === "web") ? "A static site: nginx serves the built files." : "Nothing is running this app."}
                                </div>
                            )}
                        </section>

                        {app.domains.length > 0 && (
                            <section className="dp-section">
                                <h4>Domains</h4>
                                {app.domains.map((d) => <div key={d.name} className="mono">{domainUrl(d)}</div>)}
                            </section>
                        )}

                        <section className="dp-section">
                            <h4>Parts</h4>
                            {app.parts.map((p) => (
                                <div key={p.dir || p.name} className="dp-row">
                                    <span>{p.name}</span>
                                    <span className="dp-tag">{p.framework}</span>
                                    <span className="dp-muted mono">{p.dir}</span>
                                </div>
                            ))}
                        </section>

                        {app.git && (
                            <section className="dp-section">
                                <h4><GitBranch size={13} /> Git</h4>
                                <div className="dp-row">
                                    <span className="mono">{app.git.branch} {app.git.sha.slice(0, 7)}</span>
                                    {app.git.dirty && <span className="dp-chip failed">Local changes</span>}
                                    <span className="dp-spacer" />
                                    {!app.managed && (
                                        <button className="dp-btn small" disabled={!!pending || app.git.dirty || !app.git.remote} onClick={update}>
                                            {spinning("update", <Download size={13} />)} Pull and rebuild
                                        </button>
                                    )}
                                </div>
                                <div className="dp-muted mono">{app.git.remote}</div>
                                {app.git.ci && !app.managed && (
                                    <div className="dp-warn">
                                        <TriangleAlert size={14} />
                                        This repository has CI workflows. If one of them deploys here, let it do the updating.
                                    </div>
                                )}
                            </section>
                        )}
                    </>
                )}

                {tab === "env" && <EnvEditor app={app} onChanged={onChanged} onRedeploy={() => setTab("deploy")} />}

                {tab === "logs" && (
                    logProc ? (
                        <div className="dp-logs-tab">
                            <select value={`${logProc.supervisor}:${logProc.name}`} onChange={(e) => setLogOf(e.target.value)}>
                                {loggable.map((p) => (
                                    <option key={`${p.supervisor}:${p.name}`} value={`${p.supervisor}:${p.name}`}>{p.name}</option>
                                ))}
                            </select>
                            <LogPane key={logPathOf(logProc)} path={logPathOf(logProc)} title={logProc.name} active={active} />
                        </div>
                    ) : (
                        <div className="dp-empty">No log to follow: nothing supervises this app.</div>
                    )
                )}

                {tab === "deploy" && app.managed && <DeployPanel app={app} active={active} onChanged={onChanged} onEdit={onEdit} />}
            </div>

            <Modal
                isOpen={!!deleting}
                type="confirm"
                title={`Remove ${deleting?.name} from PM2?`}
                confirmText="Remove"
                onCancel={() => setDeleting(null)}
                onConfirm={() => {
                    const proc = deleting;
                    setDeleting(null);
                    control(proc, "delete");
                }}
            >
                It stops and PM2 forgets it. The files stay.
            </Modal>
        </div>
    );
}
