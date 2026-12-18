import { invoke } from "@tauri-apps/api/core";
import { MAIN_SESSION_ID } from "../../utils/terminal";
import { formatRemoteError } from "../../utils/errors";

export const call = (command, args = {}) => invoke(command, { sessionId: MAIN_SESSION_ID, ...args });

/** The user declined a confirmation: not an error worth showing. */
export const isCancelled = (err) => String(err?.message ?? err).includes("SUDO_CANCELLED");

export const describe = (err, action) => formatRemoteError(err, action);

export const SUPERVISOR = { pm2: "PM2", systemd: "systemd", docker: "Docker", process: "No supervisor" };

export function formatUptime(secs) {
    if (secs === null || secs === undefined) return "-";
    if (secs < 60) return `${secs}s`;
    if (secs < 3600) return `${Math.floor(secs / 60)}m`;
    if (secs < 86400) return `${Math.floor(secs / 3600)}h ${Math.floor((secs % 3600) / 60)}m`;
    return `${Math.floor(secs / 86400)}d ${Math.floor((secs % 86400) / 3600)}h`;
}

export function formatBytes(bytes) {
    if (bytes === null || bytes === undefined) return "-";
    if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
    if (bytes < 1024 ** 3) return `${Math.round(bytes / 1024 ** 2)} MB`;
    return `${(bytes / 1024 ** 3).toFixed(1)} GB`;
}

/** Where a domain or port is reached, as text and as a URL. */
export function domainUrl(domain) {
    const port = domain.listen === 80 || domain.listen === 443 ? "" : `:${domain.listen}`;
    return `${domain.listen === 443 ? "https" : "http"}://${domain.name}${port}`;
}

/** The log stream path of one process. */
export function logPathOf(proc) {
    if (proc.supervisor === "pm2") return `__pm2__:${proc.user}|${proc.name}`;
    if (proc.supervisor === "systemd") return `__unit__:${proc.name}`;
    if (proc.supervisor === "docker") return `__docker__:${proc.name}`;
    return null;
}

/** Keys a front-end build bakes in: changing them needs a rebuild. */
export const isBuildKey = (key) => /^(VITE_|REACT_APP_|NEXT_PUBLIC_)/.test(key);

/** The PM2 services of an app deployed from here, by their manifest names. */
export function serviceNames(app) {
    return app.procs
        .filter((p) => p.supervisor === "pm2" && p.name.startsWith(`${app.name}-`))
        .map((p) => p.name.slice(app.name.length + 1));
}

/** Start, stop, restart or delete one process, whatever runs it. */
export function controlProc(app, proc, action) {
    if (proc.supervisor === "systemd") {
        return call("service_action", { init: "systemd", name: proc.name, action });
    }
    const managed = app.managed && proc.supervisor === "pm2" && proc.name.startsWith(`${app.name}-`) && !proc.user;
    return call("app_control", {
        request: {
            kind: managed ? "managed" : proc.supervisor === "docker" ? "docker" : "pm2",
            action,
            names: [managed ? proc.name.slice(app.name.length + 1) : proc.name],
            user: proc.user,
            app: managed ? app.name : "",
        },
    });
}
