/**
 * Props that make a non-button element work from the keyboard: focusable, and
 * Enter or Space does what a click does. For rows and cards that hold buttons of
 * their own, which a <button> cannot contain.
 *
 * Pass `role: undefined` for a table row, which must stay a row.
 */
export function clickable(onActivate, { role = "button" } = {}) {
    return {
        role,
        tabIndex: 0,
        onClick: onActivate,
        onKeyDown: (e) => {
            // Keys on a button or checkbox inside are that control's own.
            if (e.target !== e.currentTarget) return;
            if (e.key !== "Enter" && e.key !== " ") return;
            e.preventDefault();
            onActivate(e);
        },
    };
}
