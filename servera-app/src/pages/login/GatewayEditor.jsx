import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { Plus, Trash2, Shield, Server, Tag, KeyRound, Waypoints, Info, FolderOpen } from "lucide-react";

/* Edits a saved gateway: a WireGuard one (a profile with `wg_config`) or an
   SSH one (a profile whose `tunnels` are started from the Gateways tab).
   Secrets are never read back: an empty key or password field keeps what is
   stored in the OS keyring, a typed one replaces it. */

const WG_KEY_RE = /^[A-Za-z0-9+/]{43}=$/;

const isPort = (v) => /^\d+$/.test(String(v).trim()) && Number(v) >= 1 && Number(v) <= 65535;
const isOptionalNumber = (v, min, max) =>
    String(v).trim() === "" || (/^\d+$/.test(String(v).trim()) && Number(v) >= min && Number(v) <= max);
const optionalNumber = (v) => (String(v).trim() === "" ? null : Number(v));

function Field({ icon: Icon, label, hint, children }) {
    return (
        <div className="labeled-field">
            <label className="labeled-field-label">
                {Icon && <Icon size={11} />}
                {label}
            </label>
            {children}
            {hint && <div className="gw-field-hint">{hint}</div>}
        </div>
    );
}

function validateWireGuard(name, f) {
    if (!name.trim()) return "Gateway name is required";
    const endpoint = f.endpoint.trim().match(/^(\[[^\]]+\]|[^\s:[\]]+):(\d+)$/);
    if (!endpoint || !isPort(endpoint[2])) return "Endpoint must be host:port, e.g. vpn.example.com:51820";
    if (!f.interface_address.trim()) return "Interface address is required";
    if (!WG_KEY_RE.test(f.public_key.trim())) return "Peer public key must be a 44-character WireGuard key";
    if (!f.allowed_ips.trim()) return "Allowed IPs is required";
    if (f.private_key.trim() && !WG_KEY_RE.test(f.private_key.trim())) return "Private key must be a 44-character WireGuard key";
    if (f.preshared_key.trim() && !WG_KEY_RE.test(f.preshared_key.trim())) return "Preshared key must be a 44-character WireGuard key";
    if (!isOptionalNumber(f.persistent_keepalive, 0, 65535)) return "Persistent keepalive must be 0-65535 seconds";
    if (!isOptionalNumber(f.mtu, 576, 65535)) return "MTU must be 576-65535";
    if (!isOptionalNumber(f.listen_port, 1, 65535)) return "Listen port must be 1-65535";
    return "";
}

function validateSsh(name, s, forwards) {
    if (!name.trim()) return "Gateway name is required";
    if (!s.ip.trim()) return "Host is required";
    if (!isPort(s.port)) return "Port must be 1-65535";
    if (!s.user.trim()) return "Username is required";
    for (const [i, f] of forwards.entries()) {
        const n = i + 1;
        if (!isPort(f.local_port)) return `Forward ${n}: local port must be 1-65535`;
        if (!f.remote_host.trim()) return `Forward ${n}: remote host is required`;
        if (!isPort(f.remote_port)) return `Forward ${n}: remote port must be 1-65535`;
    }
    return "";
}

