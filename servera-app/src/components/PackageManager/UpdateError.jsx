import { AlertCircle } from "lucide-react";

/*
 * apt reports a failed refresh as one long run of "E:" (errors), "W:" and "N:"
 * (warnings and notes) messages, often hundreds of them. Show the errors, fold
 * the rest away. Text without those markers is shown as it came.
 */
function splitAptOutput(message) {
    const [summary, ...entries] = message.split(/(?:^|\s+)(?=[EWN]: )/);
    const errors = new Set();
    const warnings = new Set();
    for (const entry of entries) {
        (entry.startsWith("E: ") ? errors : warnings).add(entry.slice(3).trim());
    }
    return { summary: summary.trim(), errors: [...errors], warnings: [...warnings] };
}

export default function UpdateError({ message }) {
    const { summary, errors, warnings } = splitAptOutput(message);

    return (
        <div className="pm-alert error" role="alert">
            <AlertCircle size={16} />
            <div className="pm-alert-body">
                {summary && <div className="pm-alert-text">{summary}</div>}
                {errors.length > 0 && (
                    <ul className="pm-alert-list">
                        {errors.map((e) => <li key={e}>{e}</li>)}
                    </ul>
                )}
                {warnings.length > 0 && (
                    <details>
                        <summary>{warnings.length} {warnings.length === 1 ? "warning" : "warnings"}</summary>
                        <ul className="pm-alert-list pm-alert-warnings">
                            {warnings.map((w) => <li key={w}>{w}</li>)}
                        </ul>
                    </details>
                )}
            </div>
        </div>
    );
}
