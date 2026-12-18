import { useCallback, useEffect, useState } from "react";
import { ArrowLeft, ArrowRight, Check, Copy, Database, KeyRound, Plus, RefreshCw, Rocket, Trash2, Wrench, X } from "lucide-react";
import { call, describe, isCancelled } from "./api";
import { inProgress, STATUS_WORD, useDeployStatus } from "./deployStatus";
import { setEnvValue, withoutBlanks } from "./envFile";
import LogPane from "./LogPane";

const STEPS = ["Server", "Source", "Services", "Settings", "Deploy"];
const APP_NAME = /^[a-z0-9][a-z0-9-]{0,39}$/;

const EMPTY = {
    name: "", repo: "", branch: "main", services: [], domain: "", listen: 8080,
    health_path: "/", ssl: false, mongo: false, autodeploy_minutes: 0,
};

const TOOLS = ["git", "node", "npm", "pm2", "nginx", "curl", "docker", "yarn", "pnpm"];

/** A starting env file: every key the code reads, with the example as a hint. */
function envTemplate(keys) {
    return keys.map((k) => (k.example ? `# e.g. ${k.key}=${k.example}\n${k.key}=\n` : `${k.key}=\n`)).join("");
}

function Field({ label, children, hint }) {
    return (
        <label className="dp-field">
            <span>{label}</span>
            {children}
            {hint && <small className="dp-muted">{hint}</small>}
        </label>
    );
}

function DeployProgress({ app, active, onDone }) {
    const { status } = useDeployStatus(app, active, onDone);
    return (
        <>
            <div className="dp-row">
                <span className={`dp-chip ${status?.state ?? ""}`}>{STATUS_WORD[status?.state] ?? "Checking"}</span>
                <span className="dp-muted">{inProgress(status) ? status.step : ""}</span>
            </div>
            {status?.state === "succeeded" && <div className="dp-note">The app is deployed. It is in the list now.</div>}
            {status?.state === "failed" && <div className="dp-error">The deploy failed at: {status.step}. The log says why; the previous release, if any, is still running.</div>}
            <LogPane path={`__deploy__:${app}`} title="Deploy log" active={active} />
        </>
    );
}

