import { useCallback, useEffect, useRef, useState } from "react";
import { Pause, Radio, Eraser } from "lucide-react";
import { useLogStream } from "../../hooks/useLogStream";

const MAX_LINES = 3000;

/** Follows one log stream. Give it a `key` of the path, so lines never mix. */
export default function LogPane({ path, title, active = true }) {
    const [lines, setLines] = useState([]);
    const bodyRef = useRef(null);
    const pinnedRef = useRef(true);
    const append = useCallback((more) => {
        setLines((prev) => {
            const next = prev.concat(more);
            return next.length > MAX_LINES ? next.slice(-MAX_LINES) : next;
        });
    }, []);
    const { streaming, error, start, toggle } = useLogStream(path, append, active);

    useEffect(() => {
        start();
    }, [start]);

    useEffect(() => {
        const el = bodyRef.current;
        if (el && pinnedRef.current) el.scrollTop = el.scrollHeight;
    }, [lines]);

    const onScroll = () => {
        const el = bodyRef.current;
        if (el) pinnedRef.current = el.scrollHeight - el.scrollTop - el.clientHeight < 40;
    };

    return (
        <div className="dp-log">
            <div className="dp-log-bar">
                <span className="dp-log-title">{title}</span>
                <button className={`dp-btn small ${streaming ? "live" : ""}`} onClick={toggle}>
                    {streaming ? <Pause size={12} /> : <Radio size={12} />}
                    {streaming ? "Following" : "Follow"}
                </button>
                <button className="dp-btn small" onClick={() => setLines([])} title="Clear the view">
                    <Eraser size={12} />
                </button>
            </div>
            {error && <div className="dp-error">{error}</div>}
            <div className="dp-log-body" ref={bodyRef} onScroll={onScroll}>
                {lines.map((line, i) => (
                    <div key={i} className={`dp-log-line ${line.startsWith("!!") ? "bad" : line.startsWith("==>") ? "step" : ""}`}>
                        {line}
                    </div>
                ))}
                {lines.length === 0 && <div className="dp-muted">Waiting for output</div>}
            </div>
        </div>
    );
}
