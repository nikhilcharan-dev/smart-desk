import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import "@xterm/xterm/css/xterm.css";

import { MAIN_SESSION_ID, fitAndResize, followSize } from "../utils/terminal";
import { enableGpuRenderer, predictEcho } from "../utils/terminalSpeed";
import { isAppShortcut, acceptTerminalPastes } from "../utils/shortcuts";
import { TERMINAL_THEMES } from "../utils/terminalThemes";

// Matches "localhost:PORT" / "127.0.0.1:PORT" printed by dev servers in
// terminal output, so they can be forwarded and opened in Cloud Browser.
const LOCAL_LINK_RE = /\b(?:localhost|127\.0\.0\.1):(\d{2,5})\b/g;

const themeFor = (id) => TERMINAL_THEMES.find((t) => t.id === id)?.theme ?? TERMINAL_THEMES[0].theme;

/**
 * The drawer's primary xterm: it exists for as long as the app is connected and
 * is never re-created by a tab switch, so running work is not lost. Attach
 * `terminalRef` to the element it draws into.
 *
 * `onLocalPort` is what a click on a printed localhost link does.
 */
export function useMainTerminal(connected, onLocalPort) {
    const terminalRef = useRef(null);
    const xtermRef = useRef(null);
    const fitAddonRef = useRef(null);

    const [themeId, setThemeId] = useState(() => localStorage.getItem("term_theme") || "hacker");
    const themeIdRef = useRef(themeId);
    useEffect(() => {
        themeIdRef.current = themeId;
    }, [themeId]);

    // The terminal registers its link handler once, so it calls through a ref.
    const onLocalPortRef = useRef(onLocalPort);
    useEffect(() => {
        onLocalPortRef.current = onLocalPort;
    }, [onLocalPort]);

    useEffect(() => {
        if (!connected) return;

        const term = new Terminal({
            cursorBlink: true,
            fontFamily: "JetBrains Mono, monospace",
            fontSize: 14,
            theme: themeFor(themeIdRef.current),
            allowProposedApi: true, // decorations, for predictEcho
        });
        const echo = predictEcho(term);

        const fitAddon = new FitAddon();
        term.loadAddon(fitAddon);
        fitAddonRef.current = fitAddon;

        setTimeout(() => {
            if (terminalRef.current) {
                term.open(terminalRef.current);
                enableGpuRenderer(term);
            }
        }, 10);

        const handleResize = () => {
            if (!fitAddonRef.current || !xtermRef.current) return;
            fitAndResize(fitAddonRef.current, MAIN_SESSION_ID);
        };

        setTimeout(handleResize, 200);
        window.addEventListener("resize", handleResize);
        window.addEventListener("focus", handleResize);

        const stopFollowing = terminalRef.current
            ? followSize(terminalRef.current, term, fitAddon, MAIN_SESSION_ID)
            : null;

        term.onData(data => {
            echo.input(data);
            invoke("send_ssh_input", { sessionId: MAIN_SESSION_ID, input: data });
        });

        // Clipboard integration: Ctrl+C copies selection (no SIGINT), Ctrl+V pastes
        term.attachCustomKeyEventHandler((e) => {
            if (e.type !== 'keydown') return true;

            // Vault / split shortcuts: keep them from the shell and let the
            // window listener act on them, once.
            if (isAppShortcut(e)) return false;

            const ctrl = e.ctrlKey || e.metaKey;
            if (!ctrl) return true;

            // Ctrl+C with active selection → copy, don't send SIGINT
            if (e.key === 'c' && !e.shiftKey && term.hasSelection()) {
                navigator.clipboard.writeText(term.getSelection()).catch(() => {});
                return false;
            }
            // Ctrl+Shift+C → copy selection (always)
            if (e.key === 'C' && e.shiftKey) {
                if (term.hasSelection()) {
                    navigator.clipboard.writeText(term.getSelection()).catch(() => {});
                }
                return false;
            }
            // Ctrl+V / Ctrl+Shift+V → paste from clipboard into terminal
            if (e.key === 'v' || e.key === 'V') {
                e.preventDefault();
                navigator.clipboard.readText().then(text => {
                    if (!text) return;
                    echo.input(text);
                    invoke("send_ssh_input", { sessionId: MAIN_SESSION_ID, input: text });
                }).catch(() => {});
                return false;
            }
            return true;
        });

        xtermRef.current = term;

        // Detect "localhost:PORT" / "127.0.0.1:PORT" in terminal output and
        // make it clickable — activating it auto-forwards the port and opens
        // it in Cloud Browser (see usePortForward).
        term.registerLinkProvider({
            provideLinks(bufferLineNumber, callback) {
                const line = term.buffer.active.getLine(bufferLineNumber - 1);
                if (!line) { callback(undefined); return; }
                const text = line.translateToString(true);
                const links = [];
                LOCAL_LINK_RE.lastIndex = 0;
                let match;
                while ((match = LOCAL_LINK_RE.exec(text)) !== null) {
                    const port = parseInt(match[1], 10);
                    links.push({
                        range: {
                            start: { x: match.index + 1, y: bufferLineNumber },
                            end: { x: match.index + match[0].length + 1, y: bufferLineNumber },
                        },
                        text: match[0],
                        activate: () => onLocalPortRef.current(port),
                    });
                }
                callback(links.length ? links : undefined);
            },
        });

        // Single SSH output listener — shared with SmartTerminal via xtermRef
        let unlisten;
        let cancelled = false;
        // `cancelled` closes the gap between registering the listener and the
        // promise resolving: an unmount in that window used to leave `unlisten`
        // undefined, so the handler stayed attached for the rest of the session.
        listen(`ssh-output:${MAIN_SESSION_ID}`, e => {
            xtermRef.current?.write(e.payload, echo.settle);
        }).then(fn => { if (cancelled) fn(); else unlisten = fn; });

        const stopPastes = acceptTerminalPastes(term, MAIN_SESSION_ID);

        return () => {
            window.removeEventListener("resize", handleResize);
            window.removeEventListener("focus", handleResize);
            stopFollowing?.();
            echo.dispose();
            stopPastes();
            cancelled = true;
            if (unlisten) unlisten();
            term.dispose();
            fitAddonRef.current = null;
        };
    }, [connected]);

    // Apply terminal theme dynamically when changed
    useEffect(() => {
        localStorage.setItem("term_theme", themeId);
        const t = TERMINAL_THEMES.find(t => t.id === themeId);
        if (t && xtermRef.current) {
            xtermRef.current.options.theme = t.theme;
        }
    }, [themeId]);

    const theme = useMemo(() => themeFor(themeId), [themeId]);

    // Fits the terminal to its box once the layout has had `delay` ms to settle.
    const refit = useCallback((delay) => {
        if (fitAddonRef.current) {
            setTimeout(() => fitAndResize(fitAddonRef.current, MAIN_SESSION_ID), delay);
        }
    }, []);

    const dispose = useCallback(() => {
        xtermRef.current?.dispose();
        xtermRef.current = null;
    }, []);

    return { terminalRef, xtermRef, themeId, setThemeId, theme, refit, dispose };
}
