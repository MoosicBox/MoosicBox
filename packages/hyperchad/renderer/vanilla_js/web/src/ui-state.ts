import { on } from './core';

// UI states: named values the page keeps across navigation and re-renders,
// that styles depend on. Each lives on the root as `data-hc-state-<key>`,
// where the renderer's `html[data-hc-state-<key>="<value>"]` rules select
// it. The server renders the app's initial values; the client's changes are
// kept here, and in the tab's session storage, and put back on the root
// whenever a swap replaces it.

const STORAGE_KEY = 'hyperchad-ui-state';

const states: Record<string, string> = load();

function load(): Record<string, string> {
    try {
        const stored = sessionStorage.getItem(STORAGE_KEY);
        return stored ? (JSON.parse(stored) as Record<string, string>) : {};
    } catch {
        return {};
    }
}

function save() {
    try {
        sessionStorage.setItem(STORAGE_KEY, JSON.stringify(states));
    } catch {
        // Without storage the states still last until the page reloads
    }
}

/** The root attribute that holds the UI state `key` (as the renderer names it) */
export function uiStateAttr(key: string): string {
    return `data-hc-state-${key.toLowerCase().replace(/[^a-z0-9]/g, '-')}`;
}

/** The value of the UI state `key`: the client's, else the server's initial one */
export function getUiState(key: string): string | null {
    return (
        states[key] ?? document.documentElement.getAttribute(uiStateAttr(key))
    );
}

/** Sets the UI state `key` to `value`, restyling what depends on it */
export function setUiState(key: string, value: string) {
    states[key] = value;
    document.documentElement.setAttribute(uiStateAttr(key), value);
    save();
}

/** Sets the UI state `key` to `second` when it's `first`, else to `first` */
export function toggleUiState(key: string, first: string, second: string) {
    setUiState(key, getUiState(key) === first ? second : first);
}

function apply() {
    for (const [key, value] of Object.entries(states)) {
        document.documentElement.setAttribute(uiStateAttr(key), value);
    }
}

apply();
on('domLoad', apply);
