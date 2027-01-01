import { useState, useEffect, useCallback } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Shield, ShieldAlert, ShieldCheck, Plus, Trash2, RefreshCw, AlertCircle, Info, Download } from "lucide-react";
import { MAIN_SESSION_ID } from "../../utils/terminal";
import { formatRemoteError } from "../../utils/errors";
import "./FirewallManager.css";

// One panel for both firewalls the app can manage. Which one the host runs
// (ufw, or firewalld on RHEL/Fedora/openSUSE) is detected by the backend, and
// everything else - building the commands, validating the port or service,
// parsing the output - lives in `os_support::firewall`. Every operation there
// runs through the always-elevate sudo path, so the commands carry no `sudo`.
const BACKEND_LABEL = { ufw: "UFW", firewalld: "firewalld" };

const call = (command, args = {}) =>
    invoke(command, { sessionId: MAIN_SESSION_ID, ...args });

export default function FirewallManager() {
    const [backend, setBackend] = useState(null); // 'ufw' | 'firewalld' | null
    const [installPkg, setInstallPkg] = useState(null);
    const [zone, setZone] = useState(null);
    const [status, setStatus] = useState("checking"); // 'active' | 'inactive' | 'checking' | 'error'
    const [rules, setRules] = useState([]);
    const [loading, setLoading] = useState(false);
    const [error, setError] = useState(null);
    const [isAdding, setIsAdding] = useState(false);
    const [missingFirewall, setMissingFirewall] = useState(false);
    const [installing, setInstalling] = useState(false);

    // New rule state
    const [newPort, setNewPort] = useState("");
    const [newProto, setNewProto] = useState("tcp");
    const [newAction, setNewAction] = useState("allow");

    const label = BACKEND_LABEL[backend] || "Firewall";

    const readStatus = useCallback(async (b) => {
        const st = await call("firewall_status", { backend: b });
        setStatus(st.active ? "active" : "inactive");
        setZone(st.zone);
        setRules(st.rules);
    }, []);

    const fetchFirewall = useCallback(async () => {
        setLoading(true);
        setError(null);
        try {
            const info = await call("firewall_detect");
            if (!info.backend) {
                setBackend(null);
                setInstallPkg(info.install_package);
                setMissingFirewall(true);
                setStatus("error");
                return;
            }
            setMissingFirewall(false);
            setBackend(info.backend);
            await readStatus(info.backend);
        } catch (err) {
            setError(formatRemoteError(err, "Reading the firewall status"));
            setStatus("error");
        } finally {
            setLoading(false);
        }
    }, [readStatus]);

    useEffect(() => {
        fetchFirewall();
    }, [fetchFirewall]);

    // Runs a mutation, then re-reads the status; the busy flag stays up for
    // the whole round trip so the buttons cannot be double-fired.
    const mutate = async (what, fn) => {
        setLoading(true);
        setError(null);
        try {
            await fn();
            await readStatus(backend);
        } catch (err) {
            setError(formatRemoteError(err, what));
        } finally {
            setLoading(false);
        }
    };

    const toggleFirewall = async () => {
        const enabling = status !== 'active';
        await mutate(`${enabling ? 'Enabling' : 'Disabling'} the firewall`, () =>
            call("firewall_toggle", { backend, enable: enabling }));
    };

    const handleInstall = async () => {
        setInstalling(true);
        setError(null);
        try {
            await call("firewall_install");
            await fetchFirewall();
        } catch (err) {
            setError(formatRemoteError(err, `Installing ${installPkg || "the firewall"}`));
        } finally {
            setInstalling(false);
        }
    };

    const handleAddRule = async () => {
        if (!newPort) return;
        await mutate(`Adding the ${newAction} rule`, async () => {
            await call("firewall_add_rule", { backend, action: newAction, target: newPort, proto: newProto });
            setIsAdding(false);
            setNewPort("");
        });
    };

    const handleDeleteRule = async (rule) => {
        await mutate(`Deleting the rule for ${rule.target}`, () =>
            call("firewall_delete_rule", { backend, id: rule.id }));
    };

    return (
        <div className="fw-container">
            <div className="um-header">
                <div>
                    <h2>Firewall Manager{backend ? ` (${label})` : ""}</h2>
                    <p className="um-subtitle">{zone ? `Default zone: ${zone}` : "Secure your server gracefully"}</p>
                </div>
                <div style={{ display: 'flex', gap: '8px' }}>
                    {status !== 'error' && status !== 'checking' && (
                        <button
                            className={`um-action-btn ${status === 'active' ? 'danger' : 'success'}`}
                            onClick={toggleFirewall}
                            disabled={loading}
                        >
                            {status === 'active' ? <ShieldAlert size={14} /> : <ShieldCheck size={14} />}
                            {status === 'active' ? `Disable ${label}` : `Enable ${label}`}
                        </button>
                    )}
                    <button className="um-action-btn" onClick={fetchFirewall} disabled={loading}>
                        <RefreshCw size={14} className={loading && !isAdding ? "animate-spin" : ""} />
                        Refresh
                    </button>
                </div>
            </div>

            {error && !missingFirewall && (
                <div className="um-alert error">
                    <AlertCircle size={16} />
                    <span>{error}</span>
                </div>
            )}

            {missingFirewall ? (
                <div className="um-status-card" data-status="error">
                    <div className="um-status-icon" style={{ color: 'var(--accent-danger)' }}>
                        <ShieldAlert size={28} />
                    </div>
                    <div className="um-status-text" style={{ flex: 1 }}>
                        <h3 style={{ color: 'var(--accent-danger)' }}>No Firewall Installed</h3>
                        <p>{installPkg ? `Neither ufw nor firewalld was found on the remote host. ${BACKEND_LABEL[installPkg]} is the usual choice for this distribution.` : "No supported firewall (ufw or firewalld) was found, and no supported package manager to install one with."}</p>
                        {error && <p style={{ color: 'var(--accent-danger)' }}>{error}</p>}

                        {installPkg && (
                        <button
                            style={{
                                marginTop: '16px',
                                background: 'var(--accent-primary)',
                                color: 'white',
                                border: 'none',
                                padding: '8px 16px',
                                borderRadius: '6px',
                                display: 'flex',
                                alignItems: 'center',
                                gap: '8px',
                                cursor: 'pointer',
                                fontSize: '12px',
                                fontWeight: 600
                            }}
                            onClick={handleInstall}
                            disabled={installing}
                        >
                            {installing ? (
                                <><RefreshCw size={14} className="animate-spin" /> Installing... (This may take a minute)</>
                            ) : (
                                <><Download size={14} /> 1-Click Install {BACKEND_LABEL[installPkg]}</>
                            )}
                        </button>
                        )}
                    </div>
                </div>
            ) : (
                <div className="um-status-card" data-status={status}>
                    <div className="um-status-icon">
                        <Shield size={28} />
                    </div>
                    <div className="um-status-text">
                        <h3>Firewall is {status.toUpperCase()}</h3>
                        {status === 'active' && <p>Incoming traffic is DENIED by default unless a rule allows it.</p>}
                        {status === 'inactive' && <p>All incoming traffic is ALLOWED. Your ports are exposed.</p>}
                        {status === 'checking' && <p>Querying firewall status...</p>}
                    </div>
                </div>
            )}

            {status === 'active' && (
                <>
                    <div className="um-controls">
                        <h3>Active Rules</h3>
                        <button className={`um-btn ${isAdding ? 'active' : ''}`} onClick={() => setIsAdding(!isAdding)}>
                            <Plus size={14} /> Add new rule
                        </button>
                    </div>

                    {isAdding && (
                        <div className="um-card" style={{ borderLeft: '3px solid var(--accent-primary)', marginBottom: '20px' }}>
                            <div style={{ display: 'flex', gap: '12px', alignItems: 'flex-end' }}>
                                <div className="um-input-group" style={{ flex: 1 }}>
                                    <label>Action</label>
                                    <select className="um-input" value={newAction} onChange={e => setNewAction(e.target.value)}>
                                        <option value="allow">ALLOW</option>
                                        <option value="deny">DENY</option>
                                    </select>
                                </div>
                                <div className="um-input-group" style={{ flex: 2 }}>
                                    <label>Port, range or service (e.g., 8080, 8000-8100, http)</label>
                                    <input
                                        className="um-input"
                                        type="text"
                                        placeholder="8080"
                                        value={newPort}
                                        onChange={e => setNewPort(e.target.value)}
                                        onKeyDown={(e) => e.key === 'Enter' && handleAddRule()}
                                    />
                                </div>
                                <div className="um-input-group" style={{ flex: 1 }}>
                                    <label>Protocol</label>
                                    <select className="um-input" value={newProto} onChange={e => setNewProto(e.target.value)}>
                                        <option value="tcp">TCP</option>
                                        <option value="udp">UDP</option>
                                        <option value="any">Both / Any</option>
                                    </select>
                                </div>
                                <button className="um-btn primary" style={{ height: '39px', padding: '0 20px' }} onClick={handleAddRule} disabled={!newPort || loading}>
                                    Save
                                </button>
                            </div>
                        </div>
                    )}

                    <div className="um-card" style={{ padding: 0, overflow: 'hidden' }}>
                        {rules.length === 0 ? (
                            <div className="um-empty-state">
                                <Info size={24} />
                                <p>No rules defined. Beware: This might lock you out if SSH isn't allowed!</p>
                            </div>
                        ) : (
                            <table className="um-table">
                                <thead>
                                    <tr>
                                        <th width="50">ID</th>
                                        <th>Target Port/Service</th>
                                        <th>Action</th>
                                        <th>From Source</th>
                                        <th width="80" style={{ textAlign: 'right' }}>Manage</th>
                                    </tr>
                                </thead>
                                <tbody>
                                    {rules.map(rule => (
                                        <tr key={rule.id}>
                                            <td className="um-mono" style={{ color: 'var(--text-muted)' }}>{/^\d+$/.test(rule.id) ? `[${rule.id}]` : '-'}</td>
                                            <td className="um-mono" style={{ color: 'var(--text-main)', fontWeight: 600 }}>{rule.target}</td>
                                            <td>
                                                <span className={`um-badge ${rule.action.includes('ALLOW') ? 'allow' : 'deny'}`}>
                                                    {rule.action}
                                                </span>
                                            </td>
                                            <td style={{ color: 'var(--text-secondary)' }}>{rule.from}</td>
                                            <td style={{ textAlign: 'right' }}>
                                                <button className="um-icon-btn danger" title="Delete Rule" onClick={() => handleDeleteRule(rule)}>
                                                    <Trash2 size={14} />
                                                </button>
                                            </td>
                                        </tr>
                                    ))}
                                </tbody>
                            </table>
                        )}
                    </div>
                </>
            )}
        </div>
    );
}
