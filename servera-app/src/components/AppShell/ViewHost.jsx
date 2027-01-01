import { Suspense, useEffect, useState } from "react";
import { RefreshCw } from "lucide-react";

import ErrorBoundary from "../ErrorBoundary";
import { VIEWS } from "./views";

// Only these views mount on connect. Every other view mounts the first time it
// is opened (see the activeView effect) and, once mounted, never unmounts —
// scroll position, filters and open panels survive a tab switch. Their code is
// a React.lazy chunk, so nothing else is parsed or run, and none of their
// mount-time commands (ufw status, ss, docker ps, apt list, ...) reach the
// server, until the user actually opens them.
//
// 'terminal' is in the list deliberately and is never unmounted or gated: the
// shell has to stay alive for the whole login session so in-progress work is
// never lost.
const WARMUP_VIEWS = ["dashboard", "files", "terminal"];
// Only long enough to let the dashboard paint first: commands run side by side,
// so the views do not wait for one another.
const WARMUP_STAGGER_MS = 150;

// Shown while a view's code chunk loads on first visit.
function ViewFallback() {
    return (
        <div style={{ flex: 1, display: "flex", alignItems: "center", justifyContent: "center", color: "var(--text-muted)" }}>
            <RefreshCw size={18} style={{ animation: "spin 1s linear infinite" }} />
        </div>
    );
}

/** Holds the views of one connection: it is unmounted on disconnect. */
export default function ViewHost({ activeView, ...props }) {
    // Which views have been mounted. A view is added when it is first opened
    // and never removed, so its state (scroll position, filters, an open
    // terminal) survives switching away.
    const [mountedViews, setMountedViews] = useState(() => new Set());

    // On connect only the warm views mount, the visible one first.
    useEffect(() => {
        setMountedViews(new Set([WARMUP_VIEWS[0]]));

        const mount = (id) =>
            setMountedViews(prev => (prev.has(id) ? prev : new Set(prev).add(id)));

        const timers = WARMUP_VIEWS.slice(1).map((id, i) =>
            setTimeout(() => mount(id), (i + 1) * WARMUP_STAGGER_MS)
        );
        return () => timers.forEach(clearTimeout);
    }, []);

    // Opening a view mounts it (first visit) right away.
    useEffect(() => {
        setMountedViews(prev => (prev.has(activeView) ? prev : new Set(prev).add(activeView)));
    }, [activeView]);

    return VIEWS.map(({ id, style, render }) => {
        const active = activeView === id;
        return (
            <div key={id} style={{ display: active ? "flex" : "none", flexDirection: "column", ...style }}>
                {mountedViews.has(id) && (
                    <ErrorBoundary>
                        <Suspense fallback={<ViewFallback />}>{render({ ...props, active })}</Suspense>
                    </ErrorBoundary>
                )}
            </div>
        );
    });
}
