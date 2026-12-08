export const EVENT = {
    domLoad: 'DOM_LOAD',
    swapDom: 'SWAP_DOM',
    swapHtml: 'SWAP_HTML',
    swapStyle: 'SWAP_STYLE',
} as const;

export const methods = ['GET', 'POST', 'PUT', 'DELETE', 'PATCH'];

/**
 * Appends form data or a single key/value pair as query parameters to a URL.
 * Used for GET requests where body is not allowed.
 */
export function appendQueryParams(
    url: string,
    data: FormData | { name: string; value: string } | null,
): string {
    if (!data) return url;

    const params = new URLSearchParams();

    if (data instanceof FormData) {
        for (const [key, value] of data.entries()) {
            if (typeof value === 'string') {
                params.append(key, value);
            }
        }
    } else if (data.name) {
        params.append(data.name, data.value);
    }

    const queryString = params.toString();
    if (!queryString) return url;

    const separator = url.includes('?') ? '&' : '?';
    return `${url}${separator}${queryString}`;
}

export type SwapStrategy =
    | 'children'
    | 'this'
    | 'beforebegin'
    | 'afterbegin'
    | 'beforeend'
    | 'afterend'
    | 'delete'
    | 'none';

export type EventPayloads = {
    domLoad: {
        initial: boolean;
        navigation: boolean;
        elements: HTMLElement[];
    };
    swapDom: {
        html: string | HTMLElement;
        url?: string | undefined;
        replace?: boolean | undefined;
    };
    swapHtml: {
        target: string | HTMLElement;
        html: string | HTMLElement;
        strategy: SwapStrategy;
    };
    swapStyle: {
        id: string;
        style: string | HTMLElement;
    };
    onAttr: {
        element: HTMLElement;
        attr: string;
    };
    onElement: {
        element: HTMLElement;
    };
};

export type ElementFetch = (
    input: RequestInfo | URL,
    init?: RequestInit,
    element?: HTMLElement,
) => Promise<Response>;

export function elementFetch(
    input: RequestInfo | URL,
    init?: RequestInit,
    element?: HTMLElement,
): Promise<Response> {
    return (fetch as ElementFetch)(input, init, element);
}

export type EventType = keyof typeof EVENT;
export type EventPayloadType = keyof EventPayloads;
export type Handler<T extends EventPayloadType> = (
    payload: EventPayloads[T],
) => void;

type Handlers = { [K in EventType]: Handler<K>[] };

const handlers: Handlers = {} as Handlers;

export function on<T extends EventType>(event: T, handler: Handler<T>): void {
    let array = handlers[event];

    if (!array) {
        array = [];
        handlers[event] = array;
    }

    array.push(handler);
}

type ElementHandler = Handler<'onElement'>;
const elementHandlers: ElementHandler[] = [];

export function onElement(handler: ElementHandler): void {
    elementHandlers.push(handler);
}

type AttrHandlers = { [attr: string]: Handler<'onAttr'>[] };
const attrHandlers: AttrHandlers = {} as AttrHandlers;

export function onAttr(attr: string, handler: Handler<'onAttr'>): void {
    let array = attrHandlers[attr];

    if (!array) {
        array = [];
        attrHandlers[attr] = array;
    }

    array.push(handler);
    document.querySelectorAll<HTMLElement>(`[${attr}]`).forEach((element) => {
        const value = element.getAttribute(attr);
        if (value) {
            handleError(`attr:${attr}`, () =>
                handler({ element, attr: decodeHtml(value) }),
            );
        }
    });
}

export function onAttrValue(
    attr: string,
    value: string,
    handler: Handler<'onAttr'>,
): void {
    onAttr(attr, ({ element, attr: attrValue }) => {
        if (attrValue === value) {
            handler({ element, attr: decodeHtml(attr) });
        }
    });
}

export type MessageHandler = (data: string, id?: string | undefined) => void;
type MessageHandlers = { [type: string]: MessageHandler[] };

const messageHandlers: MessageHandlers = {} as MessageHandlers;

export function onMessage(type: string, handler: MessageHandler): void {
    let array = messageHandlers[type];

    if (!array) {
        array = [];
        messageHandlers[type] = array;
    }

    array.push(handler);
}

export function triggerMessage(
    type: string,
    data: string,
    id?: string | undefined,
): void {
    messageHandlers[type]?.forEach((handler) => {
        handleError(`message:${type}`, () => handler(data, id));
    });
}

export function triggerHandlers<T extends EventType>(
    event: T,
    payload: EventPayloads[T],
): void {
    handlers[event]?.forEach((handler) => {
        handleError(`event:${event}`, () => handler(payload));
    });
}

document.addEventListener('DOMContentLoaded', (event) => {
    const document = event.target as Document;
    const html = document.children[0] as HTMLHtmlElement;
    triggerHandlers('domLoad', {
        initial: true,
        navigation: false,
        elements: [html],
    });
});

