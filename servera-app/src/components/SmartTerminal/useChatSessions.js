import { useCallback, useEffect, useRef, useState } from "react";

const newSession = () => ({
    id: Date.now().toString(),
    title: "New Conversation",
    timeline: [],
    // No system-role entry here — the backend prepends the user's
    // configured system prompt (Settings > AI > System Prompt) on
    // every request. Keeping a second copy here caused the two to
    // silently contradict each other when a user customized theirs.
    chatHistory: [],
    timestamp: new Date().toLocaleString()
});

/**
 * OpsPilot's conversations, saved under `sessionsKey`: the one on screen
 * (`timeline`, and the AI context in `chatHistoryRef`) and the rest.
 */
export function useChatSessions(sessionsKey) {
    const activeSessionKey = `${sessionsKey}:active`;

    const [timeline, setTimeline] = useState([]); // Array of timeline entries
    const [sessions, setSessions] = useState([]);
    const [activeSessionId, setActiveSessionId] = useState(null);
    // Chat history for AI context continuity
    const chatHistoryRef = useRef([]);

    // Initial load from localStorage
    useEffect(() => {
        const savedSessions = localStorage.getItem(sessionsKey);
        const lastActiveId = localStorage.getItem(activeSessionKey);

        let loadedSessions = [];
        if (savedSessions) {
            try {
                loadedSessions = JSON.parse(savedSessions);
                setSessions(loadedSessions);
            } catch (e) {
                console.error("Failed to parse saved sessions", e);
            }
        }

        // Start a fresh conversation when this connection has none. Nothing is
        // carried over from another host: the timeline holds that host's real
        // command output, so importing it would put the previous VM's results
        // in front of the current one.
        if (loadedSessions.length === 0) {
            const session = newSession();
            setSessions([session]);
            setActiveSessionId(session.id);
            setTimeline(session.timeline);
            chatHistoryRef.current = session.chatHistory;
        } else {
            const activeId = lastActiveId || loadedSessions[0].id;
            const active = loadedSessions.find(s => s.id === activeId) || loadedSessions[0];
            setActiveSessionId(active.id);
            setTimeline(active.timeline);
            // Strip any system-role entry persisted by older versions of this app.
            chatHistoryRef.current = (active.chatHistory || []).filter(m => m.role !== "system");
        }

        // Drop the pre-scoping global keys. They are host-agnostic, so there is
        // no safe host to attribute them to and nothing to migrate them into.
        localStorage.removeItem("opspilot_timeline");
        localStorage.removeItem("opspilot_chat_history");
        localStorage.removeItem("opspilot_sessions");
        localStorage.removeItem("opspilot_active_session_id");
    // Storage keys are fixed for the component's lifetime — it remounts per connection.
    // eslint-disable-next-line react-hooks/exhaustive-deps
    }, []);

    // Save current active session data to sessions list and localStorage
    useEffect(() => {
        if (!activeSessionId) return;

        setSessions(prev => {
            const updated = prev.map(s => {
                if (s.id === activeSessionId) {
                    return {
                        ...s,
                        timeline: timeline,
                        chatHistory: chatHistoryRef.current,
                        timestamp: new Date().toLocaleString()
                    };
                }
                return s;
            });
            localStorage.setItem(sessionsKey, JSON.stringify(updated));
            localStorage.setItem(activeSessionKey, activeSessionId);
            return updated;
        });
    // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [timeline, activeSessionId]);

    const startSession = () => {
        const session = newSession();
        setSessions(prev => [session, ...prev]);
        setActiveSessionId(session.id);
        setTimeline([]);
        chatHistoryRef.current = session.chatHistory;
    };

    const switchSession = (sessionId) => {
        if (sessionId === activeSessionId) return;
        const session = sessions.find(s => s.id === sessionId);
        if (session) {
            setActiveSessionId(session.id);
            setTimeline(session.timeline);
            chatHistoryRef.current = session.chatHistory;
        }
    };

    // `onEmpty` is called instead when it is the only conversation left.
    const deleteSession = (sessionId, onEmpty) => {
        const filtered = sessions.filter(s => s.id !== sessionId);

        setSessions(filtered);
        // The save below only runs when the conversation on screen changes
        localStorage.setItem(sessionsKey, JSON.stringify(filtered));
        if (filtered.length === 0) {
            // Always keep at least one session: a new one replaces it
            onEmpty();
            return;
        }

        if (sessionId === activeSessionId) {
            const next = filtered[0];
            setActiveSessionId(next.id);
            setTimeline(next.timeline);
            chatHistoryRef.current = next.chatHistory;
        }
    };

    // Titles the conversation on screen after its first request.
    const titleSession = useCallback((text) => {
        setSessions(all => all.map(s => (
            s.id === activeSessionId
                ? { ...s, title: text.slice(0, 40) + (text.length > 40 ? "..." : "") }
                : s
        )));
    }, [activeSessionId]);

    return {
        timeline, setTimeline, sessions, activeSessionId, chatHistoryRef,
        startSession, switchSession, deleteSession, titleSession,
    };
}
