import { useState, useEffect } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { MAIN_SESSION_ID } from '../../utils/terminal';
import { formatRemoteError } from '../../utils/errors';
import { Network, RefreshCw, Search, X, Globe, Shield, Database, Server, Ban } from 'lucide-react';
import './PortScanner.css';

const KNOWN_PORTS = {
    22: { name: 'SSH', color: '#10b981' },
    80: { name: 'HTTP', color: '#3b82f6' },
    443: { name: 'HTTPS', color: '#3b82f6' },
    3000: { name: 'Dev Server', color: '#f59e0b' },
    3306: { name: 'MySQL', color: '#8b5cf6' },
    5432: { name: 'PostgreSQL', color: '#8b5cf6' },
    6379: { name: 'Redis', color: '#ef4444' },
    8080: { name: 'HTTP Alt', color: '#3b82f6' },
    8443: { name: 'HTTPS Alt', color: '#3b82f6' },
    27017: { name: 'MongoDB', color: '#10b981' },
    9090: { name: 'Prometheus', color: '#f59e0b' },
    9200: { name: 'Elasticsearch', color: '#f59e0b' },
    5000: { name: 'Flask/Dev', color: '#f59e0b' },
    8888: { name: 'Jupyter', color: '#f59e0b' },
    21: { name: 'FTP', color: '#6b7280' },
    25: { name: 'SMTP', color: '#6b7280' },
    53: { name: 'DNS', color: '#10b981' },
    993: { name: 'IMAPS', color: '#6b7280' },
    995: { name: 'POP3S', color: '#6b7280' },
    2049: { name: 'NFS', color: '#6b7280' },
    11211: { name: 'Memcached', color: '#ef4444' },
};

// Decorates a backend PortEntry with the well-known service name and colour.
function decoratePort(p) {
    const known = KNOWN_PORTS[p.port];
    return {
        ...p,
        process: p.process || 'unknown',
        service: known?.name || `Port ${p.port}`,
        color: known?.color || '#6b7280',
    };
}

export default function PortScanner() {
    const [ports, setPorts] = useState([]);
    const [loading, setLoading] = useState(false);
    const [error, setError] = useState(null);
    const [search, setSearch] = useState('');
    const [killing, setKilling] = useState(null); // pid currently being killed

    const scanPorts = async () => {
        setLoading(true);
        setError(null);
        try {
            // Parsed per remote OS in the backend (os_support::ports). It scans
            // elevated first so root-owned PIDs are visible (needed for Close
            // Port) and falls back to an unprivileged scan without sudo.
            const entries = await invoke('list_listening_ports', { sessionId: MAIN_SESSION_ID });
            setPorts(entries.map(decoratePort));
        } catch (err) {
            setError(formatRemoteError(err, "Scanning listening ports"));
        } finally {
            setLoading(false);
        }
    };

    const closePort = async (p) => {
        if (!p.pid) {
            setError(`Cannot close port ${p.port}: no PID found (try scanning with sufficient privileges).`);
            return;
        }
        setKilling(p.pid);
        setError(null);
        try {
            // The backend escalates a denied kill on its own (sudo with the
            // stored password / NOPASSWD for root-owned processes).
            await invoke('kill_process', { sessionId: MAIN_SESSION_ID, pid: p.pid });
            setTimeout(scanPorts, 500);
        } catch (err) {
            setError(formatRemoteError(err, `Closing port ${p.port}`));
        } finally {
            setKilling(null);
        }
    };

    useEffect(() => {
        scanPorts();
    }, []);

    const filtered = ports.filter(p => {
        if (!search) return true;
        const q = search.toLowerCase();
        return p.service.toLowerCase().includes(q) ||
            p.port.toString().includes(q) ||
            p.process.toLowerCase().includes(q) ||
            p.address.includes(q);
    });

    const getIcon = (service) => {
        const s = service.toLowerCase();
        if (s.includes('http') || s.includes('nginx')) return <Globe size={14} />;
        if (s.includes('ssh') || s.includes('ssl') || s.includes('https')) return <Shield size={14} />;
        if (s.includes('mysql') || s.includes('postgres') || s.includes('mongo') || s.includes('redis')) return <Database size={14} />;
        return <Server size={14} />;
    };

    return (
        <div className="ps-container">
            <div className="ps-header">
                <div className="ps-title-row">
                    <Network size={20} className="ps-icon" />
                    <h2 className="ps-title">Port Scanner</h2>
                    <span className="ps-count">{filtered.length} open ports</span>
                </div>
                <div className="ps-toolbar">
                    <div className="ps-search">
                        <Search size={14} />
                        <input
                            placeholder="Filter by port, service, or process..."
                            value={search}
                            onChange={e => setSearch(e.target.value)}
                        />
                        {search && <button className="ps-clear" onClick={() => setSearch('')}><X size={12} /></button>}
                    </div>
                    <button className="ps-btn" onClick={scanPorts} disabled={loading}>
                        <RefreshCw size={14} className={loading ? 'spin' : ''} />
                        <span>Scan</span>
                    </button>
                </div>
            </div>

            {error && <div className="ps-error">{error}</div>}

            <div className="ps-grid">
                {filtered.map(p => (
                    <div key={`${p.address}:${p.port}`} className="ps-card">
                        <div className="ps-card-header">
                            <div className="ps-port-badge" style={{ borderColor: p.color, color: p.color }}>
                                {getIcon(p.service)}
                                <span className="ps-port-num">{p.port}</span>
                            </div>
                            <span className="ps-service-name" style={{ color: p.color }}>{p.service}</span>
                        </div>
                        <div className="ps-card-body">
                            <div className="ps-detail">
                                <span className="ps-label">Address</span>
                                <span className="ps-value mono">{p.address}</span>
                            </div>
                            <div className="ps-detail">
                                <span className="ps-label">State</span>
                                <span className="ps-state-badge">{p.state}</span>
                            </div>
                            <div className="ps-detail">
                                <span className="ps-label">Process</span>
                                <span className="ps-value mono" title={p.process}>
                                    {p.process}{p.pid ? ` (${p.pid})` : ''}
                                </span>
                            </div>
                        </div>
                        <button
                            className="ps-kill-btn"
                            onClick={() => closePort(p)}
                            disabled={!p.pid || killing === p.pid}
                            title={p.pid ? `Kill PID ${p.pid} to close port ${p.port}` : 'PID unavailable — rescan with sufficient privileges'}
                        >
                            <Ban size={13} className={p.pid && killing === p.pid ? 'spin' : ''} />
                            <span>{p.pid && killing === p.pid ? 'Closing…' : 'Close Port'}</span>
                        </button>
                    </div>
                ))}
                {filtered.length === 0 && !loading && (
                    <div className="ps-empty">No open ports found</div>
                )}
            </div>
        </div>
    );
}
