import { Backoff, isFinalStatus } from './backoff';
import {
    SwapStrategy,
    appendQueryParams,
    claimAutomaticRoute,
    createEventDelegator,
    elementFetch,
    methods,
    onAttr,
    splitHtml,
    triggerHandlers,
} from './core';
import { dropPrefetches } from './nav-base';
import {
    LOAD_TIMEOUT_MS,
    errorText,
    isGatewayError,
    isHtml,
    requestFailed,
    statusText,
} from './response';

const METHODS = ['GET', 'POST', 'PUT', 'DELETE', 'PATCH'] as const;
const pendingRoutes = new WeakMap<HTMLElement, Promise<unknown>>();

function routeQueueOwner(element: HTMLElement): HTMLElement {
    return element.closest('form') ?? element;
}

export function enqueueRoute<T>(
    element: HTMLElement,
    route: () => Promise<T>,
): Promise<T> {
    const owner = routeQueueOwner(element);
    const pending = pendingRoutes.get(owner) ?? Promise.resolve();
    const next = pending.catch(() => undefined).then(route);
    pendingRoutes.set(owner, next);
    const cleanup = () => {
        if (pendingRoutes.get(owner) === next) {
            pendingRoutes.delete(owner);
        }
    };
    void next.then(cleanup, cleanup);
    return next;
}

export async function waitForPendingRoutes(
    element: HTMLElement,
): Promise<void> {
    await pendingRoutes.get(routeQueueOwner(element));
}

function handleResponse(element: HTMLElement, text: string): boolean {
    const { html, style } = splitHtml(text);

    if (style && element.id) {
        triggerHandlers('swapStyle', {
            id: element.id,
            style,
        });
    }

    // Read WHERE to swap
    const targetAttr = element.getAttribute('hx-target');
    const target: string | HTMLElement = targetAttr || element;

    // Read HOW to swap (default: outerHTML)
    const swapAttr =
        element.getAttribute('hx-swap')?.toLowerCase() || 'outerhtml';
    const strategy = swapAttr as SwapStrategy;

    triggerHandlers('swapHtml', {
        target,
        html,
        strategy,
    });

    return true;
}

type Fragment = { selector: string; element: HTMLElement };
interface ParsedResponse {
    primary: string | null;
    fragments: Fragment[];
    deleteSelectors: string[];
}

function parseResponse(responseText: string, headers: Headers): ParsedResponse {
    const hasFragments = headers.get('X-HyperChad-Fragments') === 'true';
    const deleteSelectorsHeader = headers.get('X-HyperChad-Delete-Selectors');
    const deleteSelectors: string[] = deleteSelectorsHeader
        ? JSON.parse(deleteSelectorsHeader)
        : [];

    if (!hasFragments) {
        // Simple response - just primary content
        return {
            primary: responseText,
            fragments: [],
            deleteSelectors,
        };
    }

    // Split by fragment marker
    const contents = responseText.split('\n<!--hyperchad-fragment-->\n');

    let primary: string | null = null;

    if (contents[0].length > 0) {
        primary = contents[0];
    }

    // Parse fragment elements
    const fragments: Fragment[] = [];

    for (let i = 1; i < contents.length; i++) {
        const content = contents[i];
        const split = content.indexOf('\n');
        const selector = content.substring(0, split);
        const fragment = content.substring(split + 1);
        const temp = document.createElement('template');
        const { html, style } = splitHtml(fragment);

        temp.innerHTML = html;

        // Get all top-level elements with IDs
        for (const element of Array.from(temp.content.children)) {
            if (!(element instanceof HTMLElement)) continue;
            if (style) {
                triggerHandlers('swapStyle', { id: element.id, style });
            }
            fragments.push({ selector, element });
        }
    }

    return { primary, fragments, deleteSelectors };
}

/**
 * Requests a route of `element`, and applies the HTML it answers with. A
 * failure without any raises the `v-request-failed` event. Never rejects.
 * Returns whether the request succeeded.
 */