export function removeElementStyles(triggerId: string | undefined): void {
    if (triggerId) {
        document.querySelectorAll(`[v-id="${triggerId}"]`).forEach((style) => {
            style.remove();
        });
    }
}

export function htmlToStyle(
    html: string,
    triggerId: string,
): HTMLStyleElement | undefined {
    const styleContainer = document.createElement('div');
    styleContainer.innerHTML = html;
    const style = styleContainer.children[0] as HTMLStyleElement;
    style.setAttribute('v-id', triggerId);
    return style;
}

export function splitHtml(html: string): {
    html: string;
    style?: string | undefined;
} {
    const start = html.indexOf('\n\n');

    if (start > 0) {
        return {
            html: html.substring(start + 2),
            style: html.substring(0, start),
        };
    }

    return { html };
}

export function decodeHtml(html: string) {
    const txt = document.createElement('textarea');
    txt.innerHTML = html;
    return txt.value;
}

let processedElements = new WeakSet<HTMLElement>();

export function clearProcessedElements() {
    processedElements = new WeakSet<HTMLElement>();
}

// The automatic route (`load`, `revealed`) each element last fired, as a
// render delivered it. Re-scanning a morphed subtree reprocesses retained
// elements, but must not repeat their automatic routes: those fire once each
// time a render delivers the element, or when its route changes.
const automaticRoutes = new WeakMap<HTMLElement, string>();

/** Whether `element` should fire its automatic `route` now, recording that it did */
export function claimAutomaticRoute(
    element: HTMLElement,
    route: string,
): boolean {
    if (automaticRoutes.get(element) === route) return false;

    automaticRoutes.set(element, route);
    return true;
}

/**
 * Marks the elements a render just delivered, so their automatic routes fire
 * again. A `children` swap delivers only the target's descendants; a swap of
 * the target itself, or of the whole document, delivers the root too.
 */
export function renewDelivered(root: HTMLElement, includeRoot: boolean) {
    if (includeRoot) automaticRoutes.delete(root);

    root.querySelectorAll<HTMLElement>('*').forEach((element) =>
        automaticRoutes.delete(element),
    );
}

onElement(({ element }) => {
    for (const key in attrHandlers) {
        const attr = element.getAttribute(key);

        if (!attr) continue;

        attrHandlers[key].forEach((handler) => {
            handleError(`attr:${key}`, () =>
                handler({ element, attr: decodeHtml(attr) }),
            );
        });
    }
});

export function processElement(element: HTMLElement, force: boolean = false) {
    if (!(element instanceof HTMLElement)) {
        return;
    }

    if (!force && processedElements.has(element)) {
        return;
    }

    processedElements.add(element);

    elementHandlers.forEach((handler) => {
        handleError('element', () => handler({ element }));
    });

    for (const child of element.children) {
        processElement(child as HTMLElement, force);
    }
}

export function handleError<T>(type: string, func: () => T): T | undefined {
    try {
        return func();
    } catch (e) {
        console.error(`${type} failed`, e);
    }
}

type EventHandler = (element: HTMLElement, attr: string, event: Event) => void;
const globalListeners: { [key: string]: EventHandler[] } = {};

export function createEventDelegator(
    eventType: string,
    attrName: string,
    handler: EventHandler,
) {
    let listeners = globalListeners[eventType];
    if (!listeners) {
        listeners = [];
    }
    listeners.push(handler);

    document.addEventListener(
        eventType,

        (event: Event) => {
            const target = event.target as HTMLElement;
            if (!target) return;

            // Find the element with the attribute by walking up the DOM tree
            let currentElement = target;
            while (currentElement && currentElement !== document.body) {
                const attr = currentElement.getAttribute(attrName);
                if (attr) {
                    listeners.forEach((handler) => {
                        handleError(`delegate:${eventType}:${attrName}`, () =>
                            handler(currentElement, attr, event),
                        );
                    });
                    return;
                }
                currentElement = currentElement.parentElement as HTMLElement;
            }
        },
        true,
    );
}

on('domLoad', ({ elements }) =>
    elements.forEach((element) => {
        if (!(element instanceof HTMLElement)) {
            return;
        }

        processElement(element);
    }),
);

if (document.readyState !== 'loading') {
    processElement(document.documentElement);
}
on('swapStyle', ({ id, style }) => {
    removeElementStyles(id);

    if (!style) return;

    const styleElement =
        typeof style === 'string' ? htmlToStyle(style, id) : style;

    if (!styleElement) return;

    document.head.appendChild(styleElement);
});
onMessage('view', (html) => triggerHandlers('swapDom', { html }));
onMessage('partial_view', (data, id) => {
    if (!id) return;

    const { html, style } = splitHtml(data);

    if (style && style !== '<style></style>') {
        triggerHandlers('swapStyle', { style, id });
    }

    triggerHandlers('swapHtml', { html, strategy: 'this', target: `#${id}` });
});

type V = { genUuid: () => string };

declare global {
    interface Window {
        globalV: V;
    }
}

export const v = {} as V;

window['globalV'] = v;
