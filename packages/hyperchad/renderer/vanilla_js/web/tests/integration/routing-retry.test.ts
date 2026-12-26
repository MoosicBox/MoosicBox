import { beforeEach, describe, expect, vi } from 'vitest';
import { http, HttpResponse } from 'msw';
import { test } from '../helpers/test-extend';

const HTML = { headers: { 'content-type': 'text/html' } };

const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

// Ends the pause before the next retry
const online = () => window.dispatchEvent(new Event('online'));

async function load(html: string) {
    const { processElement } = await import('../../src/core');
    await import('../../src/idiomorph');
    await import('../../src/routing');

    document.body.innerHTML = html;
    processElement(document.body, true);
}

const content = () => document.getElementById('poll')?.textContent;

const failed = () =>
    document.getElementById('poll')?.getAttribute('data-hc-load-failed');

describe('a route that loads by itself and fails', () => {
    beforeEach(() => {
        document.body.innerHTML = '';
    });

    test.each([
        ['a network error', () => HttpResponse.error()],
        [
            'a server error that is not HTML',
            () => HttpResponse.json({ error: 'starting' }, { status: 503 }),
        ],
        [
            'the HTML page of a server error',
            () =>
                new HttpResponse('<h1>Bad Gateway</h1>', {
                    ...HTML,
                    status: 502,
                }),
        ],
        ['a rate limit', () => new HttpResponse(null, { status: 429 })],
    ])('keeps polling after %s', async (_, fail) => {
        const { worker } = await import('../mocks/browser');
        let requests = 0;
        worker.use(
            http.get('/api/poll', () => {
                requests++;
                if (requests === 2) return fail();
                return new HttpResponse(
                    requests < 4
                        ? `<div id="poll" hx-get="/api/poll" hx-trigger="load delay:20ms" hx-swap="this">${requests}</div>`
                        : '<div id="poll">Done</div>',
                    HTML,
                );
            }),
        );

        await load(
            '<div id="poll" hx-get="/api/poll" hx-trigger="load delay:20ms" hx-swap="this">0</div>',
        );

        await vi.waitFor(() => expect(requests).toBe(2), { timeout: 3000 });
        await wait(200);
        // Until it succeeds, the page keeps what it shows, and says so
        expect(content()).toBe('1');
        expect(failed()).toBe('retrying');

        await vi.waitFor(() => expect(content()).toBe('Done'), {
            timeout: 5000,
        });
        expect(requests).toBe(4);
        expect(failed()).toBeNull();
    });

    test.each([
        ['gets no answer', () => new Promise<Response>(() => {})],
        [
            'gets an answer that never ends',
            async () => new Response(new ReadableStream(), HTML),
        ],
    ])('is tried again when it %s', async (_, hang) => {
        await load('');
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
        let requests = 0;
        // As a browser does, an abort ends the request and its content
        const fetch = vi
            .spyOn(window, 'fetch')
            .mockImplementation(async (_url, init) => {
                if (++requests > 1) {
                    return new Response('<div id="poll">Done</div>', HTML);
                }
                const aborted = new Promise<never>((_, reject) =>
                    init?.signal?.addEventListener('abort', () =>
                        reject(init.signal?.reason),
                    ),
                );
                const response = await Promise.race([hang(), aborted]);
                response.text = () => aborted;
                return response;
            });
        try {
            await load(
                '<div id="poll" hx-get="/api/poll" hx-trigger="load"></div>',
            );
            await vi.advanceTimersByTimeAsync(29_000);
            expect(failed()).toBeNull();
            await vi.advanceTimersByTimeAsync(1_000);
            expect(failed()).toBe('retrying');
            await vi.advanceTimersByTimeAsync(1_000);
            expect(requests).toBe(2);
            vi.useRealTimers();
            await vi.waitFor(() => expect(content()).toBe('Done'));
        } finally {
            vi.useRealTimers();
            fetch.mockRestore();
        }
    });

    test('an answer that arrived without HTML is not asked for again', async ({
        worker,
    }) => {
        let requests = 0;
        worker.use(
            http.get('/api/poll', () => {
                requests++;
                return HttpResponse.json({ seen: true });
            }),
        );

        await load(
            '<div id="poll" hx-get="/api/poll" hx-trigger="load">Kept</div>',
        );
        await vi.waitFor(() => expect(requests).toBe(1), { timeout: 3000 });
        await wait(200);
        online();
        await wait(1200);
        expect(requests).toBe(1);
        expect(content()).toBe('Kept');
        expect(failed()).toBeNull();
    });

    test('is tried again without a delay in its trigger, at once when online', async ({
        worker,
    }) => {
        let requests = 0;
        worker.use(
            http.get('/api/poll', () => {
                requests++;
                return requests < 4
                    ? HttpResponse.error()
                    : new HttpResponse('<div id="poll">Done</div>', HTML);
            }),
        );

        await load(
            '<div id="poll" hx-get="/api/poll" hx-trigger="load"></div>',
        );

        // Three pauses of a second and more take longer than this
        const start = Date.now();
        await vi.waitFor(
            () => {
                online();
                expect(content()).toBe('Done');
            },
            { timeout: 2500, interval: 100 },
        );
        expect(Date.now() - start).toBeLessThan(2500);
    });

    test('a revealed route is tried again', async ({ worker }) => {
        let requests = 0;
        worker.use(
            http.get('/api/poll', () => {
                requests++;
                return requests === 1
                    ? HttpResponse.error()
                    : new HttpResponse('<div id="poll">Done</div>', HTML);
            }),
        );

        await load(
            '<div id="poll" hx-get="/api/poll" hx-trigger="revealed">More</div>',
        );

        await vi.waitFor(() => expect(content()).toBe('Done'), {
            timeout: 5000,
        });
    });

    test.each([401, 403, 404, 410])('%i is final', async (status) => {
        const { worker } = await import('../mocks/browser');
        let requests = 0;
        worker.use(
            http.get('/api/poll', () => {
                requests++;
                return new HttpResponse(null, { status });
            }),
        );

        await load(
            '<div id="poll" hx-get="/api/poll" hx-trigger="load"></div>',
        );
        await vi.waitFor(() => expect(requests).toBe(1), { timeout: 3000 });
        await wait(200);
        online();
        await wait(1200);
        expect(requests).toBe(1);
        expect(failed()).toBe('final');
    });

    test('stops once its element has left the page or has another route', async ({
        worker,
    }) => {
        const requests: string[] = [];
        worker.use(
            http.get('/api/:name', ({ params }) => {
                requests.push(String(params.name));
                return HttpResponse.error();
            }),
        );

        await load(
            '<div id="gone" hx-get="/api/gone" hx-trigger="load"></div>' +
                '<div id="changed" hx-get="/api/changed" hx-trigger="load"></div>',
        );
        await vi.waitFor(() => expect(requests).toHaveLength(2), {
            timeout: 3000,
        });
        await wait(200);

        document.getElementById('gone')?.remove();
        document.getElementById('changed')?.removeAttribute('hx-trigger');
        online();
        await wait(1200);
        expect(requests).toHaveLength(2);
    });

    test('an element that is rendered again meanwhile has one retry', async ({
        worker,
    }) => {
        let requests = 0;
        worker.use(
            http.get('/api/poll', () => {
                requests++;
                return HttpResponse.error();
            }),
        );
        const poll =
            '<div id="poll" hx-get="/api/poll" hx-trigger="load"></div>';

        await load(`<div id="parent">${poll}</div>`);
        const { triggerHandlers } = await import('../../src/core');
        await vi.waitFor(() => expect(requests).toBe(1), { timeout: 3000 });
        await wait(200);

        triggerHandlers('swapHtml', {
            target: '#parent',
            html: `<div id="parent">${poll}</div>`,
            strategy: 'this',
        });
        await vi.waitFor(() => expect(requests).toBe(2), { timeout: 3000 });
        await wait(200);

        online();
        await wait(300);
        expect(requests).toBe(3);
    });
});

