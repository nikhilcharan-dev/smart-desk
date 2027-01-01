import { useCallback, useState } from "react";

import { DEFAULT_SIDEBAR_ITEMS } from "../constants";

// Ids of the sidebar items the user keeps, persisted to localStorage. Any newly
// added DEFAULT_SIDEBAR_ITEMS are merged in, so existing users see new features.
function loadSidebarItems() {
    const allIds = DEFAULT_SIDEBAR_ITEMS.map(i => i.id);
    try {
        const saved = localStorage.getItem('sidebarItems');
        if (saved) {
            const parsed = JSON.parse(saved);
            if (Array.isArray(parsed) && parsed.length > 0) {
                const savedSet = new Set(parsed);
                const missing = allIds.filter(id => !savedSet.has(id));
                if (missing.length > 0) {
                    const merged = [...parsed, ...missing];
                    localStorage.setItem('sidebarItems', JSON.stringify(merged));
                    return merged;
                }
                return parsed;
            }
        }
    } catch { /* ignore parse errors */ }
    return allIds;
}

export function useSidebarItems() {
    const [items, setItems] = useState(loadSidebarItems);
    const save = useCallback((next) => {
        setItems(next);
        localStorage.setItem('sidebarItems', JSON.stringify(next));
    }, []);
    return [items, save];
}
