import { describe, expect, beforeEach, vi } from 'vitest';
import { delay, http, HttpResponse } from 'msw';
import type { SetupWorker } from 'msw/browser';
import { triggerMessage } from '../../src/core';
import { triggerAction } from '../../src/actions';
import '../../src/form';
import '../../src/routing';
import '../../src/idiomorph';
import { navigate } from '../../src/nav';
import { readPage } from '../../src/nav-base';
import type { RequestFailure } from '../../src/response';
import { test } from '../helpers/test-extend';
import { waitForEvent } from '../helpers/dom';

const page = (id: string, head = '') =>
    `<!DOCTYPE html><html><head>${head}</head><body><div id="${id}">${id}</div></body></html>`;

const shows = (id: string) =>
    expect.poll(() => Boolean(document.getElementById(id))).toBe(true);

const path = () => location.pathname + location.search + location.hash;

function addLink(href: string, attrs: Record<string, string> = {}) {
    const link = document.createElement('a');
    link.setAttribute('href', href);
    Object.entries(attrs).forEach(([k, v]) => link.setAttribute(k, v));
    link.textContent = href;
    document.body.appendChild(link);
    return link;
}

const hover = (element: Element) =>
    element.dispatchEvent(new MouseEvent('mouseenter'));

/** Clicks, and returns whether the browser was kept from following the link */
function click(element: Element, init: MouseEventInit = {}): boolean {
    let handled = false;
    window.addEventListener(
        'click',
        (event) => {
            handled = event.defaultPrevented;
            event.preventDefault();
        },
        { once: true },
    );
    element.dispatchEvent(
        new MouseEvent('click', { bubbles: true, cancelable: true, ...init }),
    );
    return handled;
}

/** Counts the requests of each page. The answer of a slow one is delayed. */
function serve(worker: SetupWorker, slow: Record<string, number> = {}) {
    const requests: string[] = [];
    worker.use(
        http.get('/pages/:id', async ({ params }) => {
            const id = params.id as string;
            requests.push(id);
            await delay(slow[id] ?? 0);
            return HttpResponse.html(page(id));
        }),
    );
    return requests;
}

const pause = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

