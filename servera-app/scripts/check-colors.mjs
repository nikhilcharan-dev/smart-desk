// Fails when a colour is written as a hex value outside the design tokens in
// src/index.css. Use a token (var(--border), var(--accent-primary), ...).
//
// Exempt: the files below, whose colours are data rather than theme; terminal
// themes between "colors:off" and "colors:on"; CSS rules for [data-theme];
// and plain black.

import { readdirSync, readFileSync } from "node:fs";
import { join, relative, sep } from "node:path";
import { fileURLToPath } from "node:url";

const SRC = fileURLToPath(new URL("../src", import.meta.url));

const EXEMPT = [
    "index.css", // the tokens
    // xterm themes: xterm draws on a canvas and cannot read CSS variables.
    "components/TermHub/TerminalPane.jsx",
    "components/SmartTerminal/TerminalSplitPane.jsx",
    "utils/terminalSpeed.js",
    // Colours that identify something: profiles, vault categories, file types.
    "components/Vault/VaultManager.jsx",
    "components/Vault/QuickVaultModal.jsx",
    "components/TermHub/KanbanBoard.jsx",
    "components/FileExplorer/GenericFileTree.jsx",
    "components/FileExplorer/ManualDragController.js",
    "pages/login/",
];

const HEX = /(?<![\w&-])#(?:[0-9a-fA-F]{8}|[0-9a-fA-F]{6}|[0-9a-fA-F]{3,4})(?![\w-])/g;
const ALLOWED = new Set(["#000", "#000000"]);

const blank = (text) => text.replace(/[^\n]/g, " ");

// Only declaration values can hold a colour in CSS: this keeps selectors (#root)
// out, and with them the rules of a [data-theme].
function cssValues(text) {
    const values = [];
    const open = [];
    let start = 0;
    const source = text.replace(/\/\*[\s\S]*?\*\//g, blank);
    for (let i = 0; i < source.length; i++) {
        const c = source[i];
        if (c !== "{" && c !== "}" && c !== ";") continue;
        const chunk = source.slice(start, i);
        if (c === "{") {
            open.push(chunk);
        } else {
            const colon = chunk.indexOf(":");
            if (open.length && colon >= 0 && !open.some((s) => s.includes("data-theme"))) {
                values.push({ at: start + colon + 1, text: chunk.slice(colon + 1) });
            }
            if (c === "}") open.pop();
        }
        start = i + 1;
    }
    return values;
}

function scriptValues(text) {
    const source = text.replace(/colors:off[\s\S]*?colors:on/g, blank);
    return [{ at: 0, text: source }];
}

const found = [];
for (const entry of readdirSync(SRC, { recursive: true, withFileTypes: true })) {
    if (!entry.isFile() || !/\.(css|jsx?)$/.test(entry.name)) continue;
    const path = join(entry.parentPath, entry.name);
    const name = relative(SRC, path).split(sep).join("/");
    if (EXEMPT.some((e) => (e.endsWith("/") ? name.startsWith(e) && !name.endsWith(".css") : name === e))) continue;

    const text = readFileSync(path, "utf8");
    for (const value of (name.endsWith(".css") ? cssValues : scriptValues)(text)) {
        for (const match of value.text.matchAll(HEX)) {
            if (ALLOWED.has(match[0].toLowerCase())) continue;
            const line = text.slice(0, value.at + match.index).split("\n").length;
            found.push(`src/${name}:${line}  ${match[0]}`);
        }
    }
}

if (found.length) {
    console.error(found.join("\n"));
    console.error(`\n${found.length} hardcoded colour(s). Use a token from src/index.css.`);
    process.exit(1);
}
