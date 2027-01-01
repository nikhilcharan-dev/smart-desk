import { useState, useRef, useEffect, useCallback } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
    Send, X, Loader2, Sparkles, RotateCcw, AlertCircle, Bot, PlusCircle, PanelLeftOpen, Palette,
} from "lucide-react";
import { MAIN_SESSION_ID } from "../../utils/terminal";
import { useConnection } from "../../context/connection";
import { parsePlan } from "./planParser";
import { useChatSessions } from "./useChatSessions";
import { useCommandRecorder } from "./useCommandRecorder";
import { useTerminalErrorWatch } from "./useTerminalErrorWatch";
import { usePlanExecution, MAX_RETRIES, STALL_IDLE_MS } from "./usePlanExecution";
import PlanEntry from "./PlanEntry";
import AiMessage from "./AiMessage";
import SessionSidebar from "./SessionSidebar";
import QuickTunnelPopover from "./QuickTunnelPopover";
import VsCodeButton from "./VsCodeButton";
import "./SmartTerminal.css";

/* ──────────────────────────────────
   THEMES
   ────────────────────────────────── */

// colors:off (theme swatches)
const THEMES = [
    { id: "github-dark",  name: "GitHub Dark",    swatch: "#0d1117", accent: "#58a6ff" },
    { id: "dracula",      name: "Dracula",         swatch: "#282a36", accent: "#bd93f9" },
    { id: "nord",         name: "Nord",            swatch: "#2e3440", accent: "#88c0d0" },
    { id: "monokai",      name: "Monokai",         swatch: "#272822", accent: "#a6e22e" },
    { id: "solarized",    name: "Solarized Dark",  swatch: "#002b36", accent: "#268bd2" },
    { id: "one-dark",     name: "One Dark",        swatch: "#282c34", accent: "#61afef" },
];
// colors:on

/* ──────────────────────────────────
   SMART TERMINAL COMPONENT
   ────────────────────────────────── */

