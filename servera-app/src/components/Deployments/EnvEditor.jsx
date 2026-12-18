import { useCallback, useEffect, useMemo, useState } from "react";
import { Eye, EyeOff, Plus, Save, Trash2, RefreshCw, RotateCcw, FileText, TriangleAlert } from "lucide-react";
import { call, controlProc, describe, isBuildKey, isCancelled, serviceNames } from "./api";
import { formatEnv, newRow, parseEnv } from "./envFile";

/** Shortens `/srv/app/server/.env` to `server/.env`. */
const shortPath = (root, path) => (path.startsWith(`${root}/`) ? path.slice(root.length + 1) : path);

export default function EnvEditor({ app, onChanged, onRedeploy }) {
    const [path, setPath] = useState(app.env_files[0] ?? "");
    const [rows, setRows] = useState([]);
    const [original, setOriginal] = useState("");
    const [raw, setRaw] = useState(null); // text while editing as a file
    const [shown, setShown] = useState({});
    const [busy, setBusy] = useState(false);
    const [error, setError] = useState(null);
    const [saved, setSaved] = useState(null); // keys changed by the last save

    const load = useCallback(async () => {
        if (!path) return;
        setBusy(true);
        setError(null);
        setSaved(null);
        setShown({});
        try {
            const bytes = await call("sftp_read", { path });
            const text = new TextDecoder().decode(new Uint8Array(bytes));
            setRows(parseEnv(text.replace(/\n$/, "")));
            setOriginal(formatEnv(parseEnv(text.replace(/\n$/, ""))));
            setRaw(null);
        } catch (err) {
            setRows([]);
            setOriginal("");
            setError(describe(err, `Reading ${path}`));
        } finally {
            setBusy(false);
        }
    }, [path]);

    useEffect(() => {
        load();
    }, [load]);

    const content = raw ?? formatEnv(rows);
    const dirty = content !== original && !(original === "" && content.trim() === "");

    // A variable PM2 already holds wins over the file for an app that loads .env
    // itself. Apps deployed from here read the file again on every restart.
    const overridden = useMemo(() => {
        const held = new Set(
            app.procs.filter((p) => p.supervisor !== "docker").flatMap((p) => p.env_keys),
        );
        const keys = parseEnv(content).filter((r) => r.key !== undefined).map((r) => r.key);
        return keys.filter((k) => (app.managed ? k === "PORT" || k === "NODE_ENV" : held.has(k)));
    }, [app, content]);

    const changedKeys = () => {
        const asMap = (text) => Object.fromEntries(parseEnv(text).filter((r) => r.key !== undefined).map((r) => [r.key, r.value]));
        const before = asMap(original);
        const after = asMap(content);
        return [...new Set([...Object.keys(before), ...Object.keys(after)])].filter((k) => before[k] !== after[k]);
    };

    const save = async () => {
        setBusy(true);
        setError(null);
        const keys = changedKeys();
        try {
            await call("app_env_write", { path, content });
            setOriginal(content);
            setRows(parseEnv(content.replace(/\n$/, "")));
            setRaw(null);
            setSaved(keys);
        } catch (err) {
            if (!isCancelled(err)) setError(describe(err, `Saving ${path}`));
        } finally {
            setBusy(false);
        }
    };

    const restart = async () => {
        setBusy(true);
        setError(null);
        try {
            if (app.managed) {
                await call("app_control", { request: { kind: "managed", action: "restart", names: serviceNames(app), app: app.name } });
            } else {
                for (const proc of app.procs.filter((p) => p.supervisor !== "process")) await controlProc(app, proc, "restart");
            }
            setSaved(null);
            onChanged();
        } catch (err) {
            if (!isCancelled(err)) setError(describe(err, "Restarting"));
        } finally {
            setBusy(false);
        }
    };

    const update = (id, patch) => setRows((prev) => prev.map((r) => (r.id === id ? { ...r, ...patch } : r)));
    const nextId = rows.reduce((max, r) => Math.max(max, r.id), -1) + 1;
    const variables = rows.filter((r) => r.key !== undefined);
    const needsBuild = saved?.some(isBuildKey);

    if (!app.env_files.length) {
        return <div className="dp-empty">No .env file was found in this app&apos;s folders.</div>;
    }

    return (
        <div className="dp-env">
            <div className="dp-env-bar">
                <FileText size={14} />
                <select value={path} onChange={(e) => setPath(e.target.value)}>
                    {app.env_files.map((f) => <option key={f} value={f}>{shortPath(app.root, f)}</option>)}
                </select>
                <button className="dp-btn small" onClick={() => setRaw(raw === null ? content : (setRows(parseEnv(raw.replace(/\n$/, ""))), null))}>
                    {raw === null ? "Edit as file" : "Edit as list"}
                </button>
                <span className="dp-spacer" />
                <button className="dp-btn small" onClick={load} disabled={busy} title="Read the file again">
                    <RefreshCw size={12} className={busy ? "spin" : ""} />
                </button>
                <button className="dp-btn small primary" onClick={save} disabled={busy || !dirty}>
                    <Save size={12} /> Save
                </button>
            </div>

            {error && <div className="dp-error">{error}</div>}
            {overridden.length > 0 && (
                <div className="dp-warn">
                    <TriangleAlert size={14} />
                    {app.managed
                        ? `${overridden.join(", ")}: set by the deploy settings, which win over this file.`
                        : `${overridden.join(", ")}: the running process already has this in its environment, which wins over the file until it is started again without it.`}
                </div>
            )}
            {saved && (
                <div className="dp-note">
                    <span>
                        Saved.{" "}
                        {needsBuild ? "Front-end variables are built into the site: rebuild it to apply them." : "Restart the app to apply it."}
                    </span>
                    {needsBuild && app.managed && <button className="dp-btn small" onClick={onRedeploy}>Redeploy</button>}
                    {app.procs.some((p) => p.supervisor !== "process") && (
                        <button className="dp-btn small" onClick={restart} disabled={busy}><RotateCcw size={12} /> Restart</button>
                    )}
                </div>
            )}

            {raw !== null ? (
                <textarea className="dp-textarea" spellCheck={false} value={raw} onChange={(e) => setRaw(e.target.value)} />
            ) : (
                <div className="dp-env-rows">
                    {variables.map((r) => (
                        <div key={r.id} className="dp-env-row">
                            <input
                                className="dp-input mono key"
                                value={r.key}
                                placeholder="NAME"
                                onChange={(e) => update(r.id, { key: e.target.value.replace(/[^A-Za-z0-9_.-]/g, "") })}
                            />
                            <input
                                className="dp-input mono value"
                                type={shown[r.id] ? "text" : "password"}
                                autoComplete="off"
                                value={r.value}
                                placeholder="value"
                                onChange={(e) => update(r.id, { value: e.target.value })}
                            />
                            <button className="dp-icon-btn" title={shown[r.id] ? "Hide" : "Show"} onClick={() => setShown((s) => ({ ...s, [r.id]: !s[r.id] }))}>
                                {shown[r.id] ? <EyeOff size={14} /> : <Eye size={14} />}
                            </button>
                            <button className="dp-icon-btn danger" title="Remove" onClick={() => setRows((prev) => prev.filter((x) => x.id !== r.id))}>
                                <Trash2 size={14} />
                            </button>
                        </div>
                    ))}
                    <button className="dp-btn small" onClick={() => setRows((prev) => [...prev, newRow(nextId, "", "")])}>
                        <Plus size={12} /> Add variable
                    </button>
                </div>
            )}
        </div>
    );
}
