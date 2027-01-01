import { Copy, Play } from "lucide-react";

/** A reply, with its bash blocks given Copy and Run buttons. */
export default function AiMessage({ content, onRun, onCopy }) {
    const parts = content.split(/(```(?:bash|sh)?\s*\n[\s\S]*?```)/g);
    return parts.map((part, i) => {
        if (part.startsWith("```")) {
            const code = part.replace(/```(?:bash|sh)?|```/g, "").trim();
            return (
                <div key={i} className="op-code-block">
                    <div className="op-code-header">
                        <span>BASH</span>
                        <div className="op-code-actions">
                            <button className="op-icon-btn" onClick={() => onCopy(code)}><Copy size={10} /></button>
                            <button className="op-icon-btn run" onClick={() => onRun(code, "snippet")}><Play size={10} /> Run</button>
                        </div>
                    </div>
                    <pre className="op-code-content">{code}</pre>
                </div>
            );
        }
        return <span key={i} style={{ whiteSpace: "pre-wrap" }}>{part}</span>;
    });
}
