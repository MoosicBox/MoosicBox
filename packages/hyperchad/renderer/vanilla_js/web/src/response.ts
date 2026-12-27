/**
 * How long a page or a part of it may take to load, its content included. One
 * that gets no answer, such as when the network changed meanwhile, must not
 * leave a dead link or end a page's updates.
 */
export const LOAD_TIMEOUT_MS = 30_000;

/** A request of the page that failed: `status` is left out if no answer came */
export interface RequestFailure {
    url: string;
    method: string;
    status?: number;
    error: string;
}

/**
 * Tells the app that a request failed, with a `v-request-failed` event on
 * `window`. A template can show it with `fx-global-request-failed`.
 */
export function requestFailed(failure: RequestFailure): void {
    console.error('Request failed', failure);
    dispatchEvent(new CustomEvent('v-request-failed', { detail: failure }));
}

export function errorText(error: unknown): string {
    return error instanceof Error ? error.message : String(error);
}

export function statusText(resp: Response): string {
    return `HTTP ${resp.status} ${resp.statusText}`.trimEnd();
}

export function isHtml(resp: Response): boolean {
    return resp.headers.get('content-type')?.includes('text/html') ?? false;
}

/**
 * Whether a status is one that a proxy answers with, along with a page of its
 * own, while the app can't be reached
 */
export function isGatewayError(status: number): boolean {
    return status >= 502 && status <= 504;
}