async function requestRoute(
    element: HTMLElement,
    url: string,
    options: RequestInit & { method: string },
    signal?: AbortSignal,
): Promise<boolean> {
    let resp: Response | undefined;
    let text: string;

    try {
        resp = await elementFetch(url, options, element);
        if (signal?.aborted) return false;

        if (!resp.ok && (!isHtml(resp) || isGatewayError(resp.status))) {
            throw new Error(statusText(resp));
        }
        if (resp.status === 204 || !isHtml(resp)) return true;

        text = await resp.text();
    } catch (error) {
        // A newer request took its place
        if (signal?.aborted) return false;

        requestFailed({
            url,
            method: options.method,
            ...(resp && { status: resp.status }),
            error: errorText(error),
        });
        return false;
    } finally {
        if (options.method !== 'GET') dropPrefetches();
    }
    if (signal?.aborted) return false;

    if (!resp.ok && /^\s*<(!doctype|html)\b/i.test(text)) {
        // The error page of the app, which doesn't fit in an element
        triggerHandlers('swapDom', { html: text });
    } else {
        applyHtmlResponse(element, resp, text);
    }
    return resp.ok;
}

function applyHtmlResponse(
    element: HTMLElement,
    resp: Response,
    responseText: string,
) {
    const { primary, fragments, deleteSelectors } = parseResponse(
        responseText,
        resp.headers,
    );

    // Handle fragment swaps (by ID)
    for (const fragment of fragments) {
        const targets =
            fragment.selector === 'this'
                ? [element]
                : document.querySelectorAll(fragment.selector);

        for (const target of targets) {
            if (!(target instanceof HTMLElement)) continue;
            triggerHandlers('swapHtml', {
                target,
                html: fragment.element.outerHTML,
                strategy: 'this', // Always this for fragments
            });
        }
    }

    // Handle delete selectors
    for (let selector of deleteSelectors) {
        const child = selector.startsWith('> ');
        const target = child ? element : document;
        selector = child ? selector.substring(2) : selector;
        if (selector === '') element.remove();
        if (!selector) continue;

        target.querySelectorAll(selector).forEach((el) => el.remove());
    }

    // Handle primary swap (to triggering element)
    if (primary !== null) {
        handleResponse(element, primary);
    }

    // A swapped response has no <title>: the server sends the page title
    // percent-encoded instead. Without one, the title stays as it is.
    const title = resp.headers.get('X-HyperChad-Title');
    if (title !== null) {
        document.title = decodeURIComponent(title);
    }
}

/**
 * This will mutate the options argument passed in
 *
 * Returns whether the element has a route, and its request succeeded.
 */
export async function processRoute(
    element: HTMLElement,
    options: RequestInit = {},
): Promise<boolean> {
    const headers = new Headers(options.headers ?? {});
    if (!headers.has('hx-request')) {
        headers.set('hx-request', 'true');
    }
    options.headers = headers;

    for (const method of METHODS) {
        let route = element.getAttribute(`hx-${method}`);
        if (route) {
            // GET requests can't have body - convert FormData to query params
            if (method === 'GET' && options.body instanceof FormData) {
                route = appendQueryParams(route, options.body);
                delete options.body;
            }

            return requestRoute(element, route, { ...options, method });
        }
    }

    return false;
}

// Set while an element's own load fails, for styles that tell the user: with
// `retrying`, or `final` when it isn't tried again
const LOAD_FAILED_ATTR = 'data-hc-load-failed';

// What stops the latest automatic load of each element, for a newer one to
// take its place: an older answer must not overwrite a newer one
const latestLoads = new WeakMap<HTMLElement, () => void>();

/**
 * Loads the route of an element whose trigger fires by itself (`load`,
 * `revealed`). Nobody is there to repeat such a request, and a page that polls
 * gets its next one with the answer, so one that fails is tried again with
 * growing pauses, for as long as the element is in the page with this route.
 * Only a GET is: a request that may change something is sent once. An answer
 * that comes when the element no longer is, is dropped.
 */
