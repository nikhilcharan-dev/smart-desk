import { useState, useEffect, useRef, useCallback, useMemo } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
    Box, Play, Square, RotateCcw, Trash2, RefreshCw, AlertCircle, Download, FileText, Layers, Terminal,
    X, ArrowDown, ArrowUp, Gauge, Pause, Radio, Search, ScanSearch, Eye, EyeOff, Braces, Check,
} from "lucide-react";
import { MAIN_SESSION_ID } from "../../utils/terminal";
import { formatRemoteError } from "../../utils/errors";
import { usePolling } from "../../hooks/usePolling";
import { useLogStream } from "../../hooks/useLogStream";
import "./DockerManager.css";

// Docker commands go down the plain channel WITHOUT a `sudo` prefix: a user in
// the `docker` group needs none, and for everyone else the backend escalates by
// itself once the socket refuses the connection. A hardcoded `sudo docker …`
// broke the first group's hosts and, where sudo wants a password, both.
//
// Anything that takes a container id or compose path back to the host (stats,
// inspect, Compose, log streams) goes through `os_support::docker`, which
// validates and escapes it. Reads pass `readOnly` so the sudo gate never asks
// to confirm them.

const call = (command, args = {}) => invoke(command, { sessionId: MAIN_SESSION_ID, ...args });
const run = (command, readOnly = false) =>
    invoke("exec_ssh_command", { sessionId: MAIN_SESSION_ID, command, readOnly });

const CONTAINER_REF = /^[A-Za-z0-9][A-Za-z0-9_.-]*$/;
const MAX_LOG_LINES = 2000;
const STATS_INTERVAL_MS = 5000;

/** The user declined the sudo confirmation: nothing ran, nothing to report. */
const isCancelled = (err) => String(err?.message ?? err).includes("SUDO_CANCELLED");

const getStatusColor = (state) => {
    if (state === "running") return "var(--accent-success)";
    if (state === "exited") return "var(--text-muted)";
    if (state === "paused") return "var(--accent-warning)";
    if (state === "dead" || state?.includes?.("error")) return "var(--accent-danger)";
    return "var(--accent-primary)";
};

const level = (pct) => (pct > 85 ? "critical" : pct > 60 ? "warn" : "ok");

// ─── Logs (containers and Compose stacks) ────────────────────────────────────

function LogsPanel({ title, load, streamPath, active, onClose }) {
    const [lines, setLines] = useState([]);
    const [loading, setLoading] = useState(false);
    const [error, setError] = useState(null);
    const [grep, setGrep] = useState("");
    const bodyRef = useRef(null);
    const pinnedRef = useRef(true);
    const loadRef = useRef(load);
    useEffect(() => {
        loadRef.current = load;
    });

    const append = useCallback((more) => {
        setLines((prev) => {
            const next = prev.concat(more);
            return next.length > MAX_LOG_LINES ? next.slice(-MAX_LOG_LINES) : next;
        });
    }, []);
    const stream = useLogStream(streamPath, append, active);

    const refresh = useCallback(async () => {
        setLoading(true);
        setError(null);
        try {
            const out = await loadRef.current();
            pinnedRef.current = true;
            setLines(out.split(/\r?\n/).filter((l) => l.trim().length > 0));
        } catch (err) {
            setError(formatRemoteError(err, `Reading logs for ${title}`));
        } finally {
            setLoading(false);
        }
    }, [title]);

    useEffect(() => {
        refresh();
    }, [refresh]);

    useEffect(() => {
        const el = bodyRef.current;
        if (el && pinnedRef.current) el.scrollTop = el.scrollHeight;
    }, [lines]);
    const onScroll = () => {
        const el = bodyRef.current;
        if (el) pinnedRef.current = el.scrollHeight - el.scrollTop - el.clientHeight < 40;
    };

    const shown = grep ? lines.filter((l) => l.toLowerCase().includes(grep.toLowerCase())) : lines;

    return (
        <div className="dm-logs-panel">
            <div className="dm-logs-header">
                <FileText size={14} />
                <span className="dm-logs-title">Logs: {title}</span>
                <div className="dm-logs-grep">
                    <Search size={12} />
                    <input placeholder="Filter lines" value={grep} onChange={(e) => setGrep(e.target.value)} />
                </div>
                {streamPath && (
                    <button
                        className={`dm-chip-btn ${stream.streaming ? "live" : ""}`}
                        onClick={stream.toggle}
                        title={stream.streaming ? "Stop following" : "Follow new lines as they arrive"}
                    >
                        {stream.streaming ? <Pause size={12} /> : <Radio size={12} />}
                        <span>{stream.streaming ? "Following" : "Follow"}</span>
                    </button>
                )}
                <button className="dm-icon-btn" onClick={refresh} disabled={loading} title="Reload recent lines">
                    <RefreshCw size={12} className={loading ? "animate-spin" : ""} />
                </button>
                <button className="dm-icon-btn danger" onClick={onClose} title="Close"><X size={12} /></button>
            </div>
            {(error || stream.error) && <div className="dm-logs-error">{error || stream.error}</div>}
            <div className="dm-logs-body" ref={bodyRef} onScroll={onScroll}>
                {shown.map((line, i) => (
                    <div key={i} className="dm-log-line">{line}</div>
                ))}
                {shown.length === 0 && !loading && (
                    <div className="dm-log-empty">{grep ? "No lines match the filter" : "No log output"}</div>
                )}
            </div>
        </div>
    );
}

