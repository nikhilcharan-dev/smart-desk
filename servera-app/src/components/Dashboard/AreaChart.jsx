import { useEffect, useId, useRef, useState } from "react";

/*
 * The dashboard's live 0-100% area chart. Plain SVG: this is the only chart in
 * the app, and a charting library cost about 330 KB of the startup bundle.
 */

const PAD = { top: 10, right: 10, bottom: 30, left: 35 };
const Y_TICKS = [0, 25, 50, 75, 100];
const AXIS = "var(--text-muted)";
const GRID = "var(--border)";
/* An HH:MM:SS label at 10px, plus the minimum gap to the next one. */
const X_LABEL_SPACE = 74;

/* Monotone cubic path (Fritsch-Carlson): smooth, and never overshoots the data. */
function smoothPath(pts) {
    if (pts.length === 0) return "";
    const n = pts.length;
    const slope = [];
    for (let i = 0; i < n - 1; i++) slope.push((pts[i + 1].y - pts[i].y) / (pts[i + 1].x - pts[i].x));

    const tan = pts.map((_, i) => {
        if (n < 2) return 0;
        if (i === 0) return slope[0];
        if (i === n - 1) return slope[n - 2];
        const a = slope[i - 1];
        const b = slope[i];
        // Harmonic mean; flat at a peak or trough.
        return a * b <= 0 ? 0 : (2 * a * b) / (a + b);
    });

    let d = `M${pts[0].x},${pts[0].y}`;
    for (let i = 0; i < n - 1; i++) {
        const h = (pts[i + 1].x - pts[i].x) / 3;
        d += `C${pts[i].x + h},${pts[i].y + tan[i] * h} ${pts[i + 1].x - h},${pts[i + 1].y - tan[i + 1] * h} ${pts[i + 1].x},${pts[i + 1].y}`;
    }
    return d;
}

export default function AreaChart({ data, dataKey, name, color }) {
    const wrapRef = useRef(null);
    const [size, setSize] = useState({ w: 0, h: 0 });
    const [hover, setHover] = useState(null);
    const gradientId = useId();

    useEffect(() => {
        const observer = new ResizeObserver(([entry]) => {
            const { width, height } = entry.contentRect;
            setSize({ w: width, h: height });
        });
        observer.observe(wrapRef.current);
        return () => observer.disconnect();
    }, []);

    const plotW = Math.max(0, size.w - PAD.left - PAD.right);
    const plotH = Math.max(0, size.h - PAD.top - PAD.bottom);
    const baseY = PAD.top + plotH;
    const step = data.length > 1 ? plotW / (data.length - 1) : 0;
    const yFor = (v) => baseY - (Math.min(Math.max(v, 0), 100) / 100) * plotH;
    const pts = data.map((d, i) => ({ x: PAD.left + i * step, y: yFor(d[dataKey]) }));
    const line = smoothPath(pts);
    // Label every Nth sample, counting back so the newest one is always labelled.
    const every = step > 0 ? Math.ceil(X_LABEL_SPACE / step) : 1;

    // The index can outlive a shorter history (a reconnect), so re-check it.
    const active = hover !== null && hover < data.length ? hover : null;

    const onPointerMove = (e) => {
        if (data.length === 0) return;
        const x = e.clientX - e.currentTarget.getBoundingClientRect().left - PAD.left;
        const i = step > 0 ? Math.round(x / step) : 0;
        setHover(Math.min(Math.max(i, 0), data.length - 1));
    };

    return (
        <div ref={wrapRef} className="db-chart">
            {plotW > 0 && plotH > 0 && (
                <svg width={size.w} height={size.h} role="img" aria-label={`${name} over time`}
                    onPointerMove={onPointerMove} onPointerLeave={() => setHover(null)}>
                    <defs>
                        <linearGradient id={gradientId} x1="0" y1="0" x2="0" y2="1">
                            <stop offset="5%" stopColor={color} stopOpacity={0.25} />
                            <stop offset="95%" stopColor={color} stopOpacity={0} />
                        </linearGradient>
                    </defs>

                    {Y_TICKS.map((t) => (
                        <g key={t}>
                            <line x1={PAD.left} x2={PAD.left + plotW} y1={yFor(t)} y2={yFor(t)} stroke={GRID} strokeDasharray="3 3" />
                            <line x1={PAD.left - 6} x2={PAD.left} y1={yFor(t)} y2={yFor(t)} stroke={AXIS} />
                            <text x={PAD.left - 8} y={yFor(t)} dy="0.32em" textAnchor="end" className="db-chart-tick">{t}</text>
                        </g>
                    ))}
                    <line x1={PAD.left} x2={PAD.left} y1={PAD.top} y2={baseY} stroke={AXIS} />
                    <line x1={PAD.left} x2={PAD.left + plotW} y1={baseY} y2={baseY} stroke={AXIS} />

                    {data.map((d, i) => (data.length - 1 - i) % every === 0 && (
                        <g key={i}>
                            <line x1={pts[i].x} x2={pts[i].x} y1={baseY} y2={baseY + 6} stroke={AXIS} />
                            {/* Kept inside the SVG: a centred label at either edge would be clipped. */}
                            <text x={Math.min(Math.max(pts[i].x, 22), size.w - 22)} y={baseY + 20} textAnchor="middle" className="db-chart-tick">{d.time}</text>
                        </g>
                    ))}

                    {pts.length > 1 && (
                        <>
                            <path d={`${line}L${pts[pts.length - 1].x},${baseY}L${pts[0].x},${baseY}Z`} fill={`url(#${gradientId})`} />
                            <path d={line} fill="none" stroke={color} strokeWidth={2} />
                        </>
                    )}

                    {active !== null && (
                        <>
                            <line x1={pts[active].x} x2={pts[active].x} y1={PAD.top} y2={baseY} stroke={AXIS} />
                            <circle cx={pts[active].x} cy={pts[active].y} r={4} fill={color} stroke="var(--text-bright)" strokeWidth={2} />
                        </>
                    )}
                </svg>
            )}
            {active !== null && (
                <div className="db-chart-tip" style={pts[active].x > size.w / 2
                    ? { right: size.w - pts[active].x + 10 }
                    : { left: pts[active].x + 10 }}>
                    <div>{data[active].time}</div>
                    <div style={{ color }}>{name} : {data[active][dataKey]}</div>
                </div>
            )}
        </div>
    );
}
