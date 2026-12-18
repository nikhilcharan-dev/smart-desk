import { useCallback, useRef, useState } from "react";
import { usePolling } from "../../hooks/usePolling";
import { call } from "./api";

export const STATUS_WORD = {
    never: "Never deployed",
    queued: "Starting",
    running: "Deploying",
    succeeded: "Deployed",
    failed: "Failed",
    interrupted: "Interrupted",
};
export const inProgress = (status) => status?.state === "queued" || status?.state === "running";

/** Polls a deploy until it ends. */
export function useDeployStatus(app, active, onFinished) {
    const [status, setStatus] = useState(null);
    const [watching, setWatching] = useState(true);
    // Whether the deploy being watched has yet to be reported as ended.
    const pendingRef = useRef(true);
    const refresh = useCallback(async () => {
        try {
            const next = await call("deploy_status", { app });
            setStatus(next);
            if (!inProgress(next)) {
                setWatching(false);
                if (pendingRef.current) {
                    pendingRef.current = false;
                    onFinished?.(next);
                }
            }
        } catch {
            setWatching(false);
        }
    }, [app, onFinished]);
    usePolling(refresh, 2000, active && watching);
    /** Call after starting a deploy or rollback. */
    const watch = useCallback(() => {
        pendingRef.current = true;
        setStatus((prev) => ({ releases: [], current: "", ...prev, state: "queued", step: "" }));
        setWatching(true);
    }, []);
    return { status, refresh, watch };
}
