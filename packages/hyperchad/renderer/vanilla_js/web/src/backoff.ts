// Growing pauses between tries of something the page does by itself: loading
// a route, following an event stream, subscribing to a channel. A pause ends
// early once there is a new reason to expect success: when the browser comes
// back online or the page becomes visible again.

export interface BackoffOptions {
    /** The first pause in milliseconds. Defaults to 1_000 */
    first?: number | undefined;
    /** The longest pause in milliseconds. Defaults to 30_000 */
    longest?: number | undefined;
    /** How much longer each pause is than the one before. Defaults to 2 */
    scale?: number | undefined;
}

const SHORTEST_ASKED_PAUSE_MS = 500;

const waiting = new Set<Backoff>();

// How often the browser came back, so a request that was already lost by then,
// but only fails afterwards, starts again from the first pause too
let wakes = 0;

function wake() {
    wakes++;
    for (const backoff of [...waiting]) backoff.retryNow();
}

let listening = false;

function listen() {
    if (listening) return;
    listening = true;
    window.addEventListener('online', wake);
    document.addEventListener('visibilitychange', () => {
        if (!document.hidden) wake();
    });
}

export class Backoff {
    /** Failures in a row, since the last success or the browser's return */
    failures = 0;

    private first: number;
    private readonly longest: number;
    private readonly scale: number;
    private seenWakes = wakes;
    private timer: ReturnType<typeof setTimeout> | undefined;
    private retry: (() => void) | undefined;

    constructor({
        first = 1_000,
        longest = 30_000,
        scale = 2,
    }: BackoffOptions = {}) {
        this.first = first;
        this.longest = longest;
        this.scale = scale;
        listen();
    }

    /**
     * Changes the first pause, as a server's `retry:` field asks for. It can't
     * ask for none, which would have the page send requests without end.
     */
    setFirst(first: number) {
        this.first = Math.max(first, SHORTEST_ASKED_PAUSE_MS);
    }

    /**
     * Counts a failure and calls `retry` after its pause, or after `pause`
     * when given. Replaces a retry that is still waiting. Returns the pause.
     */
    wait(retry: () => void, pause?: number): number {
        this.cancel();

        if (this.seenWakes !== wakes) this.reset();

        const ms =
            pause ??
            Math.min(this.first * this.scale ** this.failures, this.longest);

        this.failures++;
        this.retry = retry;
        this.timer = setTimeout(() => this.fire(), ms);
        waiting.add(this);
        return ms;
    }

    /** Ends the current pause, if there is one, and starts over with short ones */
    retryNow() {
        if (!this.retry) return;
        this.reset();
        this.fire();
    }

    /** Forgets the failures so far, after a success */
    reset() {
        this.failures = 0;
        this.seenWakes = wakes;
    }

    /** Drops the retry that is waiting, if there is one */
    cancel() {
        clearTimeout(this.timer);
        this.retry = undefined;
        waiting.delete(this);
    }

    private fire() {
        const retry = this.retry;
        this.cancel();
        retry?.();
    }
}

/**
 * Whether a status says that asking again won't help, such as 401, 403, 404 or
 * 410. Server errors, a timeout (408) and rate limits (425, 429) pass.
 */
export function isFinalStatus(status: number): boolean {
    return status >= 400 && status < 500 && ![408, 425, 429].includes(status);
}
