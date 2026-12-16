import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
    ServerCog, RefreshCw, Search, X, Play, Square, RotateCcw, Pause, ScrollText,
    AlertCircle, Radio, Info,
} from "lucide-react";
import { MAIN_SESSION_ID } from "../../utils/terminal";
import { formatRemoteError } from "../../utils/errors";
import { usePolling } from "../../hooks/usePolling";
import { useLogStream } from "../../hooks/useLogStream";
import "./ServiceManager.css";

// One panel for systemd, launchd and Windows services. Which one the host runs
// is detected by the backend, and everything else - the commands, validating
// the service name, parsing the output - lives in `os_support::services`.
// Actions run as root through the sudo gate, which asks before each one.

const call = (command, args = {}) => invoke(command, { sessionId: MAIN_SESSION_ID, ...args });

const INIT_LABEL = { systemd: "systemd", launchd: "launchd", windows: "Windows services" };
const ACTION_WORD = { start: "Starting", stop: "Stopping", restart: "Restarting", enable: "Enabling", disable: "Disabling" };
const FILTERS = [
    { id: "all", label: "All" },
    { id: "running", label: "Running" },
    { id: "failed", label: "Failed" },
    { id: "stopped", label: "Stopped" },
];
const MAX_LOG_LINES = 2000;

/** The user declined the sudo confirmation: not an error worth showing. */
const isCancelled = (err) => String(err?.message ?? err).includes("SUDO_CANCELLED");

function stateClass(state) {
    if (state === "active") return "ok";
    if (state === "failed") return "bad";
    if (state === "activating" || state === "deactivating" || state === "reloading") return "busy";
    return "idle";
}

const matchesFilter = (s, filter) =>
    filter === "all" ||
    (filter === "running" && s.state === "active") ||
    (filter === "failed" && s.state === "failed") ||
    (filter === "stopped" && s.state === "inactive");

// ─── Details + logs of the selected service ──────────────────────────────────

