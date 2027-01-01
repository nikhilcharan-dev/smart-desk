/**
 * Drags a divider: from a mousedown until the button is released, `onMove` gets
 * each mousemove, with the resize cursor showing and text selection off.
 */
export function startDrag(event, { cursor, onMove, onEnd }) {
    event.preventDefault();
    document.body.style.cursor = cursor;
    document.body.style.userSelect = "none";

    const onUp = () => {
        document.body.style.cursor = "";
        document.body.style.userSelect = "";
        document.removeEventListener("mousemove", onMove);
        document.removeEventListener("mouseup", onUp);
        onEnd?.();
    };

    document.addEventListener("mousemove", onMove);
    document.addEventListener("mouseup", onUp);
}