function loadRoute(element: HTMLElement) {
    latestLoads.get(element)?.();

    const url = element.getAttribute('hx-get');
    if (!url) {
        latestLoads.delete(element);
        processRoute(element).catch((error) =>
            console.error('Failed to load route', error),
        );
        return;
    }

    const backoff = new Backoff();
    let request = new AbortController();
    const stop = () => {
        backoff.cancel();
        request.abort();
    };
    latestLoads.set(element, stop);

    const route = currentRoute(element);
    const isWanted = () =>
        element.isConnected &&
        latestLoads.get(element) === stop &&
        currentRoute(element) === route;

    const load = async () => {
        if (!isWanted()) return;

        const controller = new AbortController();
        request = controller;
        let timeout: ReturnType<typeof setTimeout> | undefined;
        let resp: Response;
        let text: string;
        try {
            const answer = elementFetch(
                url,
                {
                    method: 'GET',
                    headers: { 'hx-request': 'true' },
                    signal: controller.signal,
                },
                element,
            );
            // Started after the request, so that the equal limit of the
            // http-events plugin comes first and dispatches its event
            timeout = setTimeout(() => controller.abort(), LOAD_TIMEOUT_MS);
            resp = await answer;

            // The page of a server error (such as a proxy's "Bad Gateway")
            // must not replace the content, so it's a failure even as HTML
            if (!resp.ok && !isFinalStatus(resp.status)) {
                throw new Error(`HTTP ${resp.status}`);
            }
            text = await resp.text();
        } catch (error) {
            if (!isWanted()) return;
            element.setAttribute(LOAD_FAILED_ATTR, 'retrying');
            const pause = backoff.wait(() => void load());
            console.warn(`Failed to load ${url}, retry in ${pause}ms`, error);
            return;
        } finally {
            clearTimeout(timeout);
        }

        if (!isWanted()) return;

        if (resp.ok) {
            element.removeAttribute(LOAD_FAILED_ATTR);
        } else {
            element.setAttribute(LOAD_FAILED_ATTR, 'final');
            console.error(`Failed to load ${url}: HTTP ${resp.status}`);
        }
        if (resp.status === 204) return;
        if (!isHtml(resp)) {
            // Such as the answer to a request that only tells the server
            // something: there is nothing to show, and it did arrive
            if (resp.ok) console.warn(`The answer of ${url} is not HTML`);
            return;
        }

        try {
            applyHtmlResponse(element, resp, text);
        } catch (error) {
            // It did arrive, so asking again would bring the same
            console.error(`Failed to apply the answer of ${url}`, error);
        }
    };

    void load();
}

// Elements with hx-trigger="revealed" fire their route once, the first time
// they scroll into view, the way an infinite list asks for its next page
const revealedObserver = new IntersectionObserver((entries) => {
    for (const entry of entries) {
        if (!entry.isIntersecting) continue;

        const element = entry.target as HTMLElement;
        revealedObserver.unobserve(element);

        if (element.isConnected) {
            loadRoute(element);
        }
    }
});

// What an element's automatic route requests: its trigger and hx-* routes
function automaticRoute(element: HTMLElement, trigger: string): string {
    const routes = METHODS.map((method) =>
        element.getAttribute(`hx-${method.toLowerCase()}`),
    );

    return JSON.stringify([trigger, ...routes]);
}

function currentRoute(element: HTMLElement): string {
    return automaticRoute(element, element.getAttribute('hx-trigger') ?? '');
}

// The delayed load that each element waits for
const delayedLoads = new WeakMap<
    HTMLElement,
    { route: string; timer: ReturnType<typeof setTimeout> }
>();