function ServiceDetail({ init, service, active, refreshKey, onClose }) {
    const name = service.name;
    const [fields, setFields] = useState([]);
    const [lines, setLines] = useState([]);
    const [loadingLogs, setLoadingLogs] = useState(false);
    const [logError, setLogError] = useState(null);
    const [grep, setGrep] = useState("");
    const logRef = useRef(null);
    const pinnedRef = useRef(true);

    const canFollow = init !== "windows";
    const appendLines = useCallback((more) => {
        setLines((prev) => {
            const next = prev.concat(more);
            return next.length > MAX_LOG_LINES ? next.slice(-MAX_LOG_LINES) : next;
        });
    }, []);
    const stream = useLogStream(canFollow ? `__unit__:${name}` : null, appendLines, active);

    const loadLogs = useCallback(async () => {
        setLoadingLogs(true);
        setLogError(null);
        try {
            const out = await call("service_logs", { init, name, lines: 300 });
            setLines(out.split(/\r?\n/).filter((l) => l.trim().length > 0));
        } catch (err) {
            setLogError(formatRemoteError(err, `Reading the log of ${name}`));
        } finally {
            setLoadingLogs(false);
        }
    }, [init, name]);

    useEffect(() => {
        let stale = false;
        call("service_detail", { init, name })
            .then((f) => { if (!stale) setFields(f); })
            .catch(() => { if (!stale) setFields([]); });
        return () => { stale = true; };
    }, [init, name, refreshKey]);

    useEffect(() => {
        pinnedRef.current = true;
        setLines([]);
        loadLogs();
    }, [loadLogs]);

    // Stay at the bottom while new lines arrive, unless the user scrolled up.
    useEffect(() => {
        const el = logRef.current;
        if (el && pinnedRef.current) el.scrollTop = el.scrollHeight;
    }, [lines]);
    const onScroll = () => {
        const el = logRef.current;
        if (el) pinnedRef.current = el.scrollHeight - el.scrollTop - el.clientHeight < 40;
    };

    const shown = grep ? lines.filter((l) => l.toLowerCase().includes(grep.toLowerCase())) : lines;
    const logSource = init === "systemd" ? `journalctl -u ${name}` : init === "launchd" ? "unified log" : "event log";

    return (
        <div className="sv-detail">
            <div className="sv-detail-info">
                <div className="sv-detail-head">
                    <span className={`sv-dot ${stateClass(service.state)}`} />
                    <span className="sv-detail-name" title={name}>{name}</span>
                    <button className="sv-icon-btn" onClick={onClose} title="Close details"><X size={14} /></button>
                </div>
                {service.description && <div className="sv-detail-desc">{service.description}</div>}
                <dl className="sv-fields">
                    {fields.filter((f) => !(f.label === "Description" && f.value === service.description)).map((f) => (
                        <div key={f.label} className="sv-field">
                            <dt>{f.label}</dt>
                            <dd title={f.value}>{f.value}</dd>
                        </div>
                    ))}
                </dl>
            </div>
            <div className="sv-logs">
                <div className="sv-logs-bar">
                    <ScrollText size={13} />
                    <span className="sv-logs-title">{logSource}</span>
                    <div className="sv-logs-grep">
                        <Search size={12} />
                        <input placeholder="Filter log lines" value={grep} onChange={(e) => setGrep(e.target.value)} />
                    </div>
                    {canFollow && (
                        <button
                            className={`sv-btn small ${stream.streaming ? "live" : ""}`}
                            onClick={stream.toggle}
                            title={stream.streaming ? "Stop following" : "Follow new log lines as they arrive"}
                        >
                            {stream.streaming ? <Pause size={12} /> : <Radio size={12} />}
                            <span>{stream.streaming ? "Following" : "Follow"}</span>
                        </button>
                    )}
                    <button className="sv-btn small" onClick={loadLogs} disabled={loadingLogs} title="Reload the last 300 lines">
                        <RefreshCw size={12} className={loadingLogs ? "spin" : ""} />
                    </button>
                </div>
                {(logError || stream.error) && <div className="sv-logs-error">{logError || stream.error}</div>}
                <div className="sv-logs-body" ref={logRef} onScroll={onScroll}>
                    {shown.map((line, i) => (
                        <div key={i} className="sv-log-line">{line}</div>
                    ))}
                    {shown.length === 0 && !loadingLogs && (
                        <div className="sv-log-empty">{grep ? "No lines match the filter" : "No log entries"}</div>
                    )}
                </div>
            </div>
        </div>
    );
}

// ─── Panel ───────────────────────────────────────────────────────────────────

