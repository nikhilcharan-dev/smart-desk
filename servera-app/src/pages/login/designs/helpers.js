export const DESIGNS = [
    { id: "classic", label: "Classic" },
    { id: "spotlight", label: "Spotlight" },
    { id: "workspace", label: "Workspace" },
    { id: "constellation", label: "Constellation" },
];

/* Subsequence match with a bonus for prefix / word-start / contiguous hits.
   Returns 0 for no match, higher is better. */
export function fuzzyScore(text, query) {
    const t = (text || "").toLowerCase();
    const q = query.toLowerCase().trim();
    if (!q) return 1;
    const direct = t.indexOf(q);
    if (direct === 0) return 100 - Math.min(t.length, 50) * 0.1;
    if (direct > 0) return 70 - direct * 0.2;
    let ti = 0, score = 0, streak = 0;
    for (const ch of q) {
        const found = t.indexOf(ch, ti);
        if (found === -1) return 0;
        streak = found === ti ? streak + 1 : 0;
        score += 1 + streak;
        ti = found + 1;
    }
    return Math.min(40, score);
}

export function searchProfiles(profiles, query) {
    const q = query.trim();
    if (!q) return profiles;
    return profiles
        .map(p => {
            const s = Math.max(
                fuzzyScore(p.name, q) * 1.2,
                fuzzyScore(p.ip, q),
                fuzzyScore(p.user, q) * 0.8,
                fuzzyScore((p.tags || []).join(" "), q) * 0.8,
            );
            return { p, s };
        })
        .filter(x => x.s > 0)
        .sort((a, b) => b.s - a.s)
        .map(x => x.p);
}

/* "user@host", "user@host:2222", "host.example.com", "10.0.0.5:22" */
export function parseQuickTarget(raw) {
    const s = (raw || "").trim();
    if (!s || /\s/.test(s)) return null;
    const m = s.match(/^(?:([\w.-]+)@)?([A-Za-z0-9.-]+|\[[0-9a-fA-F:]+\])(?::(\d{1,5}))?$/);
    if (!m) return null;
    const [, user, host, port] = m;
    const looksLikeHost = !!user || host.includes(".") || /^\d+$/.test(host.replace(/\./g, ""));
    if (!looksLikeHost) return null;
    return { user: user || "", ip: host, port: port || "22" };
}

export function formatAgo(ts) {
    if (!ts) return null;
    const ms = ts < 1e12 ? ts * 1000 : ts;
    const diff = Date.now() - ms;
    if (!Number.isFinite(diff) || diff < 0) return null;
    const min = Math.floor(diff / 60000);
    if (min < 1) return "just now";
    if (min < 60) return `${min}m ago`;
    const hr = Math.floor(min / 60);
    if (hr < 24) return `${hr}h ago`;
    const day = Math.floor(hr / 24);
    if (day < 30) return `${day}d ago`;
    return new Date(ms).toLocaleDateString();
}

/* How a profile reaches its host, for chips / map edges. */
export function routeOf(profile, gateways) {
    if (profile.proxy_jump) {
        const hit = gateways.find(g => g.p.ip && profile.proxy_jump.includes(g.p.ip));
        return { kind: "jump", via: hit || null, label: "ProxyJump" };
    }
    if (profile.wg_mode === "always") {
        const hit = gateways.find(g => g.isWg);
        return { kind: "wg", via: hit || null, label: "WireGuard" };
    }
    return { kind: "direct", via: null, label: "Direct" };
}

export function visibleTags(profile) {
    return (profile.tags || []).filter(t => t !== "gateway");
}

export function tunnelLabel(t) {
    return t.tunnel_type === "remote" ? "Remote forward" : t.tunnel_type === "dynamic" ? "SOCKS proxy" : "Local tunnel";
}

export function tunnelDetail(t) {
    return t.tunnel_type === "dynamic" ? `Port ${t.local_port}` : `${t.local_port} to ${t.remote_host}:${t.remote_port}`;
}