export default function SmartTerminal({
    xtermRef, onClose, layout: _layout, onLayoutChange: _onLayoutChange,
    onOpenCloudBrowser,
}) {
    const { ip, user, profileId } = useConnection();
    // OpsPilot conversations store real command output from the connected host,
    // so they are scoped per connection the same way LogViewer scopes its tabs.
    // A single global key meant the previous VM's outputs reappeared after
    // logging out and connecting somewhere else.
    const sessionsKey = profileId ? `opspilot_sessions:profile:${profileId}` : `opspilot_sessions:${user}@${ip}`;
    const {
        timeline, setTimeline, sessions, activeSessionId, chatHistoryRef,
        startSession, switchSession, deleteSession, titleSession,
    } = useChatSessions(sessionsKey);

    const [prompt, setPrompt] = useState("");
    const [aiLoading, setAiLoading] = useState(false);
    const [streamBuffer, setStreamBuffer] = useState("");
    // Timestamp of the last byte seen on the PTY. The exit-code poller uses this
    // instead of a fixed wall-clock budget so a genuinely long build/install is
    // never mistaken for a hang.
    const lastOutputAtRef = useRef(Date.now());
    const [detectedError, clearError] = useTerminalErrorWatch(lastOutputAtRef);

    // Auto-scroll
    const timelineEndRef = useRef(null);

    const [sidebarOpen, setSidebarOpen] = useState(false);

    // Theme
    const [themeId, setThemeId] = useState(() => localStorage.getItem("opspilot_theme") || "github-dark");
    const [showThemePicker, setShowThemePicker] = useState(false);

    // Persist theme selection
    useEffect(() => {
        localStorage.setItem("opspilot_theme", themeId);
    }, [themeId]);

    const recordExecutedCommand = useCommandRecorder(profileId
        ? `servera_cmd_history:profile:${profileId}`
        : `servera_cmd_history:${user}@${ip}`);

    useEffect(() => {
        timelineEndRef.current?.scrollIntoView({ behavior: "smooth" });
    }, [timeline, aiLoading, streamBuffer]);

    // Listen for AI stream events
    useEffect(() => {
        let unlistenChunk, unlistenDone;
        let cancelled = false;
        // `cancelled` closes the gap between registering the listener and the
        // promise resolving: an unmount in that window used to leave `unlisten`
        // undefined, so the handler stayed attached for the rest of the session.

        listen("ai-response-chunk", (event) => {
            setStreamBuffer(prev => prev + event.payload);
        }).then(f => { if (cancelled) f(); else unlistenChunk = f; });

        listen("ai-response-done", () => {
            setStreamBuffer(prev => {
                if (prev) {
                    // Finalize: parse plan or create message entry
                    const commands = parsePlan(prev);
                    if (commands) {
                        setTimeline(t => [...t, { type: "plan", commands, rawContent: prev, timestamp: new Date().toLocaleTimeString() }]);
                    } else {
                        setTimeline(t => [...t, { type: "ai_message", content: prev, timestamp: new Date().toLocaleTimeString() }]);
                    }
                    // Add to chat history
                    chatHistoryRef.current.push({ role: "assistant", content: prev });
                }
                setAiLoading(false);
                return "";
            });
        }).then(f => { if (cancelled) f(); else unlistenDone = f; });

        return () => {
            cancelled = true;
            if (unlistenChunk) unlistenChunk();
            if (unlistenDone) unlistenDone();
        };
    }, [chatHistoryRef, setTimeline]);

    // Terminal context capture
    const getTerminalContext = useCallback(() => {
        if (!xtermRef?.current) return "";
        const buffer = xtermRef.current.buffer.active;
        let output = "";
        const start = Math.max(0, buffer.length - 100);
        for (let i = start; i < buffer.length; i++) {
            const line = buffer.getLine(i);
            if (line) output += line.translateToString(true) + "\n";
        }
        return output;
    }, [xtermRef]);

    /* ──── SEND MESSAGE TO AI ──── */
    const sendToAI = useCallback(async (userMessage, addToTimeline = true) => {
        if (aiLoading) return;

        // Capture last 100 lines and strip ANSI codes for AI readability
        const termContext = getTerminalContext().replace(
            // eslint-disable-next-line no-control-regex
            /[\u001b\u009b][[()#;?]*(?:[0-9]{1,4}(?:;[0-9]{0,4})*)?[0-9A-ORZcf-nqry=><]/g,
            ""
        );
        
        const fullPrompt = `TERMINAL_SCREEN_CONTEXT:\n\`\`\`\n${termContext}\n\`\`\`\n\nUSER_REQUEST: ${userMessage}`;

        if (addToTimeline) {
            setTimeline(prev => {
                const next = [...prev, { type: "prompt", text: userMessage, timestamp: new Date().toLocaleTimeString() }];
                
                // Auto-title the session if it's the first message
                const promptCount = next.filter(e => e.type === "prompt").length;
                if (promptCount === 1) {
                    titleSession(userMessage);
                }
                return next;
            });
        }

        chatHistoryRef.current.push({ role: "user", content: fullPrompt });
        setAiLoading(true);
        setStreamBuffer("");
        try {
            // Filter out any system-role entries (e.g. leftover from older
            // versions' localStorage). The backend prepends the configured
            // system prompt on its own — sending a second one here would
            // silently contradict it.
            await invoke("stream_ai_chat", { messages: chatHistoryRef.current.filter(m => m.role !== "system") });
        } catch (err) {
            setTimeline(prev => [...prev, { type: "ai_message", content: `Error: ${err}` }]);
            setAiLoading(false);
        }
    }, [aiLoading, getTerminalContext, titleSession, chatHistoryRef, setTimeline]);

    const handleSend = () => {
        if (!prompt.trim() || aiLoading) return;
        const msg = prompt.trim();
        setPrompt("");
        sendToAI(msg);
    };

    const handleKeyDown = (e) => {
        if (e.key === "Enter" && !e.shiftKey) {
            e.preventDefault();
            handleSend();
        }
    };

    const plans = usePlanExecution({
        timeline, setTimeline, sendToAI, getTerminalContext, recordExecutedCommand, lastOutputAtRef,
    });

    const executeSingleCommand = (code, source = "single") => {
        invoke("send_ssh_input", { sessionId: MAIN_SESSION_ID, input: code + "\n" });
        recordExecutedCommand({
            command: code,
            status: "executed",
            source,
        });
    };

    const copyToClipboard = (text) => {
        navigator.clipboard.writeText(text);
    };

    /* ──── RESET ──── */
    const handleReset = () => {
        plans.cancelExecution();
        xtermRef.current?.clear();
        invoke("send_ssh_input", { sessionId: MAIN_SESSION_ID, input: "reset\n" });
        setTimeline([]);
        setPrompt("");
        setStreamBuffer("");
        chatHistoryRef.current = [];
    };

    const handleNewChat = () => {
        startSession();
        setPrompt("");
        setStreamBuffer("");
    };

    /* ──── MAIN RENDER ──── */
    return (
        <div className="opspilot-main-wrapper" data-theme={themeId}>
            <SessionSidebar
                open={sidebarOpen}
                onOpenChange={setSidebarOpen}
                sessions={sessions}
                activeSessionId={activeSessionId}
                onNew={handleNewChat}
                onSwitch={switchSession}
                onDelete={(id) => deleteSession(id, handleNewChat)}
            />

            <div className="opspilot-container">
                {/* Header */}
                <div className="op-header">
                    <div className="op-header-left">
                        {!sidebarOpen && (
                            <button className="op-sidebar-open-btn" onClick={() => setSidebarOpen(true)}>
                                <PanelLeftOpen size={16} />
                            </button>
                        )}
                        <Sparkles size={18} color="var(--accent-primary)" />
                        <span className="op-title">OpsPilot</span>
                        <span className="op-badge">AI Terminal</span>
                    </div>
                <div className="op-header-right">
                    {/* Theme swatches always visible when picker is open */}
                    {showThemePicker && (
                        <div className="op-theme-swatches">
                            {THEMES.map(t => (
                                <button
                                    key={t.id}
                                    className={`op-swatch-btn ${themeId === t.id ? "active" : ""}`}
                                    style={{ background: t.swatch, borderColor: themeId === t.id ? t.accent : "transparent", boxShadow: themeId === t.id ? `0 0 0 2px ${t.accent}55` : "none" }}
                                    onClick={() => { setThemeId(t.id); setShowThemePicker(false); }}
                                    title={t.name}
                                />
                            ))}
                        </div>
                    )}
                    <div className="op-layout-toggle" style={{ border: 'none' }}>
                        <button
                            className="op-layout-btn"
                            style={{ background: 'var(--accent-primary-strong)', color: 'white', borderRadius: 4, padding: '4px 10px' }}
                            onClick={handleNewChat}
                            title="New Chat"
                        >
                            <PlusCircle size={14} />
                            <span style={{ marginLeft: 4, fontSize: 11, fontWeight: 700 }}>New Chat</span>
                        </button>
                    </div>
                    <VsCodeButton />
                    <QuickTunnelPopover onOpenCloudBrowser={onOpenCloudBrowser} />

                    <button
                        className={`op-icon-btn ${showThemePicker ? "active" : ""}`}
                        onClick={() => setShowThemePicker(p => !p)}
                        title="Change Theme"
                    >
                        <Palette size={14} />
                    </button>
                    <button className="op-icon-btn" onClick={handleReset} title="Reset Session">
                        <RotateCcw size={14} />
                    </button>
                    <button className="op-icon-btn" onClick={onClose} title="Close">
                        <X size={16} />
                    </button>
                </div>
            </div>

            {/* Timeline */}
            <div className="op-timeline">
                {timeline.length === 0 && !aiLoading && (
                    <div className="op-empty-state">
                        <Sparkles size={40} color="var(--border-strong)" />
                        <h3>What would you like to do?</h3>
                        <p>Describe a task and OpsPilot will generate commands for you to review and execute.</p>
                        <div className="op-suggestions">
                            <button className="op-suggestion" onClick={() => { setPrompt("Check disk usage and memory stats"); }}>
                                Check disk & memory
                            </button>
                            <button className="op-suggestion" onClick={() => { setPrompt("Install and configure nginx"); }}>
                                Install nginx
                            </button>
                            <button className="op-suggestion" onClick={() => { setPrompt("Show running Docker containers and their resource usage"); }}>
                                Docker status
                            </button>
                        </div>
                    </div>
                )}

                {timeline.map((entry, idx) => {
                    switch (entry.type) {
                        case "prompt":
                            return (
                                <div key={idx} className="op-timeline-entry prompt">
                                    <div className="op-prompt-bubble">
                                        <div className="op-bubble-content">{entry.text}</div>
                                        {entry.timestamp && <div className="op-bubble-time">{entry.timestamp}</div>}
                                    </div>
                                </div>
                            );

                        case "plan":
                            return (
                                <div key={idx} className="op-timeline-entry plan">
                                    <PlanEntry entry={entry} planIdx={idx} plans={plans} onRunSingle={executeSingleCommand} onCopy={copyToClipboard} />
                                </div>
                            );

                        case "ai_message":
                            return (
                                <div key={idx} className="op-timeline-entry ai-message">
                                    <div className="op-ai-bubble">
                                        <div className="op-ai-sender">
                                            <div className="sender-info">
                                                <Bot size={12} /> OpsPilot
                                            </div>
                                            {entry.timestamp && <span className="sender-time">{entry.timestamp}</span>}
                                        </div>
                                        <AiMessage content={entry.content} onRun={executeSingleCommand} onCopy={copyToClipboard} />
                                    </div>
                                </div>
                            );

                        case "error_recovery":
                            return (
                                <div key={idx} className="op-timeline-entry error-recovery">
                                    <div className="op-error-card">
                                        <AlertCircle size={14} className="icon-error" />
                                        <span>
                                            {entry.timedOut
                                                ? <>Command went silent for {STALL_IDLE_MS / 60000} minutes and was treated as stalled: <code>{entry.failedCommand}</code></>
                                                : <>Command failed (exit code {entry.exitCode}): <code>{entry.failedCommand}</code></>}
                                            {" "} — Asking AI for fix (attempt {entry.retryNum}/{MAX_RETRIES})
                                        </span>
                                    </div>
                                </div>
                            );

                        default:
                            return null;
                    }
                })}

                {/* Streaming indicator */}
                {aiLoading && (
                    <div className="op-timeline-entry ai-message">
                        <div className="op-ai-bubble streaming">
                            <div className="op-ai-sender"><Bot size={12} /> OpsPilot</div>
                            {streamBuffer ? (
                                <span style={{ whiteSpace: "pre-wrap" }}>{streamBuffer}</span>
                            ) : (
                                <div className="op-typing">
                                    <Loader2 size={14} className="animate-spin" />
                                    <span>Thinking...</span>
                                </div>
                            )}
                        </div>
                    </div>
                )}

                <div ref={timelineEndRef} />
            </div>

            {/* Error Detection Overlay/Suggestion */}
            {detectedError && (
                <div className="op-error-suggestion">
                    <div className="op-suggestion-content">
                        <AlertCircle size={16} className="text-red-400" />
                        <div className="op-suggestion-text">
                            <strong>Potential error detected:</strong>
                            <span>{detectedError.message}</span>
                        </div>
                    </div>
                    <div className="op-suggestion-actions">
                        <button className="op-suggestion-btn secondary" onClick={clearError}>
                            Ignore
                        </button>
                        <button className="op-suggestion-btn primary" onClick={() => {
                            const msg = `I see a terminal error: "${detectedError.message}". Can you help me debug and fix it?`;
                            clearError();
                            sendToAI(msg);
                        }}>
                            <Sparkles size={14} /> Debug with AI
                        </button>
                    </div>
                </div>
            )}

            {/* Input Bar */}
            <div className="op-input-bar">
                <input
                    className="op-input"
                    placeholder={aiLoading ? "OpsPilot is thinking..." : "Describe what you want to do..."}
                    value={prompt}
                    onChange={e => setPrompt(e.target.value)}
                    onKeyDown={handleKeyDown}
                    disabled={aiLoading}
                />
                <button className="op-send-btn" onClick={handleSend} disabled={aiLoading || !prompt.trim()}>
                    <Send size={16} />
                </button>
            </div>
        </div>

        </div>
    );
}
