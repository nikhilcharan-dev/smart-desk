import { invoke } from "@tauri-apps/api/core";
import { useState } from "react";
import { Code2, Loader2, X } from "lucide-react";

import { useConnection } from "../../context/connection";
import { MAIN_SESSION_ID } from "../../utils/terminal";

/**
 * Launches local VS Code Desktop over Remote-SSH, rooted at this session's
 * current remote directory — the VM never needs a public IP, VS Code connects
 * over the same SSH credentials Servera already has.
 */
export default function VsCodeButton() {
    const { profileId } = useConnection();
    const [busy, setBusy] = useState(false);
    const [status, setStatus] = useState(null); // { type: "error"|"info", message }

    const openVsCode = async () => {
        if (!profileId) {
            setStatus({ type: "error", message: "Save this connection as a profile first to use VS Code Tunnel." });
            return;
        }
        setBusy(true);
        setStatus(null);
        try {
            const hasCli = await invoke("check_vscode_cli");
            if (!hasCli) {
                setStatus({ type: "error", message: "VS Code not found on this machine. Install VS Code Desktop, or use Cloud Browser instead." });
                return;
            }
            const installed = await invoke("ensure_remote_ssh_extension");
            if (installed) {
                setStatus({ type: "info", message: "Installed the Remote-SSH extension…" });
            }

            let remotePath = "~";
            try {
                const pwdOut = await invoke("exec_ssh_command", { sessionId: MAIN_SESSION_ID, readOnly: true, command: "pwd" });
                const trimmed = String(pwdOut || "").trim();
                if (trimmed) remotePath = trimmed;
            } catch { /* fall back to home dir */ }

            const alias = await invoke("ensure_ssh_config_host", { profileId });
            await invoke("open_vscode_remote", { alias, path: remotePath });
            setStatus(null);
        } catch (err) {
            setStatus({ type: "error", message: String(err) });
        } finally {
            setBusy(false);
        }
    };

    return (
        <div className="op-popover-anchor">
            <button
                className="op-icon-btn"
                onClick={openVsCode}
                title="Open VS Code here via Remote-SSH"
                disabled={busy}
            >
                {busy ? <Loader2 size={14} className="animate-spin" /> : <Code2 size={14} />}
            </button>
            {status && (
                <div className={`op-status-popover ${status.type}`}>
                    <span>{status.message}</span>
                    <button className="op-icon-btn" onClick={() => setStatus(null)} title="Dismiss">
                        <X size={12} />
                    </button>
                </div>
            )}
        </div>
    );
}
