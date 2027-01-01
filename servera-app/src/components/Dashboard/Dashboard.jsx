import { useState, useEffect, useRef, useCallback } from "react";
import { RotateCw, Cpu, Server, Thermometer, HardDrive, Activity, ArrowDown, ArrowUp, Zap, Globe, Database } from "lucide-react";
import { invoke } from "@tauri-apps/api/core";
import { MAIN_SESSION_ID } from "../../utils/terminal";
import { usePolling } from "../../hooks/usePolling";
import { publishMetrics } from "../../utils/serverMetrics";
import AreaChart from "./AreaChart";
import "./Dashboard.css";

/* ─── Gauge Ring ─── */
function GaugeRing({ value, color, size = 100, strokeWidth = 6 }) {
    const r = (size - strokeWidth) / 2;
    const circ = 2 * Math.PI * r;
    const offset = circ - (Math.min(value, 100) / 100) * circ;
    return (
        <svg width={size} height={size} viewBox={`0 0 ${size} ${size}`} style={{ transform: "rotate(-90deg)" }}>
            <circle cx={size / 2} cy={size / 2} r={r} fill="none" stroke="var(--border)" strokeWidth={strokeWidth} />
            <circle cx={size / 2} cy={size / 2} r={r} fill="none" stroke={color} strokeWidth={strokeWidth}
                strokeLinecap="round" strokeDasharray={circ} strokeDashoffset={offset}
                style={{ transition: "stroke-dashoffset 0.8s cubic-bezier(0.4,0,0.2,1)" }} />
        </svg>
    );
}

/* ─── Process Bar ─── */
function ProcBar({ value, color }) {
    return (
        <div className="db-proc-bar-wrap">
            <div className="db-proc-bar"><div className="db-proc-bar-fill" style={{ width: `${Math.min(value, 100)}%`, background: color }} /></div>
            <span className="db-proc-bar-val" style={{ color }}>{value.toFixed(1)}</span>
        </div>
    );
}

