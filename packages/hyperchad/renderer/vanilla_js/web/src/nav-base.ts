import { triggerHandlers } from './core';
import {
    RequestFailure,
    errorText,
    isGatewayError,
    isHtml,
    requestFailed,
    statusText,
} from './response';

/** What a request for a page brought */
export type Answer =
    | { type: 'page'; url: string; html: string; ok: boolean }
    | { type: 'failure'; failure: RequestFailure }
    // Such as a download
    | { type: 'other' };

/** The path and query of `url`, which name a page, without its fragment */
export function pageOf(url: string): string {
    const { pathname, search } = new URL(url, window.location.href);
    return pathname + search;
}

export function currentPage(): string {
    return window.location.pathname + window.location.search;
}

/** The pages that hovering their links began to load */
export const prefetches = new Map<string, Promise<Answer>>();

/**
 * Drops the pages that were loaded ahead, since they can be older than what
 * just changed. Call it once a request that may change something has ended, and
 * for each update from the server.
 */
export function dropPrefetches(): void {
    prefetches.clear();
}

let latestNavigation = 0;

/**
 * Begins a navigation, which replaces any that is still loading. Returns
 * whether it's still the newest one, and so the one to show.
 */
export function beginNavigation(): () => boolean {
    const navigation = ++latestNavigation;
    return () => navigation === latestNavigation;
}

// Any page of an app loads its script, unlike one of a proxy in front of it
function isAppPage(html: string): boolean {
    return /<script[^>]*\ssrc=["']?[^"'\s>]*hyperchad[^"'\s>]*\.js/i.test(html);
}

// Where a request ended up, if it was redirected within this site
function finalUrl(url: string, resp: Response): string {
    if (!resp.redirected) return url;
    const { origin, pathname, search } = new URL(resp.url);
    if (origin !== window.location.origin) return url;
    const { hash } = new URL(url, window.location.href);
    return pathname + search + hash;
}

/** Reads the page that `request` brings. Never rejects. */
export async function readPage(
    url: string,
    method: string,
    request: Promise<Response>,
): Promise<Answer> {
    let status: number | undefined;
    const failure = (error: string): Answer => ({
        type: 'failure',
        failure: { url, method, ...(status && { status }), error },
    });

    try {
        const resp = await request;
        status = resp.status;

        const isDownload = resp.headers
            .get('content-disposition')
            ?.startsWith('attachment');
        if (!isHtml(resp) || isDownload) {
            void resp.body?.cancel();
            return resp.ok ? { type: 'other' } : failure(statusText(resp));
        }

        const html = await resp.text();
        if (isGatewayError(status) && !isAppPage(html)) {
            return failure(statusText(resp));
        }

        return { type: 'page', url: finalUrl(url, resp), html, ok: resp.ok };
    } catch (error) {
        return failure(errorText(error));
    }
}

/**
 * Shows the page of an answer. A failure keeps the current page, and raises
 * the `v-request-failed` event. Returns whether there was a page.
 */
export function showAnswer(answer: Answer, restored: boolean = false): boolean {
    if (answer.type === 'failure') requestFailed(answer.failure);
    if (answer.type !== 'page') return false;

    const { url, html } = answer;
    triggerHandlers('swapDom', {
        html,
        url,
        replace: restored || pageOf(url) === currentPage(),
        restored,
    });
    return true;
}