describe('nav', () => {
    beforeEach(() => {
        document.body.innerHTML = '';
        window.history.replaceState({}, '', '/start');
        // Drops what the test before loaded ahead
        document.body.click();
    });

    describe('navigate()', () => {
        test('replaces the current page, and loads it anew', async ({
            worker,
        }) => {
            let revision = 1;
            worker.use(
                http.get('/game', () =>
                    HttpResponse.html(page(`revision-${revision++}`)),
                ),
            );
            const entries = history.length;
            window.history.replaceState({}, '', '/game');

            hover(addLink('/game'));
            navigate('/game');

            await shows('revision-2');
            expect(history.length).toBe(entries);
        });

        test('takes the page title from the navigated document', async ({
            worker,
        }) => {
            worker.use(
                http.get('/albums', () =>
                    HttpResponse.html(page('albums', '<title>Albums</title>')),
                ),
            );

            document.title = 'Home';
            navigate('/albums');

            await shows('albums');
            expect(document.title).toBe('Albums');
        });

        test('shows the URL that it was redirected to', async ({ worker }) => {
            serve(worker);
            worker.use(
                http.get('/old', () => HttpResponse.redirect('/pages/new')),
            );
            navigate('/old');
            await shows('new');
            expect(path()).toBe('/pages/new');
        });
    });

    describe('links', () => {
        test('a click uses the request that hovering began', async ({
            worker,
        }) => {
            const requests = serve(worker, { slow: 100 });

            for (const [id, wait] of [
                ['slow', 0],
                ['loaded', 100],
            ] as const) {
                const link = addLink(`/pages/${id}`);
                hover(link);
                hover(link);
                await pause(wait);
                expect(click(link)).toBe(true);
                await shows(id);
                expect(path()).toBe(`/pages/${id}`);
            }
            expect(requests).toEqual(['slow', 'loaded']);

            // It's used once
            click(addLink('/pages/slow'));
            await shows('slow');
            expect(requests).toEqual(['slow', 'loaded', 'slow']);
        });

        test('a page loaded ahead is dropped by another click', async ({
            worker,
        }) => {
            const requests = serve(worker);
            const link = addLink('/pages/a');
            hover(link);
            await vi.waitFor(() => expect(requests).toEqual(['a']));
            document.body.click();
            click(link);
            await shows('a');
            expect(requests).toEqual(['a', 'a']);
        });

        test('a double-click loads the page once', async ({ worker }) => {
            const requests = serve(worker, { a: 50 });
            const link = addLink('/pages/a');
            click(link);
            expect(click(link, { detail: 2 })).toBe(true);
            await shows('a');
            expect(requests).toEqual(['a']);
        });

        test('a click tries again while the page hangs', async ({ worker }) => {
            for (const [id, prepare] of [
                ['clicked', click],
                ['hovered', hover],
            ] as const) {
                let requests = 0;
                worker.use(
                    http.get(`/pages/${id}`, async () => {
                        if (requests++ === 0) await delay('infinite');
                        return HttpResponse.html(page(id));
                    }),
                );
                const link = addLink(`/pages/${id}`);
                prepare(link);
                await vi.waitFor(() => expect(requests).toBe(1));
                // This one takes the page that is loaded ahead, if any
                if (prepare === hover) click(link);
                click(link, { detail: 1 });
                await shows(id);
                expect(requests).toBe(2);
            }
        });

        test('a page that hangs fails after 30 seconds', async ({ worker }) => {
            const requested = vi.fn();
            worker.use(
                http.get('/pages/hangs', async () => {
                    requested();
                    await delay('infinite');
                }),
            );
            const raised = waitForEvent<RequestFailure>('v-request-failed');
            vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
            try {
                click(addLink('/pages/hangs'));
                await vi.waitFor(() => expect(requested).toHaveBeenCalled());
                vi.advanceTimersByTime(30_000);
            } finally {
                vi.useRealTimers();
            }
            expect((await raised).detail).toMatchObject({
                url: '/pages/hangs',
                error: 'The page took too long to load',
            });
            expect(path()).toBe('/start');
        });

        describe('a page loaded ahead is dropped by', () => {
            // Each begins what changes the state, and ends with it changed
            const changes: [string, () => void][] = [
                ['a view', () => triggerMessage('view', page('view'))],
                [
                    'a partial view',
                    () => triggerMessage('partial_view', '<p id="x"></p>', 'x'),
                ],
                ['an action', () => triggerAction({ action: 'Play' })],
                [
                    'a request of a button',
                    () => {
                        document.body.insertAdjacentHTML(
                            'beforeend',
                            '<button hx-post="/change"></button>',
                        );
                        document.querySelector('button')!.click();
                    },
                ],
                [
                    'the route of a form',
                    () => {
                        document.body.insertAdjacentHTML(
                            'beforeend',
                            '<form hx-post="/change"></form>',
                        );
                        document.querySelector('form')!.requestSubmit();
                    },
                ],
                [
                    'the action of a form',
                    () => {
                        document.body.insertAdjacentHTML(
                            'beforeend',
                            '<form action="/change" method="post"></form>',
                        );
                        document.querySelector('form')!.requestSubmit();
                    },
                ],
            ];

            for (const [name, change] of changes) {
                test(name, async ({ worker }) => {
                    const requests = serve(worker);
                    let changed = 0;
                    const answer = async () => {
                        await delay(100);
                        changed++;
                        return new HttpResponse(null, { status: 204 });
                    };
                    worker.use(
                        http.post('/change', answer),
                        http.post('/$action', answer),
                    );
                    const isRequest = !name.endsWith('view');

                    // While a request runs, the page still shows the old state
                    if (isRequest) change();
                    const link = addLink('/pages/a');
                    hover(link);
                    await vi.waitFor(() => expect(requests).toEqual(['a']));
                    if (isRequest) {
                        expect(changed).toBe(0);
                        await vi.waitFor(() => expect(changed).toBe(1));
                        await pause(50);
                    } else {
                        change();
                    }

                    const again = addLink('/pages/a');
                    click(again);
                    await shows('a');
                    expect(requests).toEqual(['a', 'a']);
                });
            }
        });

        test('only the newest navigation is shown', async ({ worker }) => {
            serve(worker, { first: 200, second: 100 });
            click(addLink('/pages/first'));
            navigate('/pages/second');
            click(addLink('/pages/third'));

            await shows('third');
            await pause(300);
            expect(document.getElementById('third')).not.toBeNull();
            expect(path()).toBe('/pages/third');
        });

        test('are followed from an icon in them', async ({ worker }) => {
            serve(worker);
            const link = addLink('/pages/icon');
            link.innerHTML = '<svg><path d="M0 0"/></svg>';
            expect(click(link.querySelector('path')!)).toBe(true);
            await shows('icon');
        });

        test('are left to the browser when it does more with them', async ({
            worker,
        }) => {
            const requests = serve(worker);

            for (const init of [
                { ctrlKey: true },
                { metaKey: true },
                { shiftKey: true },
                { altKey: true },
                { button: 1 },
            ]) {
                expect(click(addLink('/pages/a'), init)).toBe(false);
            }
            for (const [href, attrs] of [
                ['/pages/a', { target: '_blank' }],
                ['/pages/a', { target: 'player' }],
                ['/pages/a', { target: '_self' }],
                ['/pages/a', { download: '' }],
                ['/pages/a', { 'hx-preload': 'false' }],
                ['//example.com/pages/a', {}],
                ['https://example.com/pages/a', {}],
                ['/start#part', {}],
                ['#part', {}],
            ] as [string, Record<string, string>][]) {
                const link = addLink(href, attrs);
                hover(link);
                expect(click(link), link.outerHTML).toBe(false);
            }
            await pause(50);
            expect(requests).toEqual([]);

            for (const target of ['', 'self']) {
                expect(click(addLink('/pages/a', { target }))).toBe(true);
            }
            await shows('a');
        });
    });

    describe('back and forward', () => {
        test('show the page of the address', async ({ worker }) => {
            serve(worker);
            for (const id of ['one', 'two', 'three']) {
                click(addLink(`/pages/${id}`));
                await shows(id);
            }

            history.back();
            await shows('two');
            expect(path()).toBe('/pages/two');
            history.back();
            await shows('one');
            history.go(2);
            await shows('three');
            expect(path()).toBe('/pages/three');
        });

        test('win over a click that is still loading', async ({ worker }) => {
            serve(worker, { slow: 200 });
            for (const id of ['one', 'two']) {
                click(addLink(`/pages/${id}`));
                await shows(id);
            }
            click(addLink('/pages/slow'));
            history.back();
            await shows('one');
            await pause(300);
            expect(path()).toBe('/pages/one');
            expect(document.getElementById('one')).not.toBeNull();
        });

        test('leave the page alone when only the fragment changes', async ({
            worker,
        }) => {
            const requests = serve(worker);
            click(addLink('/pages/one'));
            await shows('one');

            location.hash = 'part';
            const moved = waitForEvent('popstate');
            history.back();
            await moved;
            await pause(50);
            expect(requests).toEqual(['one']);
        });
    });

    describe('failures', () => {
        const failed = () =>
            waitForEvent<RequestFailure>('v-request-failed').then(
                (event) => event.detail,
            );

        test('keep the page and raise an event', async ({ worker }) => {
            const badGateway = '<html><body>nginx</body></html>';
            worker.use(
                http.get('/text', () =>
                    HttpResponse.text('no', { status: 500 }),
                ),
                http.get('/proxy', () =>
                    HttpResponse.html(badGateway, { status: 502 }),
                ),
                http.get('/offline', () => HttpResponse.error()),
            );
            document.body.innerHTML = '<div id="kept"></div>';

            for (const [url, status] of [
                ['/text', 500],
                ['/proxy', 502],
                ['/offline', undefined],
            ] as const) {
                const failure = failed();
                click(addLink(url));
                const detail = await failure;
                expect(detail).toMatchObject({ url, method: 'GET' });
                expect(detail.status).toBe(status);
                expect(detail.error).not.toBe('');
                expect(document.getElementById('kept')).not.toBeNull();
                expect(path()).toBe('/start');
            }
        });

        test('show the error page of the app', async ({ worker }) => {
            const script = '<script src="/js/hyperchad-1a.min.js"></script>';
            worker.use(
                http.get('/missing', () =>
                    HttpResponse.html(page('not-found'), { status: 404 }),
                ),
                http.get('/busy', () =>
                    HttpResponse.html(page('busy', script), { status: 503 }),
                ),
            );
            const raised = vi.fn();
            window.addEventListener('v-request-failed', raised);

            click(addLink('/missing'));
            await shows('not-found');
            expect(path()).toBe('/missing');
            click(addLink('/busy'));
            await shows('busy');

            window.removeEventListener('v-request-failed', raised);
            expect(raised).not.toHaveBeenCalled();
        });

        test('of a page loaded ahead are not reported, and tried again', async ({
            worker,
        }) => {
            let requests = 0;
            worker.use(
                http.get('/flaky', () =>
                    requests++ === 0
                        ? HttpResponse.error()
                        : HttpResponse.html(page('flaky')),
                ),
            );
            const raised = vi.fn();
            window.addEventListener('v-request-failed', raised);

            const link = addLink('/flaky');
            hover(link);
            await vi.waitFor(() => expect(requests).toBe(1));
            await pause(50);
            click(link);
            await shows('flaky');

            window.removeEventListener('v-request-failed', raised);
            expect(raised).not.toHaveBeenCalled();
        });
    });

    test('downloads and files are not pages', async () => {
        const answer = (headers: Record<string, string>) =>
            readPage(
                '/x',
                'GET',
                Promise.resolve(new Response('x', { headers })),
            );

        expect(await answer({ 'content-type': 'image/png' })).toEqual({
            type: 'other',
        });
        expect(
            await answer({
                'content-type': 'text/html',
                'content-disposition': 'attachment; filename=x.html',
            }),
        ).toEqual({ type: 'other' });
    });
});
