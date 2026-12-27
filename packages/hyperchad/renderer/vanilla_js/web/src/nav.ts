import { on, onMessage } from './core';
import {
    Answer,
    beginNavigation,
    currentPage,
    dropPrefetches,
    pageOf,
    prefetches,
    readPage,
    showAnswer,
} from './nav-base';
import { LOAD_TIMEOUT_MS } from './response';

// How long a page that was loaded ahead may wait for its click, since it can
// be out of date after that
const PREFETCH_MS = 10_000;

onMessage('view', dropPrefetches);
onMessage('partial_view', dropPrefetches);

async function load(url: string): Promise<Answer> {
    const controller = new AbortController();
    const request = fetch(url, { signal: controller.signal });
    const timeout = setTimeout(
        () => controller.abort(new Error('The page took too long to load')),
        LOAD_TIMEOUT_MS,
    );
    try {
        return await readPage(url, 'GET', request);
    } finally {
        clearTimeout(timeout);
    }
}

function prefetch(url: string) {
    if (prefetches.has(url)) return;

    const request = load(url);
    prefetches.set(url, request);
    void request.then((answer) => {
        const drop = () => {
            if (prefetches.get(url) === request) prefetches.delete(url);
        };
        const failed =
            answer.type === 'failure' || (answer.type === 'page' && !answer.ok);
        if (failed) drop();
        else setTimeout(drop, PREFETCH_MS);
    });
}

// The page of the document, which `window.location` is ahead of while the
// user goes back or forward
let shownPage = currentPage();
on('swapDom', ({ url }) => {
    if (typeof url === 'string') shownPage = pageOf(url);
});

let loading:
    | { url: string; restored: boolean; isLatest: () => boolean }
    | undefined;

async function show(
    url: string,
    request: Promise<Answer>,
    restored: boolean = false,
) {
    const isLatest = beginNavigation();
    loading = { url, restored, isLatest };

    const answer = await request;
    if (!isLatest()) return;

    loading = undefined;
    if (answer.type === 'other') {
        // The browser knows what to do with a download or an image
        window.location.assign(url);
        return;
    }
    showAnswer(answer, restored);
}

export function navigate(url: string) {
    // What was loaded ahead can be from before the action that navigates
    dropPrefetches();

    if (new URL(url, window.location.href).origin !== window.location.origin) {
        window.location.assign(url);
    } else {
        void show(url, load(url));
    }
    return false;
}

/** The URL of the link an event is on, if it leads to another page of this site */
function linkUrl(event: Event): string | undefined {
    if (!(event.target instanceof Element)) return;

    const link = event.target.closest('a');
    const href = link?.getAttribute('href');
    if (!link || href?.[0] !== '/') return;
    if (link.hasAttribute('download')) return;
    if (link.getAttribute('hx-preload') === 'false') return;

    // An explicit `_self` has the browser load the page, which can follow a
    // redirect to another site
    const target = link.getAttribute('target')?.toLowerCase() ?? '';
    if (!['', 'self'].includes(target)) return;

    // `//host` is another site
    const { origin, hash } = new URL(href, window.location.href);
    if (origin !== window.location.origin) return;
    if (hash && pageOf(href) === currentPage()) return;

    return href;
}

document.addEventListener(
    'mouseenter',
    (event) => {
        const url = linkUrl(event);
        if (url !== undefined) prefetch(url);
    },
    true,
);

document.addEventListener(
    'click',
    (event) => {
        const url = linkUrl(event);
        if (url === undefined) {
            // It may change what the pages loaded ahead show
            dropPrefetches();
            return;
        }

        // Such as to open a new tab or window, or to save the link
        if (
            event.button !== 0 ||
            event.ctrlKey ||
            event.metaKey ||
            event.shiftKey ||
            event.altKey
        ) {
            return;
        }

        event.preventDefault();
        // The second click of a double-click. A later one tries again.
        const isLoading =
            loading?.isLatest() && loading.url === url && !loading.restored;
        if (event.detail > 1 && isLoading) return;

        const request = prefetches.get(url) ?? load(url);
        prefetches.delete(url);
        void show(url, request);
    },
    true,
);

document.addEventListener('submit', dropPrefetches, true);

window.addEventListener('popstate', () => {
    if (currentPage() === shownPage) {
        // Only the fragment changed, or the page being restored isn't wanted
        // any more
        if (loading?.restored && loading.isLatest()) beginNavigation();
        return;
    }

    const url = currentPage() + window.location.hash;
    void show(url, load(url), true);
});

declare global {
    interface Window {
        navigate: typeof navigate;
    }
}

window['navigate'] = navigate;