describe('a route that loads by itself and is rendered again', () => {
    test('drops an older answer that comes after a newer one', async ({
        worker,
    }) => {
        let release: () => void = () => {};
        const blocked = new Promise<void>((resolve) => {
            release = resolve;
        });
        let oldRequested = false;
        const answer = (text: string) =>
            new HttpResponse(
                `\n<!--hyperchad-fragment-->\n#shown\n<div id="shown">${text}</div>`,
                {
                    headers: {
                        ...HTML.headers,
                        'X-HyperChad-Fragments': 'true',
                    },
                },
            );
        worker.use(
            http.get('/api/old', async () => {
                oldRequested = true;
                await blocked;
                return answer('old');
            }),
            http.get('/api/new', () => answer('new')),
        );
        const page = (route: string) =>
            `<div id="page"><div id="poll" hx-get="${route}" hx-trigger="load"></div></div>`;

        await load(`${page('/api/old')}<div id="shown"></div>`);
        await vi.waitFor(() => expect(oldRequested).toBe(true));

        const { triggerHandlers } = await import('../../src/core');
        triggerHandlers('swapHtml', {
            target: '#page',
            html: page('/api/new'),
            strategy: 'this',
        });
        const shown = () => document.getElementById('shown')?.textContent;
        await vi.waitFor(() => expect(shown()).toBe('new'), { timeout: 3000 });

        release();
        await wait(300);
        expect(shown()).toBe('new');
    });

    test('drops an answer that comes after its element has left', async ({
        worker,
    }) => {
        let requested = false;
        worker.use(
            http.get('/api/poll', async () => {
                requested = true;
                await wait(200);
                return new HttpResponse('<p>late</p>', HTML);
            }),
        );

        await load(
            '<div id="poll" hx-get="/api/poll" hx-trigger="load" hx-target="#shown" hx-swap="children"></div>' +
                '<div id="shown">kept</div>',
        );
        await vi.waitFor(() => expect(requested).toBe(true));
        document.getElementById('poll')?.remove();
        await wait(500);
        expect(document.getElementById('shown')?.textContent).toBe('kept');
    });

    test('loads once after its delay', async ({ worker }) => {
        let requests = 0;
        worker.use(
            http.get('/api/poll', () => {
                requests++;
                return new HttpResponse('<div id="poll">Done</div>', HTML);
            }),
        );
        const page = (text: string) =>
            `<div id="page">${text}<div id="poll" hx-get="/api/poll" hx-trigger="load delay:300ms" hx-target="#shown" hx-swap="children"></div></div>`;

        await load(`${page('0')}<div id="shown"></div>`);
        const { triggerHandlers } = await import('../../src/core');
        for (const text of ['1', '2']) {
            await wait(50);
            triggerHandlers('swapHtml', {
                target: '#page',
                html: page(text),
                strategy: 'this',
            });
        }

        await wait(1000);
        expect(requests).toBe(1);
    });
});

describe('a request that must not be repeated', () => {
    test.each([
        ['a click', '<button id="go" hx-post="/api/write">Go</button>'],
        [
            'a click that reads',
            '<button id="go" hx-get="/api/write">Go</button>',
        ],
        [
            'a form',
            '<form hx-post="/api/write"><button id="go" type="submit">Go</button></form>',
        ],
        [
            'a write that loads by itself',
            '<div hx-post="/api/write" hx-trigger="load"></div>',
        ],
    ])('%s is sent once', async (_, html) => {
        const { worker } = await import('../mocks/browser');
        await import('../../src/form');
        let requests = 0;
        worker.use(
            http.all('/api/write', () => {
                requests++;
                return new HttpResponse(null, { status: 503 });
            }),
        );

        await load(html);
        document.getElementById('go')?.click();

        await vi.waitFor(() => expect(requests).toBe(1), { timeout: 3000 });
        await wait(200);
        online();
        await wait(1200);
        expect(requests).toBe(1);
    });
});
