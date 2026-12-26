/**
 * Two things that make a terminal feel local: drawing on the GPU, and showing
 * typed characters before the server has echoed them.
 */

/**
 * Draw `term` with WebGL once it is on screen. xterm's own DOM renderer stays
 * in use until then, and for good where WebGL is missing or its context is lost.
 */
export function enableGpuRenderer(term) {
    const el = term.element;
    if (!el) return;
    // A hidden terminal has no size to draw at, and the browser only allows a
    // limited number of WebGL contexts, so wait until it is actually shown.
    const seen = new IntersectionObserver(async (entries) => {
        if (!entries.some((e) => e.isIntersecting)) return;
        seen.disconnect();
        try {
            // Glyphs are drawn once and reused, so the font has to be there first.
            const { fontFamily, fontSize } = term.options;
            const [{ WebglAddon }] = await Promise.all([
                import("@xterm/addon-webgl"),
                document.fonts.load(`${fontSize}px ${fontFamily}`),
                document.fonts.load(`bold ${fontSize}px ${fontFamily}`),
            ]);
            if (!el.isConnected) return; // closed meanwhile
            const webgl = new WebglAddon();
            webgl.onContextLoss(() => webgl.dispose());
            term.loadAddon(webgl);
        } catch (err) {
            console.warn("GPU terminal rendering unavailable:", err);
        }
    });
    seen.observe(el);
}

/** Below this echo time (ms) typing already feels immediate: predict nothing. */
const MIN_ECHO_MS = 30;
/** An echo this overdue is not coming: something stopped echoing. */
const OVERDUE_MS = 1000;

const isPrintable = (data) => data.length === 1 && data >= " " && data <= "~";

/**
 * Show characters as they are typed instead of a round trip later.
 *
 * Guesses are drawn over the terminal, never written into it, so a wrong one
 * cannot corrupt the screen; each is removed when the real echo lands.
 *
 * What is typed must never be shown where the server would not show it (a
 * password prompt). So nothing is drawn until the server has echoed a character
 * at this exact spot: the first character after Enter, any other control key, a
 * paste, or output that moved the cursor always waits for its echo, and only
 * those after it are predicted. Nothing is predicted in full-screen programs or
 * with text to the right of the cursor (editing mid-line, shell suggestions).
 *
 * Needs `allowProposedApi: true` on the terminal (decorations).
 * @returns {{ input: (data: string) => void, settle: () => void, dispose: () => void }}
 *   `input`: call with everything the user types. `settle`: pass to
 *   `term.write` as its callback, so it runs once that output is on screen.
 */
export function predictEcho(term) {
    let pending = []; // typed, not echoed yet: { ch, col, marker, decoration, at }
    let trusted = false; // the server echoes what is typed here
    let anchor = null; // where the last echo left the cursor: { marker, col }
    let recent = []; // how long the last few echoes took
    let echoMs = 0; // the fastest of those: one hiccup does not make a link slow
    let overdue = null;

    const buffer = () => term.buffer.active;
    const cursorLine = () => buffer().baseY + buffer().cursorY;

    const drop = (p) => {
        p.decoration?.dispose();
        p.marker?.dispose();
    };

    const reset = () => {
        pending.forEach(drop);
        pending = [];
        trusted = false;
        anchor?.marker.dispose();
        anchor = null;
        clearTimeout(overdue);
    };

    const watchOverdue = () => {
        clearTimeout(overdue);
        if (pending.length) overdue = setTimeout(reset, Math.max(OVERDUE_MS, echoMs * 4));
    };

    const isBlankFrom = (col) => {
        const line = buffer().getLine(cursorLine());
        if (!line) return false;
        for (let x = col; x < term.cols; x++) {
            if (line.getCell(x)?.getChars().trim()) return false;
        }
        return true;
    };

    const draw = (p) => {
        p.decoration = term.registerDecoration({ marker: p.marker, x: p.col, width: 1, layer: "top" });
        p.decoration?.onRender((el) => {
            const { theme, fontFamily, fontSize } = term.options;
            el.textContent = p.ch;
            el.style.color = theme?.foreground ?? "#fff";
            el.style.background = theme?.background ?? "#000";
            el.style.font = `${fontSize}px ${fontFamily}`;
            el.style.lineHeight = el.style.height;
            el.style.whiteSpace = "pre";
            el.style.pointerEvents = "none";
        });
    };

    const input = (data) => {
        // "*" typed at a prompt that masks with "*" would look like an echo.
        if (!isPrintable(data) || data === "*" || buffer().type !== "normal") return reset();
        const last = pending[pending.length - 1];
        const col = last ? last.col + 1 : buffer().cursorX;
        // The last column wraps, in ways that depend on the shell.
        if (col >= term.cols - 1 || !isBlankFrom(buffer().cursorX)) return reset();
        const marker = term.registerMarker(0);
        if (!marker) return reset();
        const p = { ch: data, col, marker, decoration: null, at: performance.now() };
        pending.push(p);
        if (trusted && echoMs > MIN_ECHO_MS) draw(p);
        if (pending.length === 1) watchOverdue();
    };

    const settle = () => {
        if (!pending.length && !anchor) return;
        if (buffer().type !== "normal") return reset();
        const line = cursorLine();
        const col = buffer().cursorX;
        let echoed = false;
        while (pending.length) {
            const p = pending[0];
            if (p.marker.line !== line || col <= p.col) break;
            const shown = buffer().getLine(line)?.getCell(p.col)?.getChars() || " ";
            if (shown !== p.ch) return reset(); // masked, or not an echo at all
            const took = performance.now() - p.at;
            recent = [...recent.slice(-4), took];
            echoMs = Math.min(...recent);
            anchor?.marker.dispose();
            anchor = { marker: p.marker, col: p.col + 1 };
            p.decoration?.dispose();
            pending.shift();
            echoed = true;
        }
        // The cursor is only ever where the last echo left it or, before the
        // first one, where typing started. Anywhere else, other output (a
        // prompt, perhaps for a password) got in between.
        const expected = anchor ?? pending[0];
        if (expected.marker.line !== line || expected.col !== col) return reset();
        if (echoed) {
            trusted = true;
            watchOverdue();
        }
    };

    const resized = term.onResize(reset);
    const switched = term.buffer.onBufferChange(reset);
    return {
        input,
        settle,
        dispose() {
            reset();
            resized.dispose();
            switched.dispose();
        },
    };
}
