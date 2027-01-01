import { useEffect, useRef } from "react";

import { isVaultShortcut, isSplitTerminalShortcut, isCloseSplitShortcut } from "../utils/shortcuts";

/**
 * Global listeners: Command Palette (Ctrl+K), Quick Vault (Ctrl+Shift+S), Split
 * Terminal (Alt+T / Alt+W). The only place these act: terminals just swallow
 * them (see utils/shortcuts.js).
 *
 * The listeners are added once; the handlers are read through a ref, so they
 * may change from render to render.
 */
export function useGlobalShortcuts(handlers) {
    const handlersRef = useRef(handlers);
    useEffect(() => {
        handlersRef.current = handlers;
    });

    useEffect(() => {
        const handleKeyDown = (e) => {
            if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') {
                e.preventDefault();
                handlersRef.current.toggleCommandPalette();
            }
            if (isVaultShortcut(e)) {
                e.preventDefault();
                handlersRef.current.toggleQuickVault();
            }
            if (isSplitTerminalShortcut(e)) {
                e.preventDefault();
                handlersRef.current.openSplit();
            }
            if (isCloseSplitShortcut(e)) {
                e.preventDefault();
                handlersRef.current.closeSplit();
            }
        };
        const handleOpenVaultEvent = (e) => handlersRef.current.openQuickVault(e.detail?.sessionId);
        const handleOpenSplitEvent = () => handlersRef.current.openSplit();
        window.addEventListener('keydown', handleKeyDown);
        window.addEventListener('open-quick-vault', handleOpenVaultEvent);
        window.addEventListener('open-split-terminal', handleOpenSplitEvent);
        return () => {
            window.removeEventListener('keydown', handleKeyDown);
            window.removeEventListener('open-quick-vault', handleOpenVaultEvent);
            window.removeEventListener('open-split-terminal', handleOpenSplitEvent);
        };
    }, []);
}
