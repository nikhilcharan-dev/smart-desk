import { X, Loader2, Copy, CheckCircle2, Circle, AlertCircle, Play, StopCircle, Pencil, Trash2, ChevronRight } from "lucide-react";

/**
 * One command plan in the timeline. `plans` is usePlanExecution's result, and
 * `planIdx` this entry's place in the timeline.
 */
export default function PlanEntry({ entry, planIdx, plans, onRunSingle, onCopy }) {
    const isExecuting = plans.executingPlanIdx === planIdx;
    const allDone = entry.commands.every(c => c.status === "completed" || c.status === "skipped");
    const hasFailed = entry.commands.some(c => c.status === "failed");
    const isPending = entry.commands.every(c => c.status === "pending");

    return (
        <div className={`op-plan-card ${isExecuting ? "executing" : ""} ${allDone ? "done" : ""} ${hasFailed ? "has-error" : ""}`}>
            <div className="op-plan-header">
                <div className="op-plan-title">
                    {allDone ? <CheckCircle2 size={16} className="icon-success" /> :
                        hasFailed ? <AlertCircle size={16} className="icon-error" /> :
                            isExecuting ? <Loader2 size={16} className="animate-spin icon-running" /> :
                                <ChevronRight size={16} />}
                    <span>Command Plan ({entry.commands.length} steps)</span>
                </div>
                {isPending && !isExecuting && (
                    <div className="op-plan-actions">
                        <button className="op-btn reject" onClick={() => plans.rejectPlan(planIdx)}>
                            <X size={12} /> Reject
                        </button>
                        <button className="op-btn approve" onClick={() => plans.approveAndExecute(planIdx)}>
                            <Play size={12} /> Approve All
                        </button>
                    </div>
                )}
                {isExecuting && (
                    <button className="op-btn cancel" onClick={plans.cancelExecution}>
                        <StopCircle size={12} /> Cancel
                    </button>
                )}
            </div>

            <div className="op-command-list">
                {entry.commands.map((cmd, cmdIdx) => (
                    <div key={cmdIdx} className={`op-command-item ${cmd.status} ${!cmd.enabled ? "disabled" : ""}`}>
                        <div className="op-cmd-left">
                            {cmd.status === "pending" && !isExecuting && (
                                <button className="op-checkbox" onClick={() => plans.toggleCommand(planIdx, cmdIdx)}>
                                    {cmd.enabled ? <CheckCircle2 size={14} className="icon-check" /> : <Circle size={14} />}
                                </button>
                            )}
                            {cmd.status === "completed" && <CheckCircle2 size={14} className="icon-success" />}
                            {cmd.status === "running" && <Loader2 size={14} className="animate-spin icon-running" />}
                            {cmd.status === "failed" && <AlertCircle size={14} className="icon-error" />}
                            {cmd.status === "skipped" && <Circle size={14} className="icon-skipped" />}
                            {(cmd.status === "pending" && isExecuting) && <Circle size={14} className="icon-pending" />}

                            <div className="op-cmd-content">
                                <span className="op-cmd-number">{cmdIdx + 1}.</span>
                                {cmd.editing ? (
                                    <input
                                        className="op-cmd-edit-input"
                                        defaultValue={cmd.text}
                                        autoFocus
                                        onBlur={e => plans.finishEditCommand(planIdx, cmdIdx, e.target.value)}
                                        onKeyDown={e => {
                                            if (e.key === "Enter") plans.finishEditCommand(planIdx, cmdIdx, e.target.value);
                                            if (e.key === "Escape") plans.finishEditCommand(planIdx, cmdIdx, cmd.text);
                                        }}
                                    />
                                ) : (
                                    <code className="op-cmd-text" title={cmd.text}>{cmd.text}</code>
                                )}
                                {cmd.description && <span className="op-cmd-desc" title={cmd.description}>{cmd.description}</span>}
                            </div>
                        </div>

                        <div className="op-cmd-right">
                            {cmd.duration && <span className="op-cmd-duration">{cmd.duration}s</span>}
                            {cmd.status === "pending" && !isExecuting && (
                                <>
                                    <button className="op-icon-btn" onClick={() => plans.startEditCommand(planIdx, cmdIdx)} title="Edit">
                                        <Pencil size={12} />
                                    </button>
                                    <button className="op-icon-btn" onClick={() => plans.removeCommand(planIdx, cmdIdx)} title="Remove">
                                        <Trash2 size={12} />
                                    </button>
                                    <button className="op-icon-btn run" onClick={() => onRunSingle(cmd.text, "plan")} title="Run individually">
                                        <Play size={12} />
                                    </button>
                                </>
                            )}
                            {(cmd.status === "completed" || cmd.status === "failed") && (
                                <button className="op-icon-btn" onClick={() => onCopy(cmd.text)} title="Copy">
                                    <Copy size={12} />
                                </button>
                            )}
                        </div>
                    </div>
                ))}
            </div>
        </div>
    );
}
