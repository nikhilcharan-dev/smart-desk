import { memo, useState, useEffect, useMemo, useCallback, useDeferredValue } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { MAIN_SESSION_ID } from '../../utils/terminal';
import { formatRemoteError } from '../../utils/errors';
import { usePolling } from '../../hooks/usePolling';
import { Cpu, RefreshCw, Search, X, Skull, ArrowUpDown, Pause, Play } from 'lucide-react';
import './ProcessManager.css';

/** One process. Re-rendered only when one of its values changed: a refresh
    replaces every object in the list, but few of the numbers in it. */
const ProcessRow = memo(function ProcessRow({ pid, user, cpu, mem, command, onKill }) {
    return (
        <tr className={cpu > 50 ? 'high-cpu' : ''}>
            <td className="mono">{pid}</td>
            <td>{user || '-'}</td>
            <td>
                <span className={`cpu-badge ${cpu > 80 ? 'critical' : cpu > 50 ? 'warn' : 'ok'}`}>
                    {cpu.toFixed(1)}%
                </span>
            </td>
            <td>
                <span className={`mem-badge ${mem > 80 ? 'critical' : mem > 50 ? 'warn' : 'ok'}`}>
                    {mem.toFixed(1)}%
                </span>
            </td>
            <td className="cmd-cell" title={command}>{command}</td>
            <td>
                <button className="pm-kill-btn" onClick={() => onKill(pid)} title={`Kill PID ${pid}`}>
                    <Skull size={13} />
                </button>
            </td>
        </tr>
    );
});

export default function ProcessManager({ active = true }) {
    const [processes, setProcesses] = useState([]);
    const [loading, setLoading] = useState(false);
    const [error, setError] = useState(null);
    const [search, setSearch] = useState('');
    const [sortKey, setSortKey] = useState('cpu');
    const [sortDir, setSortDir] = useState('desc');
    const [autoRefresh, setAutoRefresh] = useState(false);

    const loadProcesses = useCallback(async () => {
        setLoading(true);
        setError(null);
        try {
            // Parsed per remote OS in the backend (os_support::processes).
            setProcesses(await invoke('list_processes', { sessionId: MAIN_SESSION_ID }));
        } catch (err) {
            setError(formatRemoteError(err, "Listing processes"));
        } finally {
            setLoading(false);
        }
    }, []);

    useEffect(() => {
        loadProcesses();
    }, [loadProcesses]);

    // Auto-refresh also stops while this tab is hidden: it used to keep running
    // `ps aux` every 5s from behind whatever view you had switched to.
    usePolling(loadProcesses, 5000, active && autoRefresh);

    const killProcess = useCallback(async (pid) => {
        try {
            await invoke('kill_process', { sessionId: MAIN_SESSION_ID, pid });
            setTimeout(loadProcesses, 500);
        } catch (err) {
            // The backend escalates a denied kill on its own, so an error here
            // means sudo was unavailable or refused — say which.
            setError(formatRemoteError(err, `Killing PID ${pid}`));
        }
    }, [loadProcesses]);

    const toggleSort = (key) => {
        if (sortKey === key) {
            setSortDir(d => d === 'asc' ? 'desc' : 'asc');
        } else {
            setSortKey(key);
            setSortDir('desc');
        }
    };

    // Typing in the filter stays responsive while a long list catches up.
    const query = useDeferredValue(search);
    const sorted = useMemo(() => processes
        .filter(p => {
            if (!query) return true;
            const q = query.toLowerCase();
            return p.command.toLowerCase().includes(q) ||
                (p.user || '').toLowerCase().includes(q) ||
                p.pid.toString().includes(q);
        })
        .sort((a, b) => {
            let result = 0;
            if (sortKey === 'cpu') result = a.cpu - b.cpu;
            else if (sortKey === 'mem') result = a.mem - b.mem;
            else if (sortKey === 'pid') result = a.pid - b.pid;
            else if (sortKey === 'user') result = (a.user || '').localeCompare(b.user || '');
            else if (sortKey === 'command') result = a.command.localeCompare(b.command);
            return sortDir === 'desc' ? -result : result;
        }), [processes, query, sortKey, sortDir]);

    const indicator = (key) => sortKey === key ? (sortDir === 'asc' ? ' ↑' : ' ↓') : '';

    return (
        <div className="pm-container">
            <div className="pm-header">
                <div className="pm-title-row">
                    <Cpu size={20} className="pm-icon" />
                    <h2 className="pm-title">Process Manager</h2>
                    <span className="pm-count">{sorted.length} processes</span>
                </div>
                <div className="pm-toolbar">
                    <div className="pm-search">
                        <Search size={14} />
                        <input
                            placeholder="Filter by name, user, or PID..."
                            value={search}
                            onChange={e => setSearch(e.target.value)}
                        />
                        {search && <button className="pm-clear" onClick={() => setSearch('')}><X size={12} /></button>}
                    </div>
                    <button
                        className={`pm-btn ${autoRefresh ? 'active' : ''}`}
                        onClick={() => setAutoRefresh(!autoRefresh)}
                        title={autoRefresh ? 'Pause auto-refresh' : 'Auto-refresh every 5s'}
                    >
                        {autoRefresh ? <Pause size={14} /> : <Play size={14} />}
                        <span>{autoRefresh ? 'Pause' : 'Auto'}</span>
                    </button>
                    <button className="pm-btn" onClick={loadProcesses} disabled={loading}>
                        <RefreshCw size={14} className={loading ? 'spin' : ''} />
                        <span>Refresh</span>
                    </button>
                </div>
            </div>

            {error && <div className="pm-error">{error}</div>}

            <div className="pm-table-wrap">
                <table className="pm-table">
                    <thead>
                        <tr>
                            <th className="pm-th-pid" onClick={() => toggleSort('pid')}>PID{indicator('pid')}</th>
                            <th className="pm-th-user" onClick={() => toggleSort('user')}>User{indicator('user')}</th>
                            <th className="pm-th-cpu" onClick={() => toggleSort('cpu')}>CPU%{indicator('cpu')}</th>
                            <th className="pm-th-mem" onClick={() => toggleSort('mem')}>MEM%{indicator('mem')}</th>
                            <th className="pm-th-cmd" onClick={() => toggleSort('command')}>Command{indicator('command')}</th>
                            <th className="pm-th-action">Action</th>
                        </tr>
                    </thead>
                    <tbody>
                        {sorted.map(p => (
                            <ProcessRow key={p.pid} pid={p.pid} user={p.user} cpu={p.cpu} mem={p.mem} command={p.command} onKill={killProcess} />
                        ))}
                    </tbody>
                </table>
                {sorted.length === 0 && !loading && (
                    <div className="pm-empty">No processes found</div>
                )}
            </div>
        </div>
    );
}
