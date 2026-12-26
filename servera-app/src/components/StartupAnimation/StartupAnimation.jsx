import { useEffect, useState } from "react";
import { getVersion } from "@tauri-apps/api/app";
import logo from "../../assets/logo.webp";
import { playStartupSound } from "./startupSound";
import "./StartupAnimation.css";

/* The logo is a stack of three servers. They drop into place one at a time, each
   with its own note. The last one makes the stack dip, which sends a wave out across
   the floor, and the name comes up as the wave passes it. */

// All in ms. Every movement lasts MOVE_MS, so none of it is too quick to see.
const MOVE_MS = 700;
const LAYERS = [
    { name: "bottom", at: 80 },
    { name: "middle", at: 300 },
    { name: "top",    at: 520 },
];
const LANDS_AFTER = 300; // the drop eases out: it looks landed well before MOVE_MS
const LOCKED_MS = LAYERS.at(-1).at + LANDS_AFTER + 60;
const WAVE_MS = 1100;     // longer than the rest: it slows down as it spreads
// The login screen is usable from here on, while this fades over it.
const FADE_AT = LOCKED_MS + 900;
const DONE_MS = FADE_AT + MOVE_MS;

const timing = (at, lasts = MOVE_MS) => ({ animationDelay: `${at}ms`, animationDuration: `${lasts}ms` });

export default function StartupAnimation({ onDone, onFadingStart }) {
    const [fading, setFading] = useState(false);
    const [version, setVersion] = useState("");

    useEffect(() => {
        getVersion().then(setVersion).catch(() => {});

        playStartupSound(LAYERS.map(l => (l.at + LANDS_AFTER) / 1000), LOCKED_MS / 1000);
        const timers = [
            setTimeout(() => { setFading(true); onFadingStart?.(); }, FADE_AT),
            setTimeout(() => onDone(), DONE_MS),
        ];
        return () => timers.forEach(clearTimeout);
    }, []); // eslint-disable-line react-hooks/exhaustive-deps

    return (
        <div className={`startup-wrap${fading ? " fading" : ""}`} style={{ transitionDuration: `${MOVE_MS}ms` }}>
            <div className="startup-stage">
                <span className="startup-floor" style={timing(LOCKED_MS, WAVE_MS)} />
                <span className="startup-wave" style={timing(LOCKED_MS, WAVE_MS)} />
                <span className="startup-wave echo" style={timing(LOCKED_MS + 130, WAVE_MS)} />
                <div className="startup-stack" style={timing(LOCKED_MS - 60)}>
                    {LAYERS.map(({ name, at }) => (
                        <img key={name} className={`startup-layer ${name}`} src={logo} alt="" style={timing(at)} />
                    ))}
                </div>
            </div>
            <div className="startup-name" style={timing(LOCKED_MS + 90)}>Servera</div>
            {version && <div className="startup-version" style={timing(LOCKED_MS + 90)}>v{version}</div>}
        </div>
    );
}
