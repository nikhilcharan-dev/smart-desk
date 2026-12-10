/**
 * App-wide keyboard shortcuts that must also work while a terminal has focus.
 *
 * A terminal only swallows these (so they never reach the shell); the window
 * listener in App.jsx is the one place that acts on them. Acting in both
 * places ran a shortcut twice, because a key a terminal handles still bubbles
 * up to the window: the vault opened and the window's toggle shut it again,
 * and Alt+T opened two split terminals.
 */

/** Quick Secrets Vault. Ctrl+Shift+V is paste, so S for secrets. */
export const VAULT_SHORTCUT = "Ctrl+Shift+S";

export const isVaultShortcut = (e) =>
    (e.ctrlKey || e.metaKey) && e.shiftKey && !e.altKey && e.key.toLowerCase() === "s";

export const isSplitTerminalShortcut = (e) =>
    e.altKey && !e.ctrlKey && !e.metaKey && e.key.toLowerCase() === "t";

export const isCloseSplitShortcut = (e) =>
    e.altKey && !e.ctrlKey && !e.metaKey && e.key.toLowerCase() === "w";

/** Any shortcut the window listener handles: a terminal lets these through. */
export const isAppShortcut = (e) =>
    isVaultShortcut(e) || isSplitTerminalShortcut(e) || isCloseSplitShortcut(e);

/**
 * The session of the terminal that has keyboard focus, or null. Every
 * terminal's container carries `data-terminal-session`.
 */
export function focusedTerminalSession() {
    const el = document.activeElement?.closest?.("[data-terminal-session]");
    return el?.dataset.terminalSession ?? null;
}

/** Paste `text` into the terminal showing `sessionId`, as if pasted there. */
export function pasteIntoTerminal(sessionId, text) {
    window.dispatchEvent(new CustomEvent("terminal-paste", { detail: { sessionId, text } }));
}

/**
 * Subscribe `term` (an xterm instance showing `sessionId`) to pasteIntoTerminal.
 * `term.paste` goes through the shell's bracketed-paste mode when it has one,
 * so a multi-line secret is not run line by line. Returns the unsubscribe.
 */
export function acceptTerminalPastes(term, sessionId) {
    const onPaste = (e) => {
        if (e.detail?.sessionId !== sessionId) return;
        term.paste(e.detail.text);
        term.focus();
    };
    window.addEventListener("terminal-paste", onPaste);
    return () => window.removeEventListener("terminal-paste", onPaste);
}
