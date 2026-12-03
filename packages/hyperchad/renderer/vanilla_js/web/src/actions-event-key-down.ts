function isTyping(target: EventTarget | null): boolean {
    if (!(target instanceof HTMLElement)) return false;
    if (target.isContentEditable) return true;
    if (target instanceof HTMLTextAreaElement) return true;
    if (target instanceof HTMLSelectElement) return true;
    if (target instanceof HTMLInputElement) {
        return ![
            'checkbox',
            'radio',
            'button',
            'submit',
            'reset',
            'range',
        ].includes(target.type);
    }
    return false;
}

document.addEventListener('keydown', (event) => {
    dispatchEvent(
        new CustomEvent(`v-key-down`, {
            detail: event.key,
        }),
    );

    // fx-global-shortcut: plain key presses that aren't typing into a field,
    // so single-key shortcuts like Space don't fire while editing text
    if (
        event.ctrlKey ||
        event.metaKey ||
        event.altKey ||
        isTyping(event.target)
    ) {
        return;
    }

    dispatchEvent(new CustomEvent(`v-shortcut`, { detail: event.key }));
});

export {};
