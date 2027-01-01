import { invoke } from "@tauri-apps/api/core";
import { useCallback, useEffect, useRef, useState } from "react";

import { MAIN_SESSION_ID } from "../../utils/terminal";

// A running command is judged by silence, not by elapsed time: as long as it
// keeps printing to the PTY it may run as long as it likes. Only this much
// output-free time counts as a stall.
export const STALL_IDLE_MS = 10 * 60 * 1000;
// Absolute ceiling so a chain can never poll forever.
const HARD_TIMEOUT_MS = 6 * 60 * 60 * 1000;
export const MAX_RETRIES = 3;

// The timeline with one command of one plan changed.
function withCommand(timeline, planIdx, cmdIdx, change) {
    const next = [...timeline];
    const plan = { ...next[planIdx], commands: [...next[planIdx].commands] };
    plan.commands[cmdIdx] = { ...plan.commands[cmdIdx], ...change };
    next[planIdx] = plan;
    return next;
}

/** Edits the command plans in the timeline, and runs them one command at a time. */
export function usePlanExecution({
    timeline, setTimeline, sendToAI, getTerminalContext, recordExecutedCommand, lastOutputAtRef,
}) {
    const [executingPlanIdx, setExecutingPlanIdx] = useState(-1); // Which timeline plan is executing
    const chainRef = useRef(false);
    const executeCommandAtRef = useRef(null);
    const retryCountRef = useRef(0);
    const timelineRef = useRef([]); // mirrors `timeline` so the exec chain always reads live state

    useEffect(() => {
        timelineRef.current = timeline;
    }, [timeline]);

    /**
     * Poll for command exit code via a temp file.
     * Uses exec_ssh_command (separate SSH channel) to read the file,
     * completely bypassing noisy PTY output parsing.
     */
    const pollExitCode = useCallback(async (execId) => {
        const rcFile = `/tmp/.opspilot_rc_${execId}`;
        const startTime = Date.now();
        let delay = 500; // start fast, then slow down

        // Count the dispatch itself as activity so a command that takes a while
        // to print its first line isn't judged idle straight away.
        lastOutputAtRef.current = Date.now();

        while (chainRef.current) {
            await new Promise(r => setTimeout(r, delay));
            delay = Math.min(delay + 250, 2000); // ramp up to 2s

            try {
                const result = await invoke("exec_ssh_command", {
                    sessionId: MAIN_SESSION_ID, readOnly: true,
                    command: `cat ${rcFile} 2>/dev/null`,
                });
                const trimmed = result.trim();
                if (trimmed !== "" && /^\d+$/.test(trimmed)) {
                    // Clean up temp file in background
                    invoke("exec_ssh_command", {
                        sessionId: MAIN_SESSION_ID, readOnly: true,
                        command: `rm -f ${rcFile}`,
                    }).catch(() => { });
                    return { code: parseInt(trimmed, 10), timedOut: false };
                }
            } catch {
                // File doesn't exist yet or channel busy — keep polling
            }

            // Give up on silence, not on elapsed time. The previous fixed 2-minute
            // budget failed any build, package install or migration that ran longer
            // than that — the command kept going and succeeded, but the chain had
            // already marked it timed out and stopped, so nothing auto-ran next.
            const idleFor = Date.now() - lastOutputAtRef.current;
            if (idleFor > STALL_IDLE_MS || Date.now() - startTime > HARD_TIMEOUT_MS) break;
        }

        // Stalled or cancelled
        invoke("exec_ssh_command", {
            sessionId: MAIN_SESSION_ID, readOnly: true,
            command: `rm -f ${rcFile}`,
        }).catch(() => { });
        return { code: -1, timedOut: true };
    }, [lastOutputAtRef]);

    const executeCommandAt = useCallback(async (planIdx, cmdIdx) => {
        if (!chainRef.current) return;

        // Skip disabled commands and find next enabled one
        // Read from the ref (not the `timeline` closure) so edits/toggles made
        // to the plan mid-run are honored on the next step instead of being
        // silently overridden by a stale snapshot from when the chain started.
        const plan = timelineRef.current[planIdx];
        let idx = cmdIdx;
        // Blank commands are skipped alongside disabled ones — an empty brace
        // group is a shell syntax error, which would break the whole chain.
        while (idx < plan.commands.length
            && (!plan.commands[idx].enabled || !plan.commands[idx].text.trim())) {
            const skipped = idx;
            setTimeline(prev => withCommand(prev, planIdx, skipped, { status: "skipped" }));
            idx++;
        }
        if (idx >= plan.commands.length) {
            chainRef.current = false;
            setExecutingPlanIdx(-1);
            return;
        }

        // Mark current command as running
        setTimeline(prev => withCommand(prev, planIdx, idx, { status: "running" }));

        const cmd = plan.commands[idx];
        const startTime = Date.now();
        const execId = Date.now().toString(36) + Math.random().toString(36).slice(2, 6);
        const rcFile = `/tmp/.opspilot_rc_${execId}`;

        // Track in Command History as running
        recordExecutedCommand({
            id: execId,
            command: cmd.text,
            status: "running",
            source: "plan",
        });

        // Wrap the command in a brace group and put the exit-code capture on the
        // group's closing line:
        //
        //     {
        //     <cmd.text>
        //     }; echo $? > <rcFile>
        //
        // cmd.text still occupies whole lines of its own, so trailing `#`
        // comments and heredocs/multi-line scripts stay intact — the reason the
        // capture was previously sent as a separate write.
        //
        // The difference is that the shell now parses the *entire* construct
        // before it runs anything, so nothing of ours is left sitting in the tty
        // input buffer. Sent as two separate lines, the `echo $?` line waited in
        // that buffer and was swallowed by any command that reads stdin — a sudo
        // password prompt, `apt` asking a config question, `docker run -i`. The
        // rc file was then never written, the poller ran out its budget, and the
        // chain stopped even though the command itself had succeeded.
        //
        // A brace group is not a subshell, so `cd` and other state changes still
        // affect the session exactly as before.
        await invoke("send_ssh_input", {
            sessionId: MAIN_SESSION_ID,
            input: `{\n${cmd.text}\n}; echo $? > ${rcFile}\n`,
        });

        // Poll exit code via separate SSH channel (no PTY noise)
        const { code, timedOut } = await pollExitCode(execId);

        if (!chainRef.current) return;

        const duration = ((Date.now() - startTime) / 1000).toFixed(1);
        const hasError = timedOut || (code !== 0);

        if (hasError) {
            const exitCode = timedOut ? -1 : code;
            recordExecutedCommand({
                id: execId,
                command: cmd.text,
                status: "failed",
                exitCode,
                duration,
                source: "plan",
            });
            setTimeline(prev => withCommand(prev, planIdx, idx, { status: "failed", exitCode, duration }));

            // Auto-troubleshoot: ask AI for a fix
            if (retryCountRef.current < MAX_RETRIES) {
                retryCountRef.current++;
                chainRef.current = false;
                setExecutingPlanIdx(-1);

                // Wait for PTY to flush the error output so it gets captured
                await new Promise(r => setTimeout(r, 800));

                const termOutput = getTerminalContext();
                const errorMsg = timedOut
                    ? `Command produced no output for ${STALL_IDLE_MS / 60000} minutes and was treated as stalled: \`${cmd.text}\``
                    : `Command failed (exit code ${exitCode}): \`${cmd.text}\``;

                setTimeline(prev => [...prev, {
                    type: "error_recovery",
                    failedCommand: cmd.text,
                    exitCode,
                    timedOut,
                    retryNum: retryCountRef.current,
                }]);

                sendToAI(
                    `${errorMsg}\n\nTerminal output:\n\`\`\`\n${termOutput}\n\`\`\`\n\nPlease analyze the error and provide a fix as a command plan. Retry ${retryCountRef.current}/${MAX_RETRIES}.`,
                    false
                );
            } else {
                chainRef.current = false;
                setExecutingPlanIdx(-1);
                setTimeline(prev => [...prev, {
                    type: "ai_message",
                    content: `Max retries (${MAX_RETRIES}) reached for command: \`${cmd.text}\`. Execution stopped.`,
                }]);
            }
        } else {
            // Success — mark completed and proceed to next command
            recordExecutedCommand({
                id: execId,
                command: cmd.text,
                status: "completed",
                exitCode: 0,
                duration,
                source: "plan",
            });
            setTimeline(prev => withCommand(prev, planIdx, idx, { status: "completed", exitCode: 0, duration }));

            retryCountRef.current = 0;
            setTimeout(() => {
                if (chainRef.current) {
                    executeCommandAtRef.current?.(planIdx, idx + 1);
                }
            }, 300);
        }
    }, [pollExitCode, setTimeline, sendToAI, getTerminalContext, recordExecutedCommand]);

    // The chain is driven through a ref so each step runs the current
    // executeCommandAt rather than the one captured when Approve All was
    // clicked — otherwise every step after the first ran against a stale
    // sendToAI/session snapshot from the render that started the chain.
    useEffect(() => {
        executeCommandAtRef.current = executeCommandAt;
    }, [executeCommandAt]);

    // A chain outliving its component would keep polling a session that is gone
    // (e.g. after logout), so stop it when OpsPilot unmounts.
    useEffect(() => () => { chainRef.current = false; }, []);

    const approveAndExecute = useCallback((planIndex) => {
        const entry = timelineRef.current[planIndex];
        if (!entry || entry.type !== "plan") return;

        setExecutingPlanIdx(planIndex);
        retryCountRef.current = 0;
        chainRef.current = true;

        // Reset pipefail state for this shell so a failed command inside a
        // pipeline (e.g. `curl ... | bash`) can't masquerade as success.
        invoke("send_ssh_input", {
            sessionId: MAIN_SESSION_ID,
            input: "set -o pipefail\n",
        }).catch(() => { });

        executeCommandAtRef.current?.(planIndex, 0);
    }, []);

    const cancelExecution = () => {
        chainRef.current = false;
        setExecutingPlanIdx(-1);
    };

    const rejectPlan = (planIdx) => {
        setTimeline(prev => prev.filter((_, i) => i !== planIdx));
    };

    const toggleCommand = (planIdx, cmdIdx) => {
        setTimeline(prev => withCommand(prev, planIdx, cmdIdx, { enabled: !prev[planIdx].commands[cmdIdx].enabled }));
    };

    const removeCommand = (planIdx, cmdIdx) => {
        setTimeline(prev => {
            const next = [...prev];
            const plan = { ...next[planIdx], commands: [...next[planIdx].commands] };
            plan.commands.splice(cmdIdx, 1);
            next[planIdx] = plan;
            return next;
        });
    };

    const startEditCommand = (planIdx, cmdIdx) => {
        setTimeline(prev => withCommand(prev, planIdx, cmdIdx, { editing: true }));
    };

    const finishEditCommand = (planIdx, cmdIdx, text) => {
        setTimeline(prev => withCommand(prev, planIdx, cmdIdx, { text, editing: false }));
    };

    return {
        executingPlanIdx, approveAndExecute, cancelExecution, rejectPlan,
        toggleCommand, removeCommand, startEditCommand, finishEditCommand,
    };
}