// ─── Inspect ─────────────────────────────────────────────────────────────────

const fmtDate = (s) => {
    if (!s || s.startsWith("0001-")) return null;
    const d = new Date(s);
    return Number.isNaN(d.getTime()) ? s : d.toLocaleString();
};

const joinCmd = (v) => (Array.isArray(v) ? v.join(" ") : v || null);

function InspectSection({ title, children }) {
    return (
        <div className="dm-inspect-section">
            <div className="dm-inspect-section-title">{title}</div>
            {children}
        </div>
    );
}

function KV({ k, v }) {
    if (v === null || v === undefined || v === "") return null;
    return (
        <div className="dm-kv">
            <span className="dm-kv-k">{k}</span>
            <span className="dm-kv-v" title={String(v)}>{String(v)}</span>
        </div>
    );
}

function InspectPanel({ container, onClose }) {
    const [data, setData] = useState(null);
    const [error, setError] = useState(null);
    const [showEnv, setShowEnv] = useState(false);
    const [raw, setRaw] = useState(false);

    useEffect(() => {
        let stale = false;
        setData(null);
        setError(null);
        call("docker_inspect", { container: container.id })
            .then((d) => { if (!stale) setData(d); })
            .catch((err) => { if (!stale) setError(formatRemoteError(err, `Inspecting ${container.names}`)); });
        return () => { stale = true; };
    }, [container.id, container.names]);

    const cfg = data?.Config || {};
    const st = data?.State || {};
    const host = data?.HostConfig || {};
    const labels = cfg.Labels || {};
    const ports = Object.entries(data?.NetworkSettings?.Ports || {});
    const networks = Object.entries(data?.NetworkSettings?.Networks || {});
    const mounts = data?.Mounts || [];
    const env = cfg.Env || [];
    const restart = host.RestartPolicy?.Name
        ? `${host.RestartPolicy.Name}${host.RestartPolicy.MaximumRetryCount ? ` (max ${host.RestartPolicy.MaximumRetryCount})` : ""}`
        : null;

    return (
        <div className="dm-side">
            <div className="dm-side-header">
                <ScanSearch size={14} />
                <span className="dm-side-title" title={container.names}>{container.names}</span>
                <button className={`dm-icon-btn ${raw ? "on" : ""}`} onClick={() => setRaw(!raw)} title={raw ? "Show summary" : "Show raw JSON"}>
                    <Braces size={13} />
                </button>
                <button className="dm-icon-btn danger" onClick={onClose} title="Close"><X size={13} /></button>
            </div>
            <div className="dm-side-body">
                {error && <div className="dm-logs-error">{error}</div>}
                {!data && !error && <div className="dm-log-empty"><RefreshCw size={18} className="animate-spin" /></div>}
                {data && raw && <pre className="dm-raw">{JSON.stringify(data, null, 2)}</pre>}
                {data && !raw && (
                    <>
                        <InspectSection title="Overview">
                            <KV k="Image" v={cfg.Image} />
                            <KV k="Status" v={st.Status ? `${st.Status}${st.Status === "exited" ? ` (code ${st.ExitCode})` : ""}` : null} />
                            <KV k="Health" v={st.Health?.Status} />
                            <KV k="Started" v={fmtDate(st.StartedAt)} />
                            <KV k="Created" v={fmtDate(data.Created)} />
                            <KV k="Restart policy" v={restart} />
                            <KV k="Restarts" v={data.RestartCount || null} />
                            <KV k="Entrypoint" v={joinCmd(cfg.Entrypoint)} />
                            <KV k="Command" v={joinCmd(cfg.Cmd)} />
                            <KV k="Working dir" v={cfg.WorkingDir} />
                            <KV k="User" v={cfg.User} />
                            <KV k="Memory limit" v={host.Memory ? `${(host.Memory / 1048576).toFixed(0)} MiB` : null} />
                            <KV k="CPU limit" v={host.NanoCpus ? `${host.NanoCpus / 1e9} CPUs` : null} />
                            <KV k="Compose project" v={labels["com.docker.compose.project"]} />
                            <KV k="Compose service" v={labels["com.docker.compose.service"]} />
                        </InspectSection>

                        {ports.length > 0 && (
                            <InspectSection title="Ports">
                                {ports.map(([p, binds]) => (
                                    <KV key={p} k={p} v={binds?.length ? binds.map((b) => `${b.HostIp || "0.0.0.0"}:${b.HostPort}`).join(", ") : "not published"} />
                                ))}
                            </InspectSection>
                        )}

                        {networks.length > 0 && (
                            <InspectSection title="Networks">
                                {networks.map(([name, n]) => (
                                    <KV key={name} k={name} v={[n.IPAddress, n.Gateway && `gw ${n.Gateway}`].filter(Boolean).join("  ") || "no address"} />
                                ))}
                            </InspectSection>
                        )}

                        {mounts.length > 0 && (
                            <InspectSection title="Mounts">
                                {mounts.map((m, i) => (
                                    <div key={i} className="dm-mount">
                                        <div className="dm-mount-dest">{m.Destination}<span className="dm-mount-tag">{m.Type}{m.RW === false ? ", ro" : ""}</span></div>
                                        <div className="dm-mount-src" title={m.Source}>{m.Name || m.Source}</div>
                                    </div>
                                ))}
                            </InspectSection>
                        )}

                        {env.length > 0 && (
                            <InspectSection
                                title={(
                                    <>
                                        Environment ({env.length})
                                        <button className="dm-link-btn" onClick={() => setShowEnv(!showEnv)}>
                                            {showEnv ? <EyeOff size={12} /> : <Eye size={12} />}
                                            {showEnv ? "Hide values" : "Show values"}
                                        </button>
                                    </>
                                )}
                            >
                                {env.map((e) => {
                                    const i = e.indexOf("=");
                                    const k = i === -1 ? e : e.slice(0, i);
                                    const v = i === -1 ? "" : e.slice(i + 1);
                                    return <KV key={e} k={k} v={showEnv ? v || " " : "••••••"} />;
                                })}
                            </InspectSection>
                        )}
                    </>
                )}
            </div>
        </div>
    );
}

