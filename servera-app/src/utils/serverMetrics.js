import { useSyncExternalStore } from "react";

// The System Monitor view publishes its latest numbers here for the top bar. A store of
// its own, so a new sample re-renders the bar and not the whole app.
let current = null;
const listeners = new Set();

export function publishMetrics(next) {
    current = next;
    listeners.forEach((notify) => notify());
}

const subscribe = (notify) => {
    listeners.add(notify);
    return () => listeners.delete(notify);
};

export const useServerMetrics = () => useSyncExternalStore(subscribe, () => current);