export default function GatewayEditor({ gateway, isActive, onSaved, onCancel }) {
    const isWg = !!gateway.wg_config;
    const wg = gateway.wg_config || {};

    const [name, setName] = useState(gateway.name || "");
    const [wgForm, setWgForm] = useState({
        endpoint: wg.endpoint || "",
        interface_address: wg.interface_address || "",
        public_key: wg.public_key || "",
        allowed_ips: wg.allowed_ips || "",
        dns: wg.dns || "",
        persistent_keepalive: wg.persistent_keepalive ?? "",
        mtu: wg.mtu ?? "",
        listen_port: wg.listen_port ?? "",
        private_key: "",
        preshared_key: "",
    });
    const [ssh, setSsh] = useState({
        ip: gateway.ip || "",
        port: String(gateway.port || 22),
        user: gateway.user || "",
        password: "",
        private_key_path: gateway.private_key_path || "",
        proxy_jump: gateway.proxy_jump || "",
    });
    const [forwards, setForwards] = useState(
        (gateway.tunnels || []).map((f) => ({
            is_remote: !!f.is_remote,
            local_port: String(f.local_port),
            remote_host: f.remote_host || "",
            remote_port: String(f.remote_port),
        }))
    );
    const [error, setError] = useState("");
    const [saving, setSaving] = useState(false);

    const setWg = (key, val) => setWgForm((prev) => ({ ...prev, [key]: val }));
    const setS = (key, val) => setSsh((prev) => ({ ...prev, [key]: val }));
    const setForward = (idx, key, val) =>
        setForwards((prev) => prev.map((f, i) => (i === idx ? { ...f, [key]: val } : f)));

    const browseKey = async () => {
        try {
            const selected = await open({ multiple: false, directory: false });
            if (selected) setS("private_key_path", selected);
        } catch (err) {
            console.error(err);
        }
    };

    const handleSave = async (e) => {
        e.preventDefault();
        const problem = isWg ? validateWireGuard(name, wgForm) : validateSsh(name, ssh, forwards);
        if (problem) {
            setError(problem);
            return;
        }
        setError("");
        setSaving(true);

        // Spread the stored profile so fields this form does not own survive.
        const profile = { ...gateway, name: name.trim() };
        let password = null;
        if (isWg) {
            const next = {
                ...wg,
                endpoint: wgForm.endpoint.trim(),
                interface_address: wgForm.interface_address.trim(),
                public_key: wgForm.public_key.trim(),
                allowed_ips: wgForm.allowed_ips.trim(),
                dns: wgForm.dns.trim() || null,
                persistent_keepalive: optionalNumber(wgForm.persistent_keepalive),
                mtu: optionalNumber(wgForm.mtu),
                listen_port: optionalNumber(wgForm.listen_port),
            };
            // Absent keeps the keyring entry; present replaces it.
            delete next.private_key;
            delete next.preshared_key;
            if (wgForm.private_key.trim()) next.private_key = wgForm.private_key.trim();
            if (wgForm.preshared_key.trim()) next.preshared_key = wgForm.preshared_key.trim();
            profile.wg_config = next;
        } else {
            Object.assign(profile, {
                ip: ssh.ip.trim(),
                port: Number(ssh.port),
                user: ssh.user.trim(),
                private_key_path: ssh.private_key_path.trim() || null,
                proxy_jump: ssh.proxy_jump.trim() || null,
                tunnels: forwards.map((f) => ({
                    local_port: Number(f.local_port),
                    remote_host: f.remote_host.trim(),
                    remote_port: Number(f.remote_port),
                    is_remote: f.is_remote,
                })),
            });
            password = ssh.password || null;
        }

        try {
            await invoke("save_profile", { profile, password, sudoPassword: null });
            onSaved();
        } catch (err) {
            setError("Could not save the gateway: " + err);
        } finally {
            setSaving(false);
        }
    };

    return (
        <form className="conn-form gw-editor" onSubmit={handleSave}>
            {isActive && (
                <div className="gw-active-note">
                    <Info size={13} />
                    This gateway is running. Changes apply the next time it starts.
                </div>
            )}

            <div className="form-section">
                <div className="form-section-title">
                    <Tag size={13} />
                    {isWg ? "WireGuard Gateway" : "SSH Gateway"}
                </div>
                <Field icon={Tag} label="Name">
                    <input value={name} onChange={(e) => setName(e.target.value)} autoFocus spellCheck={false} />
                </Field>
            </div>

            {isWg ? (
                <>
                    <div className="form-section">
                        <div className="form-section-title">
                            <Waypoints size={13} />
                            Peer
                        </div>
                        <Field icon={Server} label="Endpoint">
                            <input
                                value={wgForm.endpoint}
                                onChange={(e) => setWg("endpoint", e.target.value)}
                                placeholder="vpn.example.com:51820"
                                spellCheck={false}
                            />
                        </Field>
                        <Field icon={KeyRound} label="Peer public key">
                            <input
                                value={wgForm.public_key}
                                onChange={(e) => setWg("public_key", e.target.value)}
                                className="gw-mono"
                                spellCheck={false}
                            />
                        </Field>
                        <Field icon={Waypoints} label="Allowed IPs" hint="Comma-separated, e.g. 10.0.0.0/16, 172.16.5.0/24">
                            <input
                                value={wgForm.allowed_ips}
                                onChange={(e) => setWg("allowed_ips", e.target.value)}
                                spellCheck={false}
                            />
                        </Field>
                        <Field icon={Shield} label="Preshared key (optional)">
                            <input
                                type="password"
                                value={wgForm.preshared_key}
                                onChange={(e) => setWg("preshared_key", e.target.value)}
                                placeholder="Leave empty to keep the stored key"
                                autoComplete="off"
                            />
                        </Field>
                    </div>

                    <div className="form-section">
                        <div className="form-section-title">
                            <Shield size={13} />
                            Interface
                        </div>
                        <Field icon={Server} label="Address">
                            <input
                                value={wgForm.interface_address}
                                onChange={(e) => setWg("interface_address", e.target.value)}
                                placeholder="10.0.0.2/32"
                                spellCheck={false}
                            />
                        </Field>
                        <Field icon={KeyRound} label="Private key">
                            <input
                                type="password"
                                value={wgForm.private_key}
                                onChange={(e) => setWg("private_key", e.target.value)}
                                placeholder="Leave empty to keep the stored key"
                                autoComplete="off"
                            />
                        </Field>
                        <Field icon={Server} label="DNS (optional)">
                            <input
                                value={wgForm.dns}
                                onChange={(e) => setWg("dns", e.target.value)}
                                placeholder="1.1.1.1"
                                spellCheck={false}
                            />
                        </Field>
                        <div className="gw-grid-3">
                            <Field label="Keepalive (s)">
                                <input
                                    value={wgForm.persistent_keepalive}
                                    onChange={(e) => setWg("persistent_keepalive", e.target.value.replace(/\D/g, ""))}
                                    placeholder="25"
                                    className="port-field"
                                />
                            </Field>
                            <Field label="MTU">
                                <input
                                    value={wgForm.mtu}
                                    onChange={(e) => setWg("mtu", e.target.value.replace(/\D/g, ""))}
                                    placeholder="1420"
                                    className="port-field"
                                />
                            </Field>
                            <Field label="Listen port">
                                <input
                                    value={wgForm.listen_port}
                                    onChange={(e) => setWg("listen_port", e.target.value.replace(/\D/g, ""))}
                                    placeholder="auto"
                                    className="port-field"
                                />
                            </Field>
                        </div>
                    </div>
                </>
            ) : (
                <>
                    <div className="form-section">
                        <div className="form-section-title">
                            <Server size={13} />
                            Gateway Host
                        </div>
                        <div className="form-grid-2">
                            <Field icon={Server} label="Host / IP Address">
                                <input value={ssh.ip} onChange={(e) => setS("ip", e.target.value)} spellCheck={false} />
                            </Field>
                            <Field label="Port">
                                <input
                                    value={ssh.port}
                                    onChange={(e) => setS("port", e.target.value.replace(/\D/g, "").slice(0, 5))}
                                    className="port-field"
                                />
                            </Field>
                        </div>
                        <Field icon={Server} label="Username">
                            <input value={ssh.user} onChange={(e) => setS("user", e.target.value)} spellCheck={false} />
                        </Field>
                        <Field icon={KeyRound} label="Password">
                            <input
                                type="password"
                                value={ssh.password}
                                onChange={(e) => setS("password", e.target.value)}
                                placeholder="Leave empty to keep the stored password"
                                autoComplete="off"
                            />
                        </Field>
                        <Field icon={KeyRound} label="Private key file (optional)">
                            <div className="gw-input-row">
                                <input
                                    value={ssh.private_key_path}
                                    onChange={(e) => setS("private_key_path", e.target.value)}
                                    placeholder="~/.ssh/id_ed25519"
                                    spellCheck={false}
                                />
                                <button type="button" className="gw-small-btn" onClick={browseKey} title="Choose a key file">
                                    <FolderOpen size={14} />
                                </button>
                            </div>
                        </Field>
                        <Field icon={Waypoints} label="ProxyJump (optional)">
                            <input
                                value={ssh.proxy_jump}
                                onChange={(e) => setS("proxy_jump", e.target.value)}
                                placeholder="user@bastion1, user@bastion2:2222"
                                spellCheck={false}
                            />
                        </Field>
                    </div>

                    <div className="form-section">
                        <div className="form-section-title">
                            <Waypoints size={13} />
                            Forwards
                        </div>
                        {forwards.length > 0 && (
                            <div className="gw-forward-head">
                                <span>Type</span>
                                <span>Local port</span>
                                <span>Remote host</span>
                                <span>Remote port</span>
                                <span />
                            </div>
                        )}
                        {forwards.map((f, idx) => (
                            <div className="gw-forward-row" key={idx}>
                                <select
                                    value={f.is_remote ? "remote" : "local"}
                                    onChange={(e) => setForward(idx, "is_remote", e.target.value === "remote")}
                                    aria-label={`Forward ${idx + 1} type`}
                                >
                                    <option value="local">Local</option>
                                    <option value="remote">Remote</option>
                                </select>
                                <input
                                    value={f.local_port}
                                    onChange={(e) => setForward(idx, "local_port", e.target.value.replace(/\D/g, "").slice(0, 5))}
                                    className="port-field"
                                    aria-label={`Forward ${idx + 1} local port`}
                                />
                                <input
                                    value={f.remote_host}
                                    onChange={(e) => setForward(idx, "remote_host", e.target.value)}
                                    placeholder="10.0.0.5"
                                    spellCheck={false}
                                    aria-label={`Forward ${idx + 1} remote host`}
                                />
                                <input
                                    value={f.remote_port}
                                    onChange={(e) => setForward(idx, "remote_port", e.target.value.replace(/\D/g, "").slice(0, 5))}
                                    className="port-field"
                                    aria-label={`Forward ${idx + 1} remote port`}
                                />
                                <button
                                    type="button"
                                    className="icon-btn danger"
                                    onClick={() => setForwards((prev) => prev.filter((_, i) => i !== idx))}
                                    title="Remove this forward"
                                >
                                    <Trash2 size={13} />
                                </button>
                            </div>
                        ))}
                        <button
                            type="button"
                            className="secondary-btn gw-add-forward"
                            onClick={() =>
                                setForwards((prev) => [...prev, { is_remote: false, local_port: "", remote_host: "", remote_port: "" }])
                            }
                        >
                            <Plus size={14} />
                            Add forward
                        </button>
                    </div>
                </>
            )}

            {error && <div className="error-text">{error}</div>}

            <div className="form-actions">
                <button type="button" className="cancel-btn" onClick={onCancel} disabled={saving}>
                    Cancel
                </button>
                <button className="primary-btn" type="submit" disabled={saving}>
                    {saving ? "Saving..." : "Save Gateway"}
                </button>
            </div>
        </form>
    );
}
