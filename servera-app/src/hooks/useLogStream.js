import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { MAIN_SESSION_ID, stripAnsi } from "../utils/terminal";

/**
 * Follow a backend log stream (`start_log_stream`) and hand its lines to
 * `onLines`, a batch at a time.
 *
 * `logPath` is what the backend streams: a file, `__journalctl__`,
 * `__unit__:<service>`, `__docker__:<container>` or `__compose__:<project>`.
 *
 * The stream runs on the PTY of a channel, so lines arrive with `\r\n` and
 * whatever colour codes the command prints, split wherever the transport cut
 * them. Only whole lines are passed on, without the escape codes.
 *
 * It stops when the component unmounts or `logPath` changes, ends on its own
 * when the remote command does, and is suspended while `active` is false (the
 * view is hidden) and resumed when it is shown again, so a forgotten follow
 * never ships output nobody is reading.
 */
export function useLogStream(logPath, onLines, active = true) {
    const [streaming, setStreaming] = useState(false);
    const [error, setError] = useState(null);
    const streamIdRef = useRef(null);
    const unlistenRef = useRef(null);
    const partialRef = useRef("");
    const suspendedRef = useRef(false);
    const onLinesRef = useRef(onLines);
    useEffect(() => {
        onLinesRef.current = onLines;
    });

    const emit = useCallback((text) => {
        const lines = text.split(/\r?\n/).map(stripAnsi).filter((l) => l.trim().length > 0);
        if (lines.length) onLinesRef.current(lines);
    }, []);

    const stop = useCallback(() => {
        const sid = streamIdRef.current;
        streamIdRef.current = null;
        if (unlistenRef.current) {
            unlistenRef.current();
            unlistenRef.current = null;
        }
        if (partialRef.current) {
            emit(partialRef.current);
            partialRef.current = "";
        }
        setStreaming(false);
        if (sid) invoke("stop_log_stream", { streamId: sid }).catch(() => {});
    }, [emit]);

    const start = useCallback(async () => {
        if (streamIdRef.current || !logPath) return;
        const sid = `log-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
        streamIdRef.current = sid;
        partialRef.current = "";
        setError(null);
        setStreaming(true);

        const unlisten = await listen(`log-stream:${sid}`, (event) => {
            if (event.payload === "__EOF__") {
                stop();
                return;
            }
            const text = partialRef.current + event.payload;
            const cut = text.lastIndexOf("\n");
            if (cut === -1) {
                partialRef.current = text;
                return;
            }
            partialRef.current = text.slice(cut + 1);
            emit(text.slice(0, cut));
        });
        // Stopped while the listener was being registered.
        if (streamIdRef.current !== sid) {
            unlisten();
            return;
        }
        unlistenRef.current = unlisten;

        try {
            await invoke("start_log_stream", {
                sessionId: MAIN_SESSION_ID,
                streamId: sid,
                logPath,
                ip: "",
                user: "",
                port: 22,
            });
        } catch (err) {
            if (streamIdRef.current === sid) {
                setError(String(err?.message ?? err));
                stop();
            }
            return;
        }
        // Stopped while the backend was still opening it: its stop found
        // nothing registered yet, so end it now that it is.
        if (streamIdRef.current !== sid) {
            invoke("stop_log_stream", { streamId: sid }).catch(() => {});
        }
    }, [logPath, stop, emit]);

    const toggle = useCallback(() => {
        if (streamIdRef.current) stop();
        else start();
    }, [start, stop]);

    // A new source (or unmount) ends the old stream.
    useEffect(() => {
        return () => {
            suspendedRef.current = false;
            stop();
        };
    }, [logPath, stop]);

    useEffect(() => {
        if (!active && streamIdRef.current) {
            suspendedRef.current = true;
            stop();
        } else if (active && suspendedRef.current) {
            suspendedRef.current = false;
            start();
        }
    }, [active, start, stop]);

    return { streaming, error, start, stop, toggle };
}