onAttr('hx-trigger', ({ element, attr }) => {
    const { event, delay } = parseTrigger(attr);
    if (event !== 'load' && event !== 'revealed') return;
    if (!claimAutomaticRoute(element, automaticRoute(element, attr))) return;

    const route = currentRoute(element);
    const waiting = delayedLoads.get(element);
    // Rendered again while it waits: starting over could keep it from ever
    // loading, and a second timer would have it load twice from then on
    if (waiting?.route === route) return;
    clearTimeout(waiting?.timer);
    delayedLoads.delete(element);

    switch (event) {
        case 'load':
            if (delay === undefined) return loadRoute(element);
            // `load delay:2s` loads once the element has been in the page a
            // while, the way a status panel checks back on itself
            delayedLoads.set(element, {
                route,
                timer: setTimeout(() => {
                    delayedLoads.delete(element);
                    if (element.isConnected && currentRoute(element) === route)
                        loadRoute(element);
                }, delay),
            });
            return;
        case 'revealed':
            return revealedObserver.observe(element);
    }
});

const supportedTags: Record<string, boolean> = {
    BUTTON: true,
    A: true,
} as const;

for (const method of methods) {
    createEventDelegator('click', `hx-${method}`, (element, route, e) => {
        if (!route) return;
        if (!supportedTags[element.tagName]) return;

        e.preventDefault();

        void requestRoute(element, route, {
            method,
            headers: { 'hx-request': 'true' },
        });

        return false;
    });
}

/** A parsed hx-trigger value, following htmx's `event delay:200ms` syntax */
export interface RouteTrigger {
    event: string;
    delay?: number | undefined;
}

export function parseTrigger(value: string): RouteTrigger {
    const [event = '', ...modifiers] = value.trim().split(/\s+/);
    const delay = modifiers
        .map((modifier) => modifier.match(/^delay:(\d+(?:\.\d+)?)(ms|s)?$/))
        .find((match) => match !== null);

    if (!delay) return { event };

    const amount = Number(delay[1]);

    return { event, delay: delay[2] === 's' ? amount * 1000 : amount };
}

// The latest value request of each input, so a newer value can supersede it
const valueRequests = new WeakMap<HTMLElement, AbortController>();

// Sends an input's name and value to its hx-* route. A newer value supersedes
// the previous request for the same input, so its stale response is never
// swapped in. A superseded request still waiting in the queue is dropped and
// a GET in flight is aborted. A write already in flight is left to finish, so
// the server still receives the values in the order they were made.
function sendValue(element: HTMLElement) {
    const inputElement = element as
        | HTMLInputElement
        | HTMLSelectElement
        | HTMLTextAreaElement;
    const name = inputElement.name;
    const value = inputElement.value;

    for (const method of METHODS) {
        let route = element.getAttribute(`hx-${method.toLowerCase()}`);
        if (!route) continue;

        valueRequests.get(element)?.abort();
        const controller = new AbortController();
        valueRequests.set(element, controller);

        const options: RequestInit & { method: string } = {
            method,
            headers: { 'hx-request': 'true' },
        };

        if (method === 'GET') {
            options.signal = controller.signal;
            // Append as query parameter for GET requests
            if (name) {
                route = appendQueryParams(route, { name, value });
            }
        } else {
            // Use FormData for non-GET requests (matches form.ts pattern)
            if (name) {
                const formData = new FormData();
                formData.append(name, value);
                options.body = formData;
            }
        }

        void enqueueRoute(element, async () => {
            try {
                if (controller.signal.aborted) return;
                await requestRoute(element, route, options, controller.signal);
            } finally {
                if (valueRequests.get(element) === controller) {
                    valueRequests.delete(element);
                }
            }
        });
        return;
    }
}

const pendingValues = new WeakMap<HTMLElement, ReturnType<typeof setTimeout>>();

// hx-trigger="change" and hx-trigger="input" let <select>, <input> and
// <textarea> elements send their value as it changes. A delay modifier waits
// for the value to settle, so `input delay:200ms` searches as you type.
for (const eventType of ['change', 'input'] as const) {
    createEventDelegator(eventType, 'hx-trigger', (element, triggerValue) => {
        const { event, delay } = parseTrigger(triggerValue);
        if (event !== eventType) return;

        if (delay === undefined) {
            sendValue(element);
            return;
        }

        clearTimeout(pendingValues.get(element));
        pendingValues.set(
            element,
            setTimeout(() => {
                pendingValues.delete(element);
                sendValue(element);
            }, delay),
        );
    });
}
