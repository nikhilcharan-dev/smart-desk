import { useState } from "react";
import { History, MessageSquare, PanelLeftClose, PlusCircle, Trash2 } from "lucide-react";

import { clickable } from "../../utils/a11y";
import { startDrag } from "../../utils/drag";

const SIDEBAR_MIN = 180;
const SIDEBAR_MAX = 420;
const SIDEBAR_COLLAPSE_AT = 100;

/** The list of past conversations, with the divider that resizes or hides it. */
export default function SessionSidebar({ open, onOpenChange, sessions, activeSessionId, onNew, onSwitch, onDelete }) {
    const [width, setWidth] = useState(260);

    const handleResizerMouseDown = (e) => {
        const startX = e.clientX;
        const startWidth = open ? width : 0;
        startDrag(e, {
            cursor: "col-resize",
            onMove: (ev) => {
                const next = startWidth + ev.clientX - startX;
                if (next < SIDEBAR_COLLAPSE_AT) {
                    onOpenChange(false);
                } else {
                    onOpenChange(true);
                    setWidth(Math.min(SIDEBAR_MAX, Math.max(SIDEBAR_MIN, next)));
                }
            },
        });
    };

    return (
        <>
            <div
                className={`op-sidebar-panel ${open ? "open" : "collapsed"}`}
                style={{ width: open ? width : 0 }}
            >
                <div className="op-sidebar-header">
                    <History size={14} />
                    <span>Chat History</span>
                    <button className="op-sidebar-toggle" onClick={() => onOpenChange(false)}>
                        <PanelLeftClose size={14} />
                    </button>
                </div>
                <div className="op-session-list">
                    <button className="op-new-btn-sidebar" onClick={onNew}>
                        <PlusCircle size={14} /> New Chat
                    </button>
                    {sessions.map(session => (
                        <div
                            key={session.id}
                            className={`op-session-item ${session.id === activeSessionId ? "active" : ""}`}
                            {...clickable(() => onSwitch(session.id))}
                        >
                            <MessageSquare size={14} className="session-icon" />
                            <div className="session-info">
                                <span className="session-title">{session.title}</span>
                                <span className="session-date">{session.timestamp}</span>
                            </div>
                            <button className="session-delete" onClick={(e) => { e.stopPropagation(); onDelete(session.id); }}>
                                <Trash2 size={12} />
                            </button>
                        </div>
                    ))}
                </div>
            </div>

            {/* Drag Resizer */}
            <div
                className="op-sidebar-resizer"
                onMouseDown={handleResizerMouseDown}
                title={open ? "Drag to resize or collapse" : "Drag right to open"}
            />
        </>
    );
}
