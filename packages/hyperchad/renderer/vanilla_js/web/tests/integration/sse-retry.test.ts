import { beforeEach, describe, expect, vi } from 'vitest';
import { http, HttpResponse } from 'msw';
import { test } from '../helpers/test-extend';
import { fetchEventSource } from '../../src/vendored/fetch-event-source';

const STREAM = { headers: { 'content-type': 'text/event-stream' } };

const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

// Ends the pause before the next retry
const online = () => window.dispatchEvent(new Event('online'));

const message = () => new Response('id: 7\ndata: hi\n\n', STREAM);

/** Follows a stream whose connections `connect` answers, with short pauses */
function follow(
    connect: (attempt: number, init?: RequestInit) => Response,
    retryMaxCount?: number,
) {
    const controller = new AbortController();
    const pauses: number[] = [];
    let attempts = 0;
    let gaveUp = false;
    const timeouts = vi
        .spyOn(console, 'error')
        .mockImplementation((message) => {
            const pause = /retry in (\d+)ms/.exec(String(message));
            if (pause) pauses.push(Number(pause[1]));
        });

    fetchEventSource('/stream', {
        method: 'GET',
        signal: controller.signal,
        openWhenHidden: true,
        retryInterval: 1,
        retryMaxWaitMs: 4,
        ...(retryMaxCount === undefined ? {} : { retryMaxCount }),
        fetch: async (_, init) => connect(++attempts, init),
        onclose: () => {
            throw new Error('closed');
        },
    }).catch(() => {
        gaveUp = true;
    });

    return {
        pauses,
        attempts: () => attempts,
        gaveUp: () => gaveUp,
        stop: () => {
            controller.abort();
            timeouts.mockRestore();
        },
    };
}

const lost = () => {
    throw new TypeError('network error');
};

describe('the event stream client', () => {
    test('counts failures in a row, not all of them', async () => {
        const stream = follow(
            (attempt) => (attempt % 2 === 0 ? message() : lost()),
            3,
        );

        await vi.waitFor(() => expect(stream.attempts()).toBeGreaterThan(30));
        expect(stream.gaveUp()).toBe(false);
        stream.stop();
    });

    test('keeps trying with bounded pauses that a connection resets', async () => {
        const stream = follow((attempt) =>
            attempt === 15 ? message() : lost(),
        );

        await vi.waitFor(() =>
            expect(stream.pauses.length).toBeGreaterThan(18),
        );
        expect(stream.gaveUp()).toBe(false);
        expect(stream.pauses.slice(0, 4)).toEqual([1, 2, 4, 4]);
        // The 15th try connects, and its end counts as the first failure
        expect(stream.pauses.slice(12, 18)).toEqual([4, 4, 1, 2, 4, 4]);
        stream.stop();
    });

    test('pauses grow for a stream that closes as soon as it opens', async () => {
        const stream = follow(() => new Response(': hi\n\n', STREAM));

        await vi.waitFor(() => expect(stream.pauses.length).toBeGreaterThan(4));
        expect(stream.pauses.slice(0, 4)).toEqual([1, 2, 4, 4]);
        stream.stop();
    });

    test('a connection that lasts resets the pauses without a message', async () => {
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
        let end: () => void = () => {};
        const stream = follow((attempt) =>
            attempt === 4
                ? new Response(
                      new ReadableStream({
                          start: (controller) => {
                              end = () => controller.close();
                          },
                      }),
                      STREAM,
                  )
                : lost(),
        );
        try {
            await vi.advanceTimersByTimeAsync(5_100);
            expect(stream.pauses).toEqual([1, 2, 4]);
            end();
            await vi.advanceTimersByTimeAsync(0);
            expect(stream.pauses).toEqual([1, 2, 4, 1]);
        } finally {
            stream.stop();
            vi.useRealTimers();
        }
    });

    test('says which event came last when it connects again', async () => {
        const ids: (string | null)[] = [];
        const stream = follow((attempt, init) => {
            ids.push(new Headers(init?.headers).get('last-event-id'));
            return attempt === 1 ? message() : lost();
        });

        await vi.waitFor(() => expect(ids.length).toBeGreaterThan(2));
        expect(ids.slice(0, 3)).toEqual([null, '7', '7']);
        stream.stop();
    });

    test('opens no connection while the page is hidden, and one after', async () => {
        const hidden = vi.spyOn(document, 'hidden', 'get');
        const show = (visible: boolean) => {
            hidden.mockReturnValue(!visible);
            document.dispatchEvent(new Event('visibilitychange'));
        };
        const controller = new AbortController();
        let attempts = 0;
        const stream = fetchEventSource('/stream', {
            signal: controller.signal,
            retryInterval: 50,
            fetch: async () => {
                attempts++;
                return attempts === 1
                    ? lost()
                    : new Response(new ReadableStream(), STREAM);
            },
        });

        await wait(10);
        show(false);
        await wait(200);
        expect(attempts).toBe(1);

        show(true);
        await wait(200);
        expect(attempts).toBe(2);

        controller.abort();
        await stream;
        hidden.mockRestore();
    });
});