// ─── Stats ───────────────────────────────────────────────────────────────────

function StatBar({ label, pct, text }) {
    return (
        <div className="dm-stat">
            <span className="dm-stat-label">{label}</span>
            <div className="dm-stat-track">
                <div className={`dm-stat-fill ${level(pct)}`} style={{ width: `${Math.min(100, Math.max(0, pct))}%` }} />
            </div>
            <span className="dm-stat-text">{text}</span>
        </div>
    );
}

// ─── Main Component ──────────────────────────────────────────────────────────

export default function DockerManager({ active = true, onOpenTerminal }) {
    const [containers, setContainers] = useState([]);
    const [loading, setLoading] = useState(false);
    const [error, setError] = useState(null);
    const [notice, setNotice] = useState(null);
    const [pendingAction, setPendingAction] = useState(null);
    const [missingDocker, setMissingDocker] = useState(false);
    const [installing, setInstalling] = useState(false);

    // Live stats, keyed by short container id.
    const [statsOn, setStatsOn] = useState(true);
    const [stats, setStats] = useState({});
    const [statsError, setStatsError] = useState(null);

    // Compose state
    const [stacks, setStacks] = useState([]);
    const [stacksLoaded, setStacksLoaded] = useState(false);
    const [composeLoading, setComposeLoading] = useState(false);
    const [composeAction, setComposeAction] = useState(null);

    // Docked panels
    const [logsTarget, setLogsTarget] = useState(null); // { key, title, load, streamPath }
    const [inspectTarget, setInspectTarget] = useState(null); // container

    const [activeTab, setActiveTab] = useState("containers"); // 'containers' | 'compose'

    const flash = (msg) => {
        setNotice(msg);
        setTimeout(() => setNotice((n) => (n === msg ? null : n)), 4000);
    };

    const fetchContainers = useCallback(async () => {
        setLoading(true);
        setError(null);
        try {
            const hasDocker = await run("command -v docker || echo 'missing'", true);
            if (hasDocker.trim() === "missing") {
                setMissingDocker(true);
                return;
            }
            setMissingDocker(false);

            const rawOutput = await run(`docker ps -a --format "{{.ID}}|{{.Names}}|{{.Image}}|{{.State}}|{{.Status}}|{{.Ports}}"`, true);
            const parsed = rawOutput.split("\n")
                .filter((line) => line.includes("|"))
                .map((line) => {
                    const [id, names, image, state, status, ports] = line.trim().split("|");
                    return { id, names, image, state, status, ports: ports || "No ports mapped" };
                });
            setContainers(parsed);
        } catch (err) {
            setError(formatRemoteError(err, "Listing containers"));
        } finally {
            setLoading(false);
        }
    }, []);

    const fetchStacks = useCallback(async () => {
        setComposeLoading(true);
        try {
            setStacks(await call("compose_list"));
        } catch (err) {
            setError(formatRemoteError(err, "Listing Compose stacks"));
        } finally {
            setStacksLoaded(true);
            setComposeLoading(false);
        }
    }, []);

    useEffect(() => {
        fetchContainers();
    }, [fetchContainers]);

    useEffect(() => {
        if (activeTab === "compose" && !stacksLoaded) fetchStacks();
    }, [activeTab, stacksLoaded, fetchStacks]);

    const anyRunning = containers.some((c) => c.state === "running");

    const fetchStats = useCallback(async () => {
        try {
            const list = await call("docker_stats");
            const byId = {};
            for (const s of list) byId[s.id] = s;
            setStats(byId);
            setStatsError(null);
        } catch (err) {
            // Stop rather than fail every few seconds (and ask for sudo again).
            setStatsOn(false);
            setStatsError(formatRemoteError(err, "Reading container stats"));
        }
    }, []);

    usePolling(
        fetchStats,
        STATS_INTERVAL_MS,
        active && statsOn && activeTab === "containers" && !missingDocker && anyRunning,
    );

    const totals = useMemo(() => {
        const list = Object.values(stats);
        return { cpu: list.reduce((a, s) => a + s.cpu, 0), count: list.length };
    }, [stats]);

    const performAction = async (container, action) => {
        setPendingAction(container.id);
        try {
            await run(`docker ${action} ${container.id}`);
            setTimeout(fetchContainers, 800);
        } catch (err) {
            if (!isCancelled(err)) setError(formatRemoteError(err, `${action} of container ${container.names}`));
        } finally {
            setPendingAction(null);
        }
    };

    // A shell in the container, in a terminal pane of its own named after it.
    // The pane is a plain host shell that types the `docker exec`, so leaving
    // the container drops back to the host instead of closing the pane. sudo
    // is used only when the docker socket refuses this user, and then asks
    // for its password in that terminal.
    const openShell = async (c) => {
        if (!CONTAINER_REF.test(c.id)) {
            setError(`Unexpected container id: ${c.id}`);
            return;
        }
        if (!onOpenTerminal) {
            setError("Terminal panes are not available here.");
            return;
        }
        const shell = "if command -v bash >/dev/null 2>&1; then exec bash; else exec sh; fi";
        const exec = (sudo) => `${sudo}docker exec -it ${c.id} sh -c '${shell}'`;
        const command = `if docker ps -q >/dev/null 2>&1; then ${exec("")}; else ${exec("sudo ")}; fi`;
        try {
            await onOpenTerminal({ label: `${c.names} (container)`, command });
        } catch (err) {
            setError(`Could not open a shell in ${c.names}: ${err?.message ?? err}`);
        }
    };

    const openContainerLogs = (c) => {
        setLogsTarget({
            key: `c:${c.id}`,
            title: c.names,
            load: () => run(`docker logs --tail 200 ${c.id} 2>&1`, true),
            streamPath: CONTAINER_REF.test(c.id) ? `__docker__:${c.id}` : null,
        });
    };

    const openStackLogs = (s) => {
        setLogsTarget({
            key: `s:${s.name}`,
            title: `${s.name} (compose)`,
            load: () => call("compose_action", { name: s.name, project: s.name, files: s.config_files, action: "logs" }),
            streamPath: `__compose__:${s.name}`,
        });
    };

    const composeExec = async (stack, action) => {
        setComposeAction(`${stack.name}:${action}`);
        setError(null);
        try {
            await call("compose_action", {
                name: stack.name,
                // A deployed project is addressed by its name too, in case it
                // was brought up with `-p`.
                project: stack.deployed ? stack.name : null,
                files: stack.config_files,
                action,
            });
            const done = { up: "is up", down: "was taken down", restart: "was restarted", pull: "images were pulled", stop: "was stopped" }[action];
            flash(`${stack.name} ${done}`);
            await fetchStacks();
            fetchContainers();
        } catch (err) {
            if (!isCancelled(err)) setError(formatRemoteError(err, `Compose ${action} of ${stack.name}`));
        } finally {
            setComposeAction(null);
        }
    };

    const handleInstallDocker = async () => {
        setInstalling(true);
        setError(null);
        try {
            // Installing packages always needs root — go straight to the
            // elevated path rather than failing once on the way there.
            await invoke("exec_ssh_command_sudo", {
                sessionId: MAIN_SESSION_ID,
                command: "apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y docker.io docker-compose-plugin",
            });
            setTimeout(fetchContainers, 2000);
        } catch (err) {
            setError(formatRemoteError(err, "Installing Docker"));
        } finally {
            setInstalling(false);
        }
    };

    const stackBusy = (s, action) => composeAction === `${s.name}:${action}`;

    return (
        <div className="dm-root">
            <div className="dm-main-row">
                <div className="docker-container">
                    <div className="dm-header">
                        <div>
                            <h2>Docker Manager</h2>
                            <p className="dm-subtitle">Containers, live stats, Compose stacks and logs</p>
                        </div>
                        <div className="dm-header-actions">
                            <div className="dm-tabs">
                                <button className={`dm-tab ${activeTab === "containers" ? "active" : ""}`} onClick={() => setActiveTab("containers")}>
                                    <Box size={13} /> Containers
                                </button>
                                <button className={`dm-tab ${activeTab === "compose" ? "active" : ""}`} onClick={() => setActiveTab("compose")}>
                                    <Layers size={13} /> Compose
                                </button>
                            </div>
                            {activeTab === "containers" && (
                                <button
                                    className={`dm-action-btn ${statsOn ? "on" : ""}`}
                                    onClick={() => { setStatsError(null); setStatsOn(!statsOn); }}
                                    title={statsOn ? "Stop live CPU/memory stats" : `Live CPU/memory stats every ${STATS_INTERVAL_MS / 1000}s`}
                                >
                                    <Gauge size={14} /> Live stats
                                </button>
                            )}
                            <button
                                className="dm-action-btn"
                                onClick={activeTab === "containers" ? fetchContainers : fetchStacks}
                                disabled={loading || composeLoading || !!pendingAction}
                            >
                                <RefreshCw size={14} className={(loading || composeLoading) && !pendingAction ? "animate-spin" : ""} />
                                Refresh
                            </button>
                        </div>
                    </div>

                    {error && !missingDocker && (
                        <div className="dm-alert error">
                            <AlertCircle size={16} />
                            <span>{error}</span>
                            <button className="dm-icon-btn" onClick={() => setError(null)}><X size={12} /></button>
                        </div>
                    )}
                    {notice && (
                        <div className="dm-alert success">
                            <Check size={16} />
                            <span>{notice}</span>
                        </div>
                    )}

                    {missingDocker ? (
                        <div className="dm-empty-state">
                            <Box size={40} opacity={0.6} color="var(--accent-danger)" />
                            <h3>Docker Not Installed</h3>
                            <p style={{ maxWidth: "400px", margin: "8px auto", color: "var(--text-secondary)" }}>
                                Docker is required to manage containers. It seems it is not installed or not in the system PATH on the remote host.
                            </p>
                            <button
                                className="dm-action-btn"
                                style={{ marginTop: "16px", background: "var(--accent-primary)", color: "white", border: "none" }}
                                onClick={handleInstallDocker}
                                disabled={installing}
                            >
                                {installing ? (
                                    <><RefreshCw size={16} className="animate-spin" /> Installing...</>
                                ) : (
                                    <><Download size={16} /> 1-Click Install Docker</>
                                )}
                            </button>
                            {error && <div style={{ marginTop: "16px", color: "var(--accent-danger)", fontSize: "12px" }}>{error}</div>}
                        </div>
                    ) : activeTab === "compose" ? (
                        /* ─── Compose Tab ───────────────────────────────────────────── */
                        <div className="dm-card">
                            <div className="dm-card-header">
                                <h3>Compose Stacks ({stacks.length})</h3>
                            </div>
                            {composeLoading && stacks.length === 0 && <div className="dm-empty-state"><RefreshCw size={24} className="animate-spin" /></div>}
                            {!composeLoading && stacksLoaded && stacks.length === 0 && (
                                <div className="dm-empty-state">
                                    <Layers size={32} opacity={0.5} />
                                    <p>No Compose projects, and no compose files found on disk (searched 5 levels deep).</p>
                                </div>
                            )}
                            <div className="dm-grid">
                                {stacks.map((s) => {
                                    const color = !s.deployed ? "var(--text-muted)" : s.running > 0 ? "var(--accent-success)" : "var(--accent-warning)";
                                    const badge = !s.deployed ? "NOT DEPLOYED" : s.running > 0 ? `RUNNING ${s.running}` : "STOPPED";
                                    return (
                                        <div key={`${s.name}:${s.config_files[0] || ""}`} className="dm-list-item">
                                            <div className="dm-list-icon">
                                                <Layers size={20} style={{ color }} />
                                            </div>
                                            <div className="dm-list-content">
                                                <div className="dm-list-title">
                                                    {s.name}
                                                    <span className="dm-badge" style={{ backgroundColor: `color-mix(in srgb, ${color} 13%, transparent)`, color }}>{badge}</span>
                                                </div>
                                                {s.status && <div className="dm-list-subtext">{s.status}</div>}
                                                {s.config_files.map((f) => (
                                                    <div key={f} className="dm-mono dm-file" title={f}>{f}</div>
                                                ))}
                                            </div>
                                            <div className="dm-list-actions dm-row-actions">
                                                <button className="dm-icon-btn" style={{ color: "var(--accent-success)" }} title="Up (detached)"
                                                    disabled={!!composeAction} onClick={() => composeExec(s, "up")}>
                                                    {stackBusy(s, "up") ? <RefreshCw size={16} className="animate-spin" /> : <ArrowUp size={16} />}
                                                </button>
                                                {s.deployed && (
                                                    <>
                                                        <button className="dm-icon-btn" title="Restart" disabled={!!composeAction} onClick={() => composeExec(s, "restart")}>
                                                            <RotateCcw size={16} className={stackBusy(s, "restart") ? "animate-spin" : ""} />
                                                        </button>
                                                        <button className="dm-icon-btn danger" title="Down (remove containers and networks)" disabled={!!composeAction} onClick={() => composeExec(s, "down")}>
                                                            {stackBusy(s, "down") ? <RefreshCw size={16} className="animate-spin" /> : <ArrowDown size={16} />}
                                                        </button>
                                                    </>
                                                )}
                                                <button className="dm-icon-btn" title="Pull images" disabled={!!composeAction} onClick={() => composeExec(s, "pull")}>
                                                    {stackBusy(s, "pull") ? <RefreshCw size={16} className="animate-spin" /> : <Download size={16} />}
                                                </button>
                                                {s.deployed && (
                                                    <button className="dm-icon-btn" title="Logs" onClick={() => openStackLogs(s)}>
                                                        <FileText size={16} />
                                                    </button>
                                                )}
                                            </div>
                                        </div>
                                    );
                                })}
                            </div>
                        </div>
                    ) : (
                        /* ─── Containers Tab ────────────────────────────────────────── */
                        <div className="dm-card">
                            <div className="dm-card-header dm-card-header-row">
                                <h3>All Containers ({containers.length})</h3>
                                {statsOn && totals.count > 0 && (
                                    <span className="dm-totals">{totals.count} running, {totals.cpu.toFixed(1)}% CPU in total</span>
                                )}
                            </div>
                            {statsError && <div className="dm-stats-error">{statsError}</div>}

                            {containers.length === 0 && !loading && !error ? (
                                <div className="dm-empty-state">
                                    <Box size={32} opacity={0.5} />
                                    <p>No Docker containers found.</p>
                                </div>
                            ) : (
                                <div className="dm-grid">
                                    {containers.map((c) => {
                                        const s = statsOn && c.state === "running" ? stats[c.id] : null;
                                        return (
                                            <div key={c.id} className={`dm-list-item ${inspectTarget?.id === c.id ? "selected" : ""}`}>
                                                <div className="dm-list-icon">
                                                    <Box size={20} style={{ color: getStatusColor(c.state) }} />
                                                </div>
                                                <div className="dm-list-content">
                                                    <div className="dm-list-title">
                                                        {c.names}
                                                        <span className="dm-badge" style={{ backgroundColor: `color-mix(in srgb, ${getStatusColor(c.state)} 13%, transparent)`, color: getStatusColor(c.state) }}>
                                                            {c.state.toUpperCase()}
                                                        </span>
                                                    </div>
                                                    <div className="dm-list-desc">
                                                        <span>{c.image}</span>
                                                        <span className="dm-mono">{c.id.substring(0, 12)}</span>
                                                    </div>
                                                    <div className="dm-list-subtext">
                                                        <span>Status: {c.status}</span>
                                                        <span style={{ display: "block", marginTop: "4px", opacity: 0.8 }}>Ports: {c.ports}</span>
                                                    </div>
                                                    {s && (
                                                        <div className="dm-stats">
                                                            <StatBar label="CPU" pct={s.cpu} text={`${s.cpu.toFixed(1)}%`} />
                                                            <StatBar label="MEM" pct={s.mem_pct} text={`${s.mem_used} / ${s.mem_limit}`} />
                                                            <div className="dm-stats-meta">
                                                                <span>Net {s.net_io}</span>
                                                                <span>Disk {s.block_io}</span>
                                                                {s.pids !== null && <span>{s.pids} PIDs</span>}
                                                            </div>
                                                        </div>
                                                    )}
                                                </div>

                                                <div className="dm-list-actions" style={{ opacity: pendingAction === c.id ? 1 : undefined }}>
                                                    <button className="dm-icon-btn" title="View Logs" onClick={() => openContainerLogs(c)}>
                                                        <FileText size={16} />
                                                    </button>
                                                    <button className="dm-icon-btn" title="Inspect"
                                                        onClick={() => setInspectTarget(inspectTarget?.id === c.id ? null : c)}>
                                                        <ScanSearch size={16} />
                                                    </button>

                                                    {c.state === "running" ? (
                                                        <>
                                                            <button className="dm-icon-btn" title="Open a shell in this container" style={{ color: "var(--accent-primary)" }}
                                                                onClick={() => openShell(c)}>
                                                                <Terminal size={16} />
                                                            </button>
                                                            <button className="dm-icon-btn" title="Restart Container" disabled={pendingAction === c.id}
                                                                onClick={() => performAction(c, "restart")}>
                                                                <RotateCcw size={16} className={pendingAction === c.id ? "animate-spin" : ""} />
                                                            </button>
                                                            <button className="dm-icon-btn danger" title="Stop Container" disabled={pendingAction === c.id}
                                                                onClick={() => performAction(c, "stop")}>
                                                                <Square size={16} />
                                                            </button>
                                                        </>
                                                    ) : (
                                                        <>
                                                            <button className="dm-icon-btn" style={{ color: "var(--accent-success)" }} title="Start Container"
                                                                disabled={pendingAction === c.id} onClick={() => performAction(c, "start")}>
                                                                <Play size={16} />
                                                            </button>
                                                            <button className="dm-icon-btn danger" title="Remove Container" disabled={pendingAction === c.id}
                                                                onClick={() => {
                                                                    if (confirm(`Delete container ${c.names}?`)) performAction(c, "rm");
                                                                }}>
                                                                <Trash2 size={16} />
                                                            </button>
                                                        </>
                                                    )}
                                                </div>
                                            </div>
                                        );
                                    })}
                                </div>
                            )}
                        </div>
                    )}
                </div>

                {inspectTarget && activeTab === "containers" && (
                    <InspectPanel container={inspectTarget} onClose={() => setInspectTarget(null)} />
                )}
            </div>

            {logsTarget && (
                <LogsPanel
                    key={logsTarget.key}
                    title={logsTarget.title}
                    load={logsTarget.load}
                    streamPath={logsTarget.streamPath}
                    active={active}
                    onClose={() => setLogsTarget(null)}
                />
            )}
        </div>
    );
}