/** `editing` is the name of a deployed app whose settings are being changed. */
export default function DeployWizard({ editing, active, onClose, onChanged }) {
    const [step, setStep] = useState(editing ? 2 : 0);
    const [config, setConfig] = useState(EMPTY);
    const [env, setEnv] = useState({});
    const [preflight, setPreflight] = useState(null);
    const [key, setKey] = useState("");
    const [notes, setNotes] = useState([]);
    const [busy, setBusy] = useState(null);
    const [error, setError] = useState(null);
    const [copied, setCopied] = useState(false);

    const set = (patch) => setConfig((c) => ({ ...c, ...patch }));
    const setService = (i, patch) => setConfig((c) => ({ ...c, services: c.services.map((s, j) => (i === j ? { ...s, ...patch } : s)) }));

    const run = useCallback(async (label, action) => {
        setBusy(label);
        setError(null);
        try {
            await action();
        } catch (err) {
            if (!isCancelled(err)) setError(describe(err, label));
        } finally {
            setBusy(null);
        }
    }, []);

    const check = useCallback(() => run("Checking the server", async () => setPreflight(await call("deploy_preflight"))), [run]);

    useEffect(() => {
        if (editing) {
            run("Reading the settings", async () => {
                const found = await call("deploy_config", { app: editing });
                if (!found) throw new Error("this app has no settings file");
                setConfig(found.config);
                setEnv(found.env);
            });
        } else {
            check();
        }
    }, [editing, check, run]);

    const setup = () => run("Setting up the server", async () => {
        await call("deploy_setup_server");
        setPreflight(await call("deploy_preflight"));
    });

    const showKey = () => run("Making the deploy key", async () => setKey(await call("deploy_key", { app: config.name })));

    const analyze = () => run("Reading the repository", async () => {
        const found = await call("deploy_analyze", { app: config.name, repo: config.repo, branch: config.branch });
        if (!found.services.length) throw new Error(found.notes.join(". ") || "nothing deployable was found");
        set({ services: found.services.map((p) => p.service) });
        setEnv(Object.fromEntries(found.services.map((p) => [p.service.name, envTemplate(p.env)])));
        setNotes(found.notes);
        setStep(2);
    });

    const database = (service) => run("Creating the database", async () => {
        const uri = await call("deploy_mongo", { app: config.name });
        set({ mongo: true });
        setEnv((e) => ({ ...e, [service]: setEnvValue(e[service] ?? "", "MONGO_URI", uri) }));
    });

    const deploy = () => run("Deploying", async () => {
        const names = config.services.map((s) => s.name);
        await call("deploy_start", {
            config,
            env: Object.fromEntries(Object.entries(env)
                .filter(([name]) => names.includes(name))
                // Keys proposed by the analysis and not filled in are not written.
                .map(([name, text]) => [name, editing ? text : withoutBlanks(text)])),
        });
        setStep(4);
        onChanged();
    });

    const hasStatic = config.services.some((s) => s.kind === "static");
    const usesNginx = hasStatic || !!config.domain;
    const healthy = preflight && preflight.missing.length === 0;
    const sourceReady = APP_NAME.test(config.name) && config.repo.trim() && config.branch.trim();

    return (
        <div className="dp-wizard">
            <div className="dp-row dp-wizard-head">
                <Rocket size={16} />
                <h3>{editing ? `Settings of ${editing}` : "New deployment"}</h3>
                <ol className="dp-steps">
                    {STEPS.map((label, i) => (
                        <li key={label} className={i === step ? "active" : i < step ? "done" : ""}>{label}</li>
                    ))}
                </ol>
                <span className="dp-spacer" />
                <button className="dp-icon-btn" onClick={onClose} title="Close"><X size={16} /></button>
            </div>

            {error && <div className="dp-error">{error}</div>}
            {busy && <div className="dp-note"><RefreshCw size={13} className="spin" /> {busy}</div>}

            <div className="dp-wizard-body">
                {step === 0 && (
                    <>
                        {preflight && (
                            <>
                                <div className="dp-tools">
                                    {TOOLS.map((t) => (
                                        <div key={t} className={`dp-tool ${preflight.tools[t] ? "ok" : ""}`}>
                                            {preflight.tools[t] ? <Check size={13} /> : <X size={13} />}
                                            <span>{t}</span>
                                        </div>
                                    ))}
                                </div>
                                <div className="dp-muted">
                                    {preflight.disk_mb} MB disk free, {preflight.mem_mb} MB memory available, {preflight.swap_mb} MB swap
                                </div>
                                {preflight.mem_mb + preflight.swap_mb < 1500 && (
                                    <div className="dp-warn">Little memory: a front-end build may be killed part-way. Adding swap helps.</div>
                                )}
                                {!healthy && <div className="dp-warn">Missing: {preflight.missing.join(", ")}</div>}
                            </>
                        )}
                        <div className="dp-row">
                            <button className="dp-btn" onClick={check} disabled={!!busy}><RefreshCw size={13} /> Check again</button>
                            {preflight && !healthy && (
                                <button className="dp-btn primary" onClick={setup} disabled={!!busy}><Wrench size={13} /> Set up server</button>
                            )}
                            <span className="dp-spacer" />
                            <button className="dp-btn primary" onClick={() => setStep(1)} disabled={!healthy}>Next <ArrowRight size={13} /></button>
                        </div>
                    </>
                )}

                {step === 1 && (
                    <>
                        <Field label="App name" hint="Lowercase letters, digits and dashes">
                            <input className="dp-input" value={config.name} onChange={(e) => set({ name: e.target.value.toLowerCase() })} />
                        </Field>
                        <Field label="Repository" hint="https://github.com/you/app.git, or git@github.com:you/app.git for a private one">
                            <input className="dp-input mono" value={config.repo} onChange={(e) => set({ repo: e.target.value.trim() })} />
                        </Field>
                        <Field label="Branch">
                            <input className="dp-input mono" value={config.branch} onChange={(e) => set({ branch: e.target.value.trim() })} />
                        </Field>
                        <div className="dp-row">
                            <button className="dp-btn" onClick={showKey} disabled={!APP_NAME.test(config.name) || !!busy}>
                                <KeyRound size={13} /> Private repository: get the deploy key
                            </button>
                        </div>
                        {key && (
                            <div className="dp-key">
                                <code>{key}</code>
                                <button className="dp-btn small" onClick={() => navigator.clipboard.writeText(key).then(() => setCopied(true))}>
                                    <Copy size={12} /> {copied ? "Copied" : "Copy"}
                                </button>
                                <small className="dp-muted">Add it to the repository as a read-only deploy key, and use the git@ address above.</small>
                            </div>
                        )}
                        <div className="dp-row">
                            <button className="dp-btn" onClick={() => setStep(0)}><ArrowLeft size={13} /> Back</button>
                            <span className="dp-spacer" />
                            <button className="dp-btn primary" onClick={analyze} disabled={!sourceReady || !!busy}>Read repository <ArrowRight size={13} /></button>
                        </div>
                    </>
                )}

                {step === 2 && (
                    <>
                        {editing && (
                            <Field label="Branch">
                                <input className="dp-input mono" value={config.branch} onChange={(e) => set({ branch: e.target.value.trim() })} />
                            </Field>
                        )}
                        {notes.map((n) => <div key={n} className="dp-warn">{n}</div>)}
                        {config.services.map((s, i) => (
                            <div key={i} className="dp-service">
                                <div className="dp-row">
                                    <input className="dp-input short" value={s.name} onChange={(e) => {
                                        const name = e.target.value.toLowerCase();
                                        setEnv(({ [s.name]: own, ...rest }) => ({ ...rest, [name]: own ?? "" }));
                                        setService(i, { name });
                                    }} />
                                    <select value={s.kind} onChange={(e) => setService(i, { kind: e.target.value })}>
                                        <option value="node">Node service</option>
                                        <option value="static">Static site</option>
                                    </select>
                                    <span className="dp-spacer" />
                                    <button className="dp-icon-btn danger" title="Leave this out" onClick={() => set({ services: config.services.filter((_, j) => j !== i) })}>
                                        <Trash2 size={13} />
                                    </button>
                                </div>
                                <div className="dp-grid">
                                    <Field label="Folder"><input className="dp-input mono" placeholder="repository root" value={s.dir} onChange={(e) => setService(i, { dir: e.target.value })} /></Field>
                                    <Field label="Install"><input className="dp-input mono" value={s.install} onChange={(e) => setService(i, { install: e.target.value })} /></Field>
                                    <Field label="Build"><input className="dp-input mono" value={s.build} onChange={(e) => setService(i, { build: e.target.value })} /></Field>
                                    {s.kind === "static" ? (
                                        <Field label="Output folder"><input className="dp-input mono" value={s.output} onChange={(e) => setService(i, { output: e.target.value })} /></Field>
                                    ) : (
                                        <>
                                            <Field label="Start"><input className="dp-input mono" value={s.start} onChange={(e) => setService(i, { start: e.target.value })} /></Field>
                                            <Field label="Port (0 for a worker)"><input className="dp-input mono" type="number" value={s.port} onChange={(e) => setService(i, { port: Number(e.target.value) })} /></Field>
                                        </>
                                    )}
                                </div>
                            </div>
                        ))}
                        <div className="dp-row">
                            <button className="dp-btn small" onClick={() => set({ services: [...config.services, { name: `svc-${config.services.length + 1}`, dir: "", kind: "node", install: "npm ci", build: "", start: "npm start", output: "", port: 5000 + config.services.length }] })}>
                                <Plus size={12} /> Add service
                            </button>
                        </div>
                        <div className="dp-row">
                            {!editing && <button className="dp-btn" onClick={() => setStep(1)}><ArrowLeft size={13} /> Back</button>}
                            <span className="dp-spacer" />
                            <button className="dp-btn primary" onClick={() => setStep(3)} disabled={!config.services.length}>Next <ArrowRight size={13} /></button>
                        </div>
                    </>
                )}

                {step === 3 && (
                    <>
                        {config.services.map((s) => (
                            <Field key={s.name} label={`Environment of ${s.name}`} hint={s.kind === "static" ? "Read by the build: these values end up in the public site" : "Kept on the server, readable by your account only"}>
                                <textarea
                                    className="dp-textarea"
                                    spellCheck={false}
                                    value={env[s.name] ?? ""}
                                    onChange={(e) => setEnv((all) => ({ ...all, [s.name]: e.target.value }))}
                                />
                                {s.kind !== "static" && (
                                    <button type="button" className="dp-btn small" onClick={() => database(s.name)} disabled={!!busy || !preflight?.tools.docker && !editing} title="Needs Docker on the server">
                                        <Database size={12} /> Use a MongoDB container on this server
                                    </button>
                                )}
                            </Field>
                        ))}
                        <Field label="Domain" hint="Optional. It must already point at this server.">
                            <input className="dp-input mono" placeholder="app.example.com" value={config.domain} onChange={(e) => set({ domain: e.target.value.trim(), ssl: false })} />
                        </Field>
                        {usesNginx && !config.domain && (
                            <Field label="Port to serve on" hint="Without a domain, nginx serves the app here">
                                <input className="dp-input mono" type="number" value={config.listen} onChange={(e) => set({ listen: Number(e.target.value) })} />
                            </Field>
                        )}
                        <Field label="Health check path" hint="A new release has to answer here, or the old one is kept">
                            <input className="dp-input mono" value={config.health_path} onChange={(e) => set({ health_path: e.target.value.trim() })} />
                        </Field>
                        <div className="dp-row">
                            <button className="dp-btn" onClick={() => setStep(2)}><ArrowLeft size={13} /> Back</button>
                            <span className="dp-spacer" />
                            <button className="dp-btn primary" onClick={deploy} disabled={!!busy}><Rocket size={13} /> Deploy</button>
                        </div>
                    </>
                )}

                {step === 4 && (
                    <>
                        <DeployProgress app={config.name} active={active} onDone={onChanged} />
                        <div className="dp-row">
                            <button className="dp-btn" onClick={() => setStep(3)}><ArrowLeft size={13} /> Change settings</button>
                            <span className="dp-spacer" />
                            <button className="dp-btn primary" onClick={onClose}>Done</button>
                        </div>
                    </>
                )}
            </div>
        </div>
    );
}
