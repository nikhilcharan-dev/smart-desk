import { listen } from "@tauri-apps/api/event";
import { useEffect, useState } from "react";

import { MAIN_SESSION_ID } from "../../utils/terminal";

const ERROR_PATTERNS = [
    /bash: .+: command not found/i,
    /Permission denied/i,
    /Error: .+/i,
    /fatal: .+/i,
    /Traceback \(most recent call last\):/i,
    /SyntaxError: .+/i,
    /No such file or directory/i,
    /git: '.+' is not a git command/i, // Added git specific pattern
    /npm ERR!/i,
    /node:.+ error/i,
    /ModuleNotFoundError/i,
    /ImportError/i
];

/**
 * Watches the main terminal's output for errors, with a rolling buffer. Stamps
 * `lastOutputAtRef` on every chunk, which is what tells a running command from a
 * stalled one.
 */
export function useTerminalErrorWatch(lastOutputAtRef) {
    const [detectedError, setDetectedError] = useState(null); // { message, type }

    useEffect(() => {
        let unlisten;
        let cancelled = false;
        // `cancelled` closes the gap between registering the listener and the
        // promise resolving: an unmount in that window used to leave `unlisten`
        // undefined, so the handler stayed attached for the rest of the session.
        const bufferRef = { text: "" };
        const bufferTimeoutRef = { current: null };

        const checkBufferForErrors = () => {
            const output = bufferRef.text;
            for (const pattern of ERROR_PATTERNS) {
                if (pattern.test(output)) {
                    const match = output.match(pattern);
                    setDetectedError({
                        message: match[0].trim(),
                        type: "terminal_error",
                        timestamp: Date.now()
                    });

                    // Clear error suggestion after 15 seconds
                    setTimeout(() => setDetectedError(prev =>
                        (prev && Date.now() - prev.timestamp >= 14000) ? null : prev
                    ), 15000);

                    // Reset buffer after detection to avoid duplicate triggers
                    bufferRef.text = "";
                    break;
                }
            }
        };

        listen(`ssh-output:${MAIN_SESSION_ID}`, (event) => {
            const chunk = event.payload;
            bufferRef.text += chunk;
            // Liveness signal for the exit-code poller: a command that is still
            // printing is still working, however long it takes.
            lastOutputAtRef.current = Date.now();

            // Keep buffer size manageable (last 2000 chars)
            if (bufferRef.text.length > 2000) {
                bufferRef.text = bufferRef.text.slice(-2000);
            }

            // Debounce error checking to handle fragmented output
            if (bufferTimeoutRef.current) clearTimeout(bufferTimeoutRef.current);
            bufferTimeoutRef.current = setTimeout(() => {
                checkBufferForErrors();
            }, 300); // Wait for potential follow-up chunks
        }).then(f => { if (cancelled) f(); else unlisten = f; });

        return () => {
            cancelled = true;
            if (unlisten) unlisten();
            if (bufferTimeoutRef.current) clearTimeout(bufferTimeoutRef.current);
        };
    }, [lastOutputAtRef]);

    const clearError = () => setDetectedError(null);

    return [detectedError, clearError];
}