export default function ServiceManager({ active = true }) {
    const [info, setInfo] = useState(null);
    const [services, setServices] = useState([]);
    const [loading, setLoading] = useState(false);
    const [error, setError] = useState(null);
    const [search, setSearch] = useState("");
    const [filter, setFilter] = useState("all");
    const [autoRefresh, setAutoRefresh] = useState(false);
    const [pending, setPending] = useState(null); // `${name}:${action}`
    const [selected, setSelected] = useState(null);
    const [refreshKey, setRefreshKey] = useState(0);
    const init = info?.init ?? null;

    const loadServices = useCallback(async (initSys) => {
        if (!initSys) return;
        setLoading(true);
        try {
            setServices(await call("services_list", { init: initSys }));
            setError(null);
        } catch (err) {
            if (!isCancelled(err)) setError(formatRemoteError(err, "Listing services"));
        } finally {
            setLoading(false);
        }
    }, []);

    const detect = useCallback(async () => {
        setLoading(true);
        setError(null);
        try {
            const found = await call("services_detect");
            setInfo(found);
            if (found.init) await loadServices(found.init);
        } catch (err) {
            setError(formatRemoteError(err, "Detecting the service manager"));
        } finally {
            setLoading(false);
        }
    }, [loadServices]);

    useEffect(() => {
        detect();
    }, [detect]);

    usePolling(() => loadServices(init), 10000, active && autoRefresh && !!init);

    const runAction = async (svc, action) => {
        setPending(`${svc.name}:${action}`);
        setError(null);
        try {
            await call("service_action", { init, name: svc.name, action });
        } catch (err) {
            if (!isCancelled(err)) setError(formatRemoteError(err, `${ACTION_WORD[action]} ${svc.name}`));
        } finally {
            setPending(null);
            await loadServices(init);
            setRefreshKey((k) => k + 1);
        }
    };

    const counts = useMemo(() => {
        const c = { all: services.length, running: 0, failed: 0, stopped: 0 };
        for (const s of services) {
            if (s.state === "active") c.running += 1;
            else if (s.state === "failed") c.failed += 1;
            else if (s.state === "inactive") c.stopped += 1;
        }
        return c;
    }, [services]);

    const visible = useMemo(() => {
        const q = search.trim().toLowerCase();
        return services.filter((s) =>
            matchesFilter(s, filter) &&
            (!q || s.name.toLowerCase().includes(q) || s.description.toLowerCase().includes(q))
        );
    }, [services, filter, search]);

    const selectedService = services.find((s) => s.name === selected) || null;
    // systemd's listing carries no PIDs (the details pane has the main PID);
    // launchd's and Windows' do.
    const showPid = services.some((s) => s.pid != null);
    const busy = (name) => pending?.startsWith(`${name}:`);

    if (info && !info.init) {
        return (
            <div className="sv-container">
                <div className="sv-empty-state">
                    <ServerCog size={40} />
                    <h3>No services to manage</h3>
                    <p>{info.reason}</p>
                    <button className="sv-btn" onClick={detect} disabled={loading}>
                        <RefreshCw size={14} className={loading ? "spin" : ""} /> Check again
                    </button>
                </div>
            </div>
        );
    }

    return (
        <div className="sv-container">
            <div className="sv-header">
                <div className="sv-title-row">
                    <ServerCog size={20} className="sv-title-icon" />
                    <h2 className="sv-title">Service Manager</h2>
                    {init && <span className="sv-init">{INIT_LABEL[init]}</span>}
                    <span className="sv-count">{visible.length} of {services.length} services</span>
                </div>
                <div className="sv-toolbar">
                    <div className="sv-search">
                        <Search size={14} />
                        <input placeholder="Filter by name or description..." value={search} onChange={(e) => setSearch(e.target.value)} />
                        {search && <button className="sv-clear" onClick={() => setSearch("")}><X size={12} /></button>}
                    </div>
                    <div className="sv-filters">
                        {FILTERS.map((f) => (
                            <button
                                key={f.id}
                                className={`sv-filter ${filter === f.id ? "active" : ""} ${f.id}`}
                                onClick={() => setFilter(f.id)}
                            >
                                {f.label}
                                <span className="sv-filter-count">{counts[f.id]}</span>
                            </button>
                        ))}
                    </div>
                    <button
                        className={`sv-btn ${autoRefresh ? "active" : ""}`}
                        onClick={() => setAutoRefresh(!autoRefresh)}
                        title={autoRefresh ? "Pause auto-refresh" : "Refresh every 10s while this view is open"}
                    >
                        {autoRefresh ? <Pause size={14} /> : <Play size={14} />}
                        <span>{autoRefresh ? "Pause" : "Auto"}</span>
                    </button>
                    <button className="sv-btn" onClick={() => loadServices(init)} disabled={loading || !init}>
                        <RefreshCw size={14} className={loading ? "spin" : ""} />
                        <span>Refresh</span>
                    </button>
                </div>
            </div>

            {error && (
                <div className="sv-error">
                    <AlertCircle size={14} />
                    <span>{error}</span>
                    <button className="sv-clear" onClick={() => setError(null)}><X size={12} /></button>
                </div>
            )}

            <div className={`sv-body ${selectedService ? "with-detail" : ""}`}>
                <div className="sv-table-wrap">
                    <table className="sv-table">
                        <thead>
                            <tr>
                                <th>Service</th>
                                <th className="sv-col-state">State</th>
                                <th className="sv-col-boot">On boot</th>
                                {showPid && <th className="sv-col-pid">PID</th>}
                                <th className="sv-col-actions">Actions</th>
                            </tr>
                        </thead>
                        <tbody>
                            {visible.map((s) => {
                                const isBusy = busy(s.name);
                                const running = s.state === "active" || s.state === "reloading";
                                return (
                                    <tr
                                        key={s.name}
                                        className={`${selected === s.name ? "selected" : ""} ${s.state === "failed" ? "failed" : ""}`}
                                        onClick={() => setSelected(selected === s.name ? null : s.name)}
                                    >
                                        <td className="sv-name-cell">
                                            <div className="sv-name" title={s.name}>{s.name}</div>
                                            {s.description && <div className="sv-desc" title={s.description}>{s.description}</div>}
                                        </td>
                                        <td>
                                            <span className={`sv-state ${stateClass(s.state)}`}>
                                                <span className={`sv-dot ${stateClass(s.state)}`} />
                                                {s.state}
                                                {s.sub && s.sub !== s.state && <span className="sv-sub">{s.sub}</span>}
                                            </span>
                                        </td>
                                        <td onClick={(e) => e.stopPropagation()}>
                                            {s.boot_toggle ? (
                                                <button
                                                    className={`sv-switch ${s.on_boot ? "on" : ""}`}
                                                    disabled={isBusy}
                                                    onClick={() => runAction(s, s.on_boot ? "disable" : "enable")}
                                                    title={s.on_boot ? `Starts on boot (${s.boot}). Click to stop that.` : `Does not start on boot (${s.boot}). Click to enable.`}
                                                >
                                                    <span className="sv-switch-knob" />
                                                </button>
                                            ) : (
                                                <span className="sv-boot-word" title="Enable/disable does not apply to this service">{s.boot || "-"}</span>
                                            )}
                                        </td>
                                        {showPid && <td className="sv-mono">{s.pid ?? "-"}</td>}
                                        <td onClick={(e) => e.stopPropagation()}>
                                            <div className="sv-actions">
                                                <button
                                                    className="sv-icon-btn start"
                                                    title={s.boot === "masked" ? "Masked: cannot be started" : "Start"}
                                                    disabled={isBusy || running || s.boot === "masked"}
                                                    onClick={() => runAction(s, "start")}
                                                >
                                                    {pending === `${s.name}:start` ? <RefreshCw size={14} className="spin" /> : <Play size={14} />}
                                                </button>
                                                <button className="sv-icon-btn danger" title="Stop" disabled={isBusy || !running} onClick={() => runAction(s, "stop")}>
                                                    {pending === `${s.name}:stop` ? <RefreshCw size={14} className="spin" /> : <Square size={14} />}
                                                </button>
                                                <button className="sv-icon-btn" title="Restart" disabled={isBusy || s.boot === "masked"} onClick={() => runAction(s, "restart")}>
                                                    <RotateCcw size={14} className={pending === `${s.name}:restart` ? "spin" : ""} />
                                                </button>
                                                <button
                                                    className={`sv-icon-btn ${selected === s.name ? "on" : ""}`}
                                                    title="Details and logs"
                                                    onClick={() => setSelected(selected === s.name ? null : s.name)}
                                                >
                                                    <Info size={14} />
                                                </button>
                                            </div>
                                        </td>
                                    </tr>
                                );
                            })}
                        </tbody>
                    </table>
                    {visible.length === 0 && !loading && (
                        <div className="sv-empty">{services.length ? "No services match" : "No services found"}</div>
                    )}
                    {visible.length === 0 && loading && (
                        <div className="sv-empty"><RefreshCw size={18} className="spin" /></div>
                    )}
                </div>

                {selectedService && (
                    <ServiceDetail
                        key={selectedService.name}
                        init={init}
                        service={selectedService}
                        active={active}
                        refreshKey={refreshKey}
                        onClose={() => setSelected(null)}
                    />
                )}
            </div>
        </div>
    );
}
