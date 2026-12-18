import { useCallback, useEffect, useState } from "react";
import { History, Lock, Rocket, Settings2, Database, Trash2, Globe, Upload } from "lucide-react";
import Modal from "../Common/Modal";
import { call, describe, isCancelled } from "./api";
import { setEnvValue } from "./envFile";
import LogPane from "./LogPane";
import { inProgress, STATUS_WORD, useDeployStatus } from "./deployStatus";

/** `20260131102030-ab12cd3` as a date and a commit. */
function releaseLabel(release) {
    const m = release.match(/^(\d{4})(\d\d)(\d\d)(\d\d)(\d\d)(\d\d)-(.+)$/);
    return m ? `${m[1]}-${m[2]}-${m[3]} ${m[4]}:${m[5]}:${m[6]}  ${m[7]}` : release;
}

/** Everything about an app deployed from here that is not its processes. */
export default function DeployPanel({ app, active, onChanged, onEdit }) {
    const [config, setConfig] = useState(null);
    const [env, setEnv] = useState({});
    const [busy, setBusy] = useState(null);
    const [error, setError] = useState(null);
    const [email, setEmail] = useState("");
    const [mongoUri, setMongoUri] = useState(null);
    const [removing, setRemoving] = useState(false);
    const [deleteFiles, setDeleteFiles] = useState(false);
    const [logKey, setLogKey] = useState(0);
    const { status, refresh, watch } = useDeployStatus(app.name, active, onChanged);

    const load = useCallback(async () => {
        try {
            const found = await call("deploy_config", { app: app.name });
            setConfig(found?.config ?? null);
            setEnv(found?.env ?? {});
        } catch (err) {
            setError(describe(err, "Reading the deploy settings"));
        }
    }, [app.name]);

    useEffect(() => {
        load();
    }, [load]);

    const run = async (label, action) => {
        setBusy(label);
        setError(null);
        try {
            await action();
            return true;
        } catch (err) {
            if (!isCancelled(err)) setError(describe(err, label));
            return false;
        } finally {
            setBusy(null);
            load();
            refresh();
            onChanged();
        }
    };

    const redeploy = () => run("Deploying", async () => {
        await call("deploy_start", { config, env: null });
        setLogKey((k) => k + 1);
        watch();
    });
    const rollback = (release) => run("Rolling back", async () => {
        await call("deploy_rollback", { app: app.name, release });
        setLogKey((k) => k + 1);
        watch();
    });

    const addMongoToEnv = (service) => run("Adding the connection string", async () => {
        const next = setEnvValue(env[service] ?? "", "MONGO_URI", mongoUri);
        const path = app.env_files.find((f) => f.endsWith(`/shared/${service}.env`))
            ?? `${app.root}/shared/${service}.env`;
        await call("app_env_write", { path, content: next });
        await call("app_control", { request: { kind: "managed", action: "restart", names: [service], app: app.name } });
        setMongoUri(null);
    });

    if (!config) {
        return <div className="dp-empty">{error ?? "Reading the deploy settings"}</div>;
    }
    const nodeServices = config.services.filter((s) => s.kind !== "static");
    const locked = !!busy || inProgress(status);

    return (
        <div className="dp-deploy">
            {error && <div className="dp-error">{error}</div>}

            <section className="dp-section">
                <div className="dp-row">
                    <span className={`dp-chip ${status?.state ?? ""}`}>{STATUS_WORD[status?.state] ?? "Checking"}</span>
                    {status?.step && status.state !== "succeeded" && <span className="dp-muted">{status.step}</span>}
                    <span className="dp-spacer" />
                    <button className="dp-btn" onClick={() => onEdit(app.name)} disabled={locked}>
                        <Settings2 size={13} /> Settings
                    </button>
                    <button className="dp-btn primary" onClick={redeploy} disabled={locked}>
                        <Rocket size={13} /> Deploy latest
                    </button>
                </div>
                <div className="dp-muted mono">{config.repo} ({config.branch})</div>
                <LogPane key={logKey} path={`__deploy__:${app.name}`} title="Deploy log" active={active} />
            </section>

            <section className="dp-section">
                <h4><History size={13} /> Releases</h4>
                {(status?.releases ?? []).map((release) => (
                    <div key={release} className="dp-row">
                        <span className="mono">{releaseLabel(release)}</span>
                        <span className="dp-spacer" />
                        {release === status.current
                            ? <span className="dp-chip succeeded">Live</span>
                            : <button className="dp-btn small" disabled={locked} onClick={() => rollback(release)}>Roll back</button>}
                    </div>
                ))}
                {!status?.releases?.length && <div className="dp-muted">No releases yet</div>}
                <div className="dp-row">
                    <span>Deploy new commits by itself</span>
                    <span className="dp-spacer" />
                    <select
                        value={config.autodeploy_minutes}
                        disabled={locked}
                        onChange={(e) => run("Setting auto-deploy", () => call("deploy_autodeploy", { app: app.name, minutes: Number(e.target.value) }))}
                    >
                        <option value={0}>Off</option>
                        {[2, 5, 15, 30].map((m) => <option key={m} value={m}>Check every {m} minutes</option>)}
                    </select>
                </div>
            </section>

            <section className="dp-section">
                <h4><Globe size={13} /> Address</h4>
                <div className="dp-row">
                    <span className="mono">
                        {config.domain
                            ? `${config.ssl ? "https" : "http"}://${config.domain}`
                            : config.listen ? `port ${config.listen} on the server` : "not published through nginx"}
                    </span>
                    <span className="dp-spacer" />
                    <button className="dp-btn small" disabled={locked} onClick={() => run("Publishing", () => call("deploy_publish", { app: app.name }))} title="Write the nginx site again if it differs">
                        <Upload size={12} /> Publish
                    </button>
                </div>
                {config.domain && !config.ssl && (
                    <div className="dp-row">
                        <input className="dp-input" placeholder="Email for expiry notices (optional)" value={email} onChange={(e) => setEmail(e.target.value)} />
                        <button className="dp-btn" disabled={locked} onClick={() => run("Getting the certificate", () => call("deploy_ssl", { app: app.name, email }))}>
                            <Lock size={13} /> Enable HTTPS
                        </button>
                    </div>
                )}
                {config.domain && !config.ssl && <div className="dp-muted">The domain must already point at this server, with ports 80 and 443 open.</div>}
            </section>

            {nodeServices.length > 0 && (
                <section className="dp-section">
                    <h4><Database size={13} /> MongoDB on this server</h4>
                    <div className="dp-row">
                        <span className="dp-muted">A Docker container of its own, reachable from the server only.</span>
                        <span className="dp-spacer" />
                        <button className="dp-btn" disabled={locked} onClick={() => run("Creating the database", async () => setMongoUri(await call("deploy_mongo", { app: app.name })))}>
                            {config.mongo ? "Connection string" : "Create database"}
                        </button>
                    </div>
                    {mongoUri && (
                        <div className="dp-row">
                            <span>Set MONGO_URI for</span>
                            {nodeServices.map((s) => (
                                <button key={s.name} className="dp-btn small" disabled={locked} onClick={() => addMongoToEnv(s.name)}>{s.name}</button>
                            ))}
                        </div>
                    )}
                </section>
            )}

            <section className="dp-section">
                <div className="dp-row">
                    <span className="dp-muted">Stops the app and takes it out of nginx. A database container is kept.</span>
                    <span className="dp-spacer" />
                    <button className="dp-btn danger" disabled={locked} onClick={() => setRemoving(true)}>
                        <Trash2 size={13} /> Remove app
                    </button>
                </div>
            </section>

            <Modal
                isOpen={removing}
                type="confirm"
                title={`Remove ${app.name}?`}
                confirmText="Remove"
                onCancel={() => setRemoving(false)}
                onConfirm={() => {
                    setRemoving(false);
                    run("Removing the app", () => call("app_remove", { app: app.name, deleteFiles }));
                }}
            >
                <label className="dp-check">
                    <input type="checkbox" checked={deleteFiles} onChange={(e) => setDeleteFiles(e.target.checked)} />
                    Also delete its folder, with every release and env file
                </label>
            </Modal>
        </div>
    );
}