describe('SSE', () => {
    beforeEach(async () => {
        await import('../../src/core');
        await import('../../src/uuid');
        const { stopSSE } = await import('../../src/sse');
        stopSSE();
        // The request that importing it started must not count below
        await wait(200);
    });

    test('connects again after the server ends the stream', async ({
        worker,
    }) => {
        let requests = 0;
        worker.use(
            http.get('/$sse', () => {
                requests++;
                return new HttpResponse(': bye\n\n', STREAM);
            }),
        );
        const { initSSE } = await import('../../src/sse');
        initSSE();

        await vi.waitFor(() => expect(requests).toBeGreaterThan(1), {
            timeout: 4000,
        });
    });

    test('connects again after a server error, at once when online', async ({
        worker,
    }) => {
        let requests = 0;
        worker.use(
            http.get('/$sse', () => {
                requests++;
                return new HttpResponse(null, { status: 502 });
            }),
        );
        const { initSSE } = await import('../../src/sse');
        initSSE();

        await vi.waitFor(() => expect(requests).toBe(1), { timeout: 3000 });
        await wait(200);
        online();
        await wait(200);
        expect(requests).toBe(2);
    });

    test('a refusal is final', async ({ worker }) => {
        let requests = 0;
        worker.use(
            http.get('/$sse', () => {
                requests++;
                return new HttpResponse(null, { status: 403 });
            }),
        );
        const { initSSE } = await import('../../src/sse');
        initSSE();

        await vi.waitFor(() => expect(requests).toBe(1), { timeout: 3000 });
        await wait(200);
        online();
        await wait(1200);
        expect(requests).toBe(1);
    });
});

describe('shared state', () => {
    // The first test that uses the module starts its stream, so this one is
    // about a stream that is refused before it opens at all
    test.each([401, 404])('tries again after a %i', async (status) => {
        const { worker } = await import('../mocks/browser');
        const { stopAllEventSourceStreams } = await import(
            '../../src/sse-base'
        );
        stopAllEventSourceStreams();
        let requests = 0;
        const connected = vi.fn();
        window.addEventListener('v-shared-state-connected', connected);
        worker.use(
            http.get('/$shared-state/transport/sse', () => {
                requests++;
                return requests < 3
                    ? new HttpResponse(null, { status })
                    : new HttpResponse(
                          new ReadableStream({ start() {} }),
                          STREAM,
                      );
            }),
            http.post(
                '/$shared-state/transport',
                () => new HttpResponse(null, { status: 204 }),
            ),
        );

        document.body.innerHTML =
            '<div data-shared-state-channel="room:refused"></div>';
        const core = await import('../../src/core');
        await import('../../src/uuid');
        await import('../../src/shared-state');
        core.triggerHandlers('domLoad', {
            elements: [document.documentElement],
            initial: false,
            navigation: false,
        });

        await vi.waitFor(() => expect(connected).toHaveBeenCalled(), {
            timeout: 6000,
        });
        window.removeEventListener('v-shared-state-connected', connected);
        document.body.innerHTML = '';
    });

    test('subscribes again after a subscription that failed', async ({
        worker,
    }) => {
        let posts = 0;
        const subscribed = vi.fn();
        window.addEventListener('v-shared-state-subscribed', subscribed);
        worker.use(
            http.get(
                '/$shared-state/transport/sse',
                () =>
                    new HttpResponse(
                        new ReadableStream({ start() {} }),
                        STREAM,
                    ),
            ),
            http.post('/$shared-state/transport', () => {
                posts++;
                return posts === 1
                    ? HttpResponse.error()
                    : new HttpResponse(null, { status: 204 });
            }),
        );

        document.body.innerHTML =
            '<div data-shared-state-channel="room:retry"></div>';
        const core = await import('../../src/core');
        await import('../../src/uuid');
        await import('../../src/shared-state');
        core.triggerHandlers('domLoad', {
            elements: [document.documentElement],
            initial: false,
            navigation: false,
        });

        await vi.waitFor(() => expect(subscribed).toHaveBeenCalled(), {
            timeout: 5000,
        });
        window.removeEventListener('v-shared-state-subscribed', subscribed);
        document.body.innerHTML = '';
    });
});
