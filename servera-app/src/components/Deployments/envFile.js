// Editing a .env file without losing its comments, order or quoting.

const PAIR = /^(\s*(?:export\s+)?)([A-Za-z_][A-Za-z0-9_.-]*)(\s*=\s*)(.*)$/;

/** One row per line: `{ key, value, ... }` for a variable, `{ raw }` otherwise. */
export function parseEnv(text) {
    return text.replace(/\r\n/g, "\n").split("\n").map((line, id) => {
        const m = line.match(PAIR);
        if (!m) return { id, raw: line };
        const [, prefix, key, eq, rest] = m;
        const quote = rest.length > 1 && (rest[0] === '"' || rest[0] === "'") && rest.endsWith(rest[0]) ? rest[0] : "";
        return { id, prefix, key, eq, quote, value: quote ? rest.slice(1, -1) : rest };
    });
}

function formatRow(row) {
    if (row.key === undefined) return row.raw;
    let { quote } = row;
    // A new value with spaces or a # would be cut short without quotes.
    if (!quote && /(^\s|\s$|\s#)/.test(row.value)) quote = '"';
    return `${row.prefix}${row.key}${row.eq}${quote}${row.value}${quote}`;
}

export function formatEnv(rows) {
    const text = rows.map(formatRow).join("\n");
    return text === "" || text.endsWith("\n") ? text : `${text}\n`;
}

export function newRow(id, key, value) {
    return { id, prefix: "", key, eq: "=", quote: "", value };
}

/** Drop `KEY=` lines left blank, which would override the app's own defaults. */
export function withoutBlanks(text) {
    return text.split("\n").filter((line) => !/^\s*[A-Za-z_][A-Za-z0-9_.-]*\s*=\s*$/.test(line)).join("\n");
}

/** Set `key`, replacing its line or adding one. */
export function setEnvValue(text, key, value) {
    const rows = parseEnv(text.replace(/\n+$/, ""));
    const at = rows.findIndex((r) => r.key === key);
    if (at >= 0) rows[at] = { ...rows[at], value };
    else if (rows.length === 1 && rows[0].raw === "") rows[0] = newRow(0, key, value);
    else rows.push(newRow(rows.length, key, value));
    return formatEnv(rows);
}