export default function Dashboard({ user, ip, profileName, active = true }) {
    const [stats, setStats] = useState({ os: "Loading...", uptime: "Loading...", kernel: "", arch: "", cpuCores: 0, disks: [] });
    const [history, setHistory] = useState([]);
    const [liveStats, setLiveStats] = useState({ cpuPct: 0, memPct: 0, memUsedStr: "0MB", memTotalStr: "0MB", rxSpeed: 0, txSpeed: 0, temp: "N/A" });
    const [topProcs, setTopProcs] = useState([]);
    const [refreshing, setRefreshing] = useState(false);
    const [initialLoad, setInitialLoad] = useState(true);
    const [entered, setEntered] = useState(false);
    const [probedTemp, setProbedTemp] = useState(null);
    const [isVirt, setIsVirt] = useState(false);

    const prevNetRef = useRef(null);
    const isFetchingRef = useRef(false);

    // Asked at most once per host, and only when the metrics came back without
    // a temperature: whether some other sensor has one (`sensor`: keep reading
    // it), and whether there is none because the host is virtual.
    const hostProbeRef = useRef({ asked: false, sensor: false });
    useEffect(() => {
        hostProbeRef.current = { asked: false, sensor: false };
    }, [user, ip]);

    // Runs beside the metrics, never in front of them: the dashboard is already
    // on screen when these answer.
    const probeTemperature = useCallback(async () => {
        const probe = hostProbeRef.current;
        if (probe.asked && !probe.sensor) return;
        const first = !probe.asked;
        probe.asked = true;
        const read = (command) => invoke("exec_ssh_command", { sessionId: MAIN_SESSION_ID, readOnly: true, command });

        const readSensor = async () => {
            const out = await read("cat /sys/devices/virtual/thermal/thermal_zone*/temp 2>/dev/null || cat /sys/class/hwmon/*/temp*_input 2>/dev/null | head -1 || echo ''");
            const n = parseFloat(out.trim());
            probe.sensor = !isNaN(n) && !isNaN(Number(out.trim()));
            if (probe.sensor && probe === hostProbeRef.current) {
                setProbedTemp(`${(n > 1000 ? n / 1000 : n).toFixed(1)}\u00b0C`);
            }
        };
        const readVirt = async () => {
            const out = await read("systemd-detect-virt 2>/dev/null || ([ -f /proc/cpuinfo ] && grep -qE 'hypervisor|QEMU|KVM|Xen|VMware|VirtualBox' /proc/cpuinfo && echo 'vm' || echo 'none')");
            const kind = out.trim().toLowerCase();
            if (probe === hostProbeRef.current) setIsVirt(!!kind && kind !== "none");
        };
        // Both are optional: many hosts expose neither.
        await Promise.allSettled(first ? [readSensor(), readVirt()] : [readSensor()]);
    }, []);

    // Trigger entry animation after mount
    useEffect(() => {
        const t = requestAnimationFrame(() => setEntered(true));
        return () => cancelAnimationFrame(t);
    }, []);

    const fetchStats = useCallback(async () => {
        if (isFetchingRef.current) return;
        isFetchingRef.current = true;
        setRefreshing(true);
        try {
            if (!user || user === "Local") {
                const ls = await invoke("get_local_stats");
                const uptimeDays = Math.floor(ls.uptime / 86400);
                const uptimeHours = Math.floor((ls.uptime % 86400) / 3600);
                const uptimeMins = Math.floor((ls.uptime % 3600) / 60);
                const uptimeStr = `${uptimeDays > 0 ? uptimeDays + 'd ' : ''}${uptimeHours}h ${uptimeMins}m`;

                setStats(p => ({
                    ...p, os: ls.os, uptime: uptimeStr, kernel: "", arch: "", cpuCores: ls.cpus.length,
                    disks: ls.disks.map(d => ({
                        mount: d.mount, pct: Math.round(d.usage_pct),
                        usedGB: ((d.total - d.available) / 1073741824).toFixed(1),
                        totalGB: (d.total / 1073741824).toFixed(1),
                    })),
                }));

                const cpuAvg = ls.cpus.length > 0 ? ls.cpus.reduce((a, b) => a + b.usage, 0) / ls.cpus.length : 0;
                const now = new Date().toLocaleTimeString('en-US', { hour12: false, hour: '2-digit', minute: '2-digit', second: '2-digit' });

                setLiveStats({
                    cpuPct: Math.round(cpuAvg), memPct: Math.round(ls.memory_pct),
                    memUsedStr: `${(ls.memory_used / 1073741824).toFixed(1)}GB`,
                    memTotalStr: `${(ls.memory_total / 1073741824).toFixed(1)}GB`,
                    rxSpeed: 0, txSpeed: 0, temp: "N/A"
                });
                publishMetrics({ cpu: Math.round(cpuAvg), mem: Math.round(ls.memory_pct), disk: ls.disks[0] ? Math.round(ls.disks[0].usage_pct) : null, rx: null, tx: null });

                setHistory(prev => {
                    const h = [...prev, { time: now, cpu: Math.round(cpuAvg), ram: Math.round(ls.memory_pct) }];
                    return h.length > 20 ? h.slice(-20) : h;
                });
            } else {
                const rm = await invoke("get_standard_metrics", { sessionId: MAIN_SESSION_ID });

                setStats({
                    os: rm.os_name, uptime: rm.uptime,
                    kernel: rm.kernel || "", arch: rm.arch || "", cpuCores: rm.cpu_cores || 0,
                    disks: rm.disk_usage.map(d => ({
                        mount: d.mount, pct: d.pct,
                        usedGB: d.used_gb.toFixed(1), totalGB: d.total_gb.toFixed(1),
                    }))
                });

                const memUsed = rm.mem_used_mb > 1024 ? `${(rm.mem_used_mb / 1024).toFixed(1)}GB` : `${rm.mem_used_mb}MB`;
                const memTotal = rm.mem_total_mb > 1024 ? `${(rm.mem_total_mb / 1024).toFixed(1)}GB` : `${rm.mem_total_mb}MB`;

                let cpuPct = rm.cpu_usage;
                if (cpuPct === 0 && rm.top_processes.length > 0) {
                    cpuPct = rm.top_processes.reduce((a, b) => a + b.cpu_pct, 0) / 4;
                }

                let rxSpeed = 0, txSpeed = 0;
                const nowMs = Date.now();
                if (prevNetRef.current) {
                    const dt = (nowMs - prevNetRef.current.time) / 1000;
                    if (dt > 0) {
                        rxSpeed = ((rm.net_rx_bytes - prevNetRef.current.rx) / 1048576) / dt;
                        txSpeed = ((rm.net_tx_bytes - prevNetRef.current.tx) / 1048576) / dt;
                    }
                }
                prevNetRef.current = { time: nowMs, rx: rm.net_rx_bytes, tx: rm.net_tx_bytes };

                setLiveStats({
                    cpuPct: Math.round(cpuPct), memPct: Math.round(rm.mem_pct),
                    memUsedStr: memUsed, memTotalStr: memTotal,
                    rxSpeed: Math.max(0, rxSpeed), txSpeed: Math.max(0, txSpeed), temp: rm.temp
                });
                publishMetrics({ cpu: Math.round(cpuPct), mem: Math.round(rm.mem_pct), disk: rm.disk_usage[0]?.pct ?? null, rx: Math.max(0, rxSpeed), tx: Math.max(0, txSpeed) });

                const nowTime = new Date().toLocaleTimeString('en-US', { hour12: false, hour: '2-digit', minute: '2-digit', second: '2-digit' });
                setHistory(prev => {
                    const h = [...prev, { time: nowTime, cpu: Math.round(cpuPct), ram: Math.round(rm.mem_pct) }];
                    return h.length > 20 ? h.slice(-20) : h;
                });

                setTopProcs(rm.top_processes.map((p, i) => ({ id: i, pid: p.pid, cpu: p.cpu_pct, mem: p.mem_pct, name: p.name })));

                if (!rm.temp || rm.temp === "N/A") probeTemperature();
            }
        } catch (err) {
            console.error("Failed to fetch stats:", err);
            publishMetrics(null); // old numbers must not pass as current ones
        } finally {
            isFetchingRef.current = false;
            setRefreshing(false);
            setInitialLoad(false);
        }
    }, [user, probeTemperature]);

    useEffect(() => () => publishMetrics(null), []);

    // The metrics blob is a dozen commands per tick, so behind another tab it
    // runs at a third of the rate, only to feed the top bar.
    usePolling(fetchStats, active ? 5000 : 15000);

    const getColor = (v) => v > 80 ? "var(--accent-danger)" : v > 60 ? "var(--accent-warning)" : "var(--accent-primary)";
    const temp = liveStats.temp && liveStats.temp !== "N/A" ? liveStats.temp : probedTemp;
    const primaryDisk = stats.disks[0] || { mount: "/", pct: 0, usedGB: "0", totalGB: "0" };

    return (
        <div className={`db-container ${entered ? "db-entered" : ""}`}>

            {/* ═══ HEADER ═══ */}
            <div className="db-header db-anim db-anim-1">
                <div className="db-header-left">
                    <div className="db-server-avatar">
                        <Server size={20} />
                    </div>
                    <div>
                        <h1 className="db-title">{profileName || "Servera"} &mdash; System Monitor</h1>
                        <div className="db-meta">
                            <span className="db-status-badge"><span className="db-status-dot" /> Connected</span>
                            <span className="db-dot">&middot;</span>
                            <span>{user === "Local" ? "Local Machine" : `${user}@${ip}`}</span>
                            <span className="db-dot">&middot;</span>
                            <span>{initialLoad ? <span className="skeleton" style={{ width: 60, height: 12, display: 'inline-block' }} /> : stats.os}</span>
                        </div>
                    </div>
                </div>
                <div className="db-header-right">
                    <div className="db-uptime-chip">Uptime <span>{initialLoad ? "..." : stats.uptime}</span></div>
                    <button className="db-refresh-btn" onClick={fetchStats} disabled={refreshing} title="Refresh">
                        <RotateCw size={15} className={refreshing ? "spinning" : ""} />
                    </button>
                </div>
            </div>

            {/* ═══ GAUGE ROW ═══ */}
            <div className="db-gauge-row">
                {/* CPU */}
                <div className="db-gauge-card db-anim db-anim-2">
                    <div className="db-gauge-ring">
                        <GaugeRing value={liveStats.cpuPct} color={getColor(liveStats.cpuPct)} />
                        <div className="db-gauge-val">{liveStats.cpuPct}%<small>avg</small></div>
                    </div>
                    <div className="db-gauge-label">CPU</div>
                    <div className="db-gauge-sub">{stats.cpuCores > 0 ? `${stats.cpuCores} cores` : ""}{stats.arch ? ` \u00b7 ${stats.arch}` : ""}</div>
                </div>

                {/* Memory */}
                <div className="db-gauge-card db-anim db-anim-3">
                    <div className="db-gauge-ring">
                        <GaugeRing value={liveStats.memPct} color={getColor(liveStats.memPct)} />
                        <div className="db-gauge-val">{liveStats.memPct}%<small>used</small></div>
                    </div>
                    <div className="db-gauge-label">Memory</div>
                    <div className="db-gauge-sub">{liveStats.memUsedStr} / {liveStats.memTotalStr}</div>
                </div>

                {/* Primary Disk */}
                <div className="db-gauge-card db-anim db-anim-4">
                    <div className="db-gauge-ring">
                        <GaugeRing value={primaryDisk.pct} color={primaryDisk.pct > 80 ? "var(--accent-danger)" : "var(--accent-warning)"} />
                        <div className="db-gauge-val">{primaryDisk.pct}%<small>{primaryDisk.mount}</small></div>
                    </div>
                    <div className="db-gauge-label">Storage</div>
                    <div className="db-gauge-sub">{primaryDisk.usedGB} / {primaryDisk.totalGB} GB</div>
                </div>

                {/* Network */}
                <div className="db-gauge-card db-anim db-anim-5">
                    <div className="db-gauge-ring" style={{ display: 'flex', alignItems: 'center', justifyContent: 'center', width: 100, height: 100 }}>
                        <div className="db-net-center">
                            <div className="db-net-line up"><ArrowUp size={11} />{liveStats.txSpeed.toFixed(2)}</div>
                            <div className="db-net-unit">MB/s</div>
                            <div className="db-net-line dn"><ArrowDown size={11} />{liveStats.rxSpeed.toFixed(2)}</div>
                        </div>
                    </div>
                    <div className="db-gauge-label">Network</div>
                </div>
            </div>

            {/* ═══ MAIN GRID ═══ */}
            <div className="db-main-grid">

                {/* Charts */}
                <div className="db-charts-col">
                    <div className="db-card db-anim db-anim-6">
                        <div className="db-card-header">
                            <div className="db-card-title">
                                <span className="db-card-icon" style={{ background: 'var(--accent-primary-soft)', color: 'var(--accent-primary)' }}><Activity size={14} /></span>
                                CPU Utilization
                            </div>
                            <span className="db-card-badge" style={{ background: 'var(--accent-primary-soft)', color: 'var(--accent-primary)' }}>Live</span>
                        </div>
                        <div className="db-chart-wrap">
                            {initialLoad ? <div className="skeleton" style={{ width: '100%', height: '100%', borderRadius: 8 }} /> : <AreaChart data={history} dataKey="cpu" name="CPU %" color="var(--accent-primary)" />}
                        </div>
                    </div>

                    <div className="db-card db-anim db-anim-7">
                        <div className="db-card-header">
                            <div className="db-card-title">
                                <span className="db-card-icon" style={{ background: 'var(--accent-success-soft)', color: 'var(--accent-success)' }}><Server size={14} /></span>
                                Memory Usage
                            </div>
                            <span className="db-card-badge" style={{ background: 'var(--accent-success-soft)', color: 'var(--accent-success)' }}>{liveStats.memUsedStr} / {liveStats.memTotalStr}</span>
                        </div>
                        <div className="db-chart-wrap">
                            {initialLoad ? <div className="skeleton" style={{ width: '100%', height: '100%', borderRadius: 8 }} /> : <AreaChart data={history} dataKey="ram" name="RAM %" color="var(--accent-success)" />}
                        </div>
                    </div>
                </div>

                {/* Side panels */}
                <div className="db-side-col">

                    {/* Top Processes */}
                    <div className="db-card db-anim db-anim-6">
                        <div className="db-card-header">
                            <div className="db-card-title">
                                <span className="db-card-icon" style={{ background: 'var(--accent-danger-soft)', color: 'var(--accent-danger)' }}><Zap size={14} /></span>
                                Top Processes
                            </div>
                        </div>
                        {initialLoad ? (
                            <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                                {Array.from({ length: 5 }).map((_, i) => <div className="skeleton" style={{ height: 28, borderRadius: 6 }} key={i} />)}
                            </div>
                        ) : (
                            <table className="db-proc-table">
                                <thead>
                                    <tr><th>Process</th><th>PID</th><th>CPU</th><th>MEM</th></tr>
                                </thead>
                                <tbody>
                                    {topProcs.length === 0 ? (
                                        <tr><td colSpan={4} style={{ textAlign: 'center', color: 'var(--text-muted)', padding: 20 }}>No metrics</td></tr>
                                    ) : topProcs.slice(0, 6).map(p => (
                                        <tr key={p.id}>
                                            <td className="db-proc-name" title={p.name}>{p.name}</td>
                                            <td className="db-proc-pid">{p.pid}</td>
                                            <td><ProcBar value={p.cpu} color={getColor(p.cpu)} /></td>
                                            <td><ProcBar value={p.mem} color="var(--accent-success)" /></td>
                                        </tr>
                                    ))}
                                </tbody>
                            </table>
                        )}
                    </div>

                    {/* Storage */}
                    {stats.disks.length > 0 && (
                        <div className="db-card db-anim db-anim-7">
                            <div className="db-card-header">
                                <div className="db-card-title">
                                    <span className="db-card-icon" style={{ background: 'var(--accent-warning-soft)', color: 'var(--accent-warning)' }}><Database size={14} /></span>
                                    Storage
                                </div>
                            </div>
                            <div className="db-disk-grid">
                                {stats.disks.map((d, i) => (
                                    <div className="db-disk-item" key={i}>
                                        <div className="db-disk-icon"><HardDrive size={15} /></div>
                                        <div className="db-disk-info">
                                            <div className="db-disk-label">{d.mount}</div>
                                            <div className="db-disk-usage">{d.usedGB} / {d.totalGB} GB</div>
                                            <div className="db-disk-bar"><div className="db-disk-bar-fill" style={{ width: `${d.pct}%`, background: d.pct > 80 ? 'var(--accent-danger)' : d.pct > 60 ? 'var(--accent-warning)' : 'var(--accent-primary)' }} /></div>
                                        </div>
                                        <div className="db-disk-pct" style={{ color: d.pct > 80 ? 'var(--accent-danger)' : d.pct > 60 ? 'var(--accent-warning)' : 'var(--accent-primary)' }}>{d.pct}%</div>
                                    </div>
                                ))}
                            </div>
                        </div>
                    )}
                </div>
            </div>

            {/* ═══ BOTTOM ROW ═══ */}
            <div className="db-bottom-row db-anim db-anim-8">
                <div className="db-qi-card">
                    <div className="db-qi-icon" style={{ background: 'var(--accent-warning-soft)', color: 'var(--accent-warning)' }}><Thermometer size={18} /></div>
                    <div className="db-qi-info">
                        <span className="db-qi-label">Temperature</span>
                        {temp ? (
                            <span className="db-qi-value" style={{ color: 'var(--accent-warning)' }}>{temp}</span>
                        ) : (
                            <span className="db-qi-value db-qi-na">{isVirt ? "Virtualized" : "N/A"}</span>
                        )}
                    </div>
                </div>
                <div className="db-qi-card">
                    <div className="db-qi-icon" style={{ background: 'rgba(34,211,238,0.08)', color: 'var(--accent-primary)' }}><Globe size={18} /></div>
                    <div className="db-qi-info"><span className="db-qi-label">OS</span><span className="db-qi-value" style={{ color: 'var(--accent-primary)' }}>{stats.os}</span></div>
                </div>
                <div className="db-qi-card">
                    <div className="db-qi-icon" style={{ background: 'var(--accent-violet-soft)', color: 'var(--accent-violet)' }}><Cpu size={18} /></div>
                    <div className="db-qi-info"><span className="db-qi-label">Kernel</span><span className="db-qi-value" style={{ color: 'var(--accent-violet)' }}>{stats.kernel || stats.os || "N/A"}</span></div>
                </div>
                <div className="db-qi-card">
                    <div className="db-qi-icon" style={{ background: 'var(--accent-primary-soft)', color: 'var(--accent-primary)' }}><Server size={18} /></div>
                    <div className="db-qi-info"><span className="db-qi-label">Architecture</span><span className="db-qi-value" style={{ color: 'var(--accent-primary)' }}>{stats.arch || "N/A"}</span></div>
                </div>
            </div>
        </div>
    );
}
