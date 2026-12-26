/**
 * The startup sound: one soft mallet note as each layer of the logo lands,
 * climbing a D major chord, then the full chord opening up as the name appears.
 * Synthesised, so there is no audio file to load.
 *
 * @param {BaseAudioContext} ctx
 * @param {number[]} landings seconds from now at which each layer lands
 * @param {number} finish seconds from now at which the stack is complete
 * @returns {AudioScheduledSourceNode} the last source to finish
 */
export function scheduleStartupSound(ctx, landings, finish) {
    const now = ctx.currentTime;

    const master = ctx.createGain();
    master.gain.value = 0.55;
    master.connect(ctx.destination);

    // A little space around everything: two quiet, darkened repeats.
    const send = ctx.createGain();
    send.gain.value = 0.28;
    const dark = ctx.createBiquadFilter();
    dark.type = "lowpass";
    dark.frequency.value = 1800;
    send.connect(dark);
    for (const [time, level] of [[0.11, 0.8], [0.23, 0.45]]) {
        const delay = ctx.createDelay(0.5);
        delay.delayTime.value = time;
        const gain = ctx.createGain();
        gain.gain.value = level;
        dark.connect(delay).connect(gain).connect(master);
    }

    const tone = (freq, at, attack, level, ring, bendFrom = freq) => {
        const osc = ctx.createOscillator();
        const gain = ctx.createGain();
        const start = now + at;
        osc.frequency.setValueAtTime(bendFrom, start);
        if (bendFrom !== freq) osc.frequency.exponentialRampToValueAtTime(freq, start + 0.09);
        gain.gain.setValueAtTime(0.0001, start);
        gain.gain.exponentialRampToValueAtTime(level, start + attack);
        gain.gain.exponentialRampToValueAtTime(0.0001, start + ring);
        osc.connect(gain);
        gain.connect(master);
        gain.connect(send);
        osc.start(start);
        osc.stop(start + ring);
        return osc;
    };

    // Landings: a low thud for the weight, and the note itself over it.
    const notes = [293.66, 369.99, 440];
    landings.forEach((at, i) => {
        const note = notes[i % notes.length];
        tone(62, at, 0.006, 0.42, 0.7, 120);
        tone(note, at, 0.008, 0.2, 0.9);
        tone(note * 4, at, 0.004, 0.025, 0.7);
    });

    // The finish: the chord swells rather than strikes.
    [146.83, 293.66, 440, 587.33].forEach(freq => tone(freq, finish, 0.16, 0.1, 1.3));
    tone(1174.66, finish + 0.08, 0.05, 0.03, 1.1);
    return tone(739.99, finish, 0.2, 0.07, 1.4);
}

/** Play it, then let go of the audio device. Silent where audio is blocked. */
export function playStartupSound(landings, finish) {
    try {
        const ctx = new AudioContext();
        // Blocked until a click: do not have it go off at that point instead.
        if (ctx.state === "suspended") {
            const giveUp = setTimeout(() => ctx.close(), 300);
            ctx.resume().then(() => clearTimeout(giveUp), () => {});
        }
        scheduleStartupSound(ctx, landings, finish).onended = () => ctx.close();
    } catch { /* no audio device */ }
}
