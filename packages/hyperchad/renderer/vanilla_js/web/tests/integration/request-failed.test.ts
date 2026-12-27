import { beforeEach, describe, expect, vi } from 'vitest';
import { delay, http, HttpResponse } from 'msw';
import '../../src/core';
import '../../src/idiomorph';
import '../../src/routing';
import '../../src/form';
import { triggerAction } from '../../src/actions';
import { beginNavigation } from '../../src/nav-base';
import type { RequestFailure } from '../../src/response';
import { test } from '../helpers/test-extend';
import { waitForEvent } from '../helpers/dom';

const failed = () =>
    waitForEvent<RequestFailure>('v-request-failed').then(
        (event) => event.detail,
    );

function submit(html: string) {
    document.body.innerHTML = html;
    document
        .querySelector('form')!
        .dispatchEvent(
            new Event('submit', { bubbles: true, cancelable: true }),
        );
}

describe('a failed request', () => {
    const raised = vi.fn();

    beforeEach(() => {
        window.history.replaceState({}, '', '/start');
        raised.mockClear();
        window.addEventListener('v-request-failed', raised);
        return () => window.removeEventListener('v-request-failed', raised);
    });

    test('of a button is reported once, and keeps it', async ({ worker }) => {
        worker.use(
            http.post('/text', () => HttpResponse.text('no', { status: 500 })),
            http.post('/proxy', () =>
                HttpResponse.html('<html>nginx</html>', { status: 503 }),
            ),
            http.post('/offline', () => HttpResponse.error()),
        );
        for (const [url, status] of [
            ['/text', 500],
            ['/proxy', 503],
            ['/offline', undefined],
        ] as const) {
            document.body.innerHTML = `<button hx-post="${url}">Go</button>`;
            const failure = failed();
            document.querySelector('button')!.click();
            const detail = await failure;
            expect(detail).toMatchObject({ url, method: 'POST' });
            expect(detail.status).toBe(status);
            expect(document.querySelector('button')).not.toBeNull();
        }
        expect(raised).toHaveBeenCalledTimes(3);
    });

    test('of a button that brings HTML shows it', async ({ worker }) => {
        worker.use(
            http.post('/part', () =>
                HttpResponse.html('<p id="part">Taken</p>', { status: 422 }),
            ),
            http.post('/page', () =>
                HttpResponse.html(
                    '<!DOCTYPE html><html><body><p id="page">Gone</p></body></html>',
                    { status: 410 },
                ),
            ),
        );
        for (const id of ['part', 'page']) {
            document.body.innerHTML = `<i id="kept"></i><button hx-post="/${id}">Go</button>`;
            document.querySelector('button')!.click();
            await vi.waitFor(() =>
                expect(document.getElementById(id)).not.toBeNull(),
            );
            // A page takes the place of the page, not of the button
            expect(document.getElementById('kept') !== null).toBe(
                id === 'part',
            );
        }
        expect(raised).not.toHaveBeenCalled();
    });

    test('that has nothing to show is reported only if it failed', async ({
        worker,
    }) => {
        let requests = 0;
        worker.use(
            http.post('/json', () => {
                requests++;
                return HttpResponse.json({});
            }),
        );
        document.body.innerHTML = '<button hx-post="/json">Go</button>';
        document.querySelector('button')!.click();
        await vi.waitFor(() => expect(requests).toBe(1));
        await new Promise((resolve) => setTimeout(resolve, 50));
        expect(raised).not.toHaveBeenCalled();
    });

    test('of a form keeps the page', async ({ worker }) => {
        worker.use(
            http.post('/save', () => HttpResponse.text('no', { status: 500 })),
        );
        const failure = failed();
        submit('<form action="/save" method="post"><input name="a"></form>');
        expect(await failure).toMatchObject({ url: '/save', status: 500 });
        expect(document.querySelector('form')).not.toBeNull();
        expect(location.pathname).toBe('/start');
        await vi.waitFor(() =>
            expect(document.querySelector('form')!.ariaBusy).toBeNull(),
        );
    });

    test('of a form is reported after another navigation, too', async ({
        worker,
    }) => {
        worker.use(
            http.post('/save', async () => {
                await delay(100);
                return HttpResponse.text('no', { status: 500 });
            }),
        );
        const failure = failed();
        submit('<form action="/save" method="post"></form>');
        beginNavigation();
        expect(await failure).toMatchObject({ url: '/save' });
    });

    test('of a form route keeps the form from navigating', async ({
        worker,
    }) => {
        let navigated = false;
        worker.use(
            http.post('/check', () => HttpResponse.text('no', { status: 400 })),
            http.get('/done', () => {
                navigated = true;
                return HttpResponse.html('<html></html>');
            }),
        );
        const failure = failed();
        submit('<form hx-post="/check" action="/done"></form>');
        await failure;
        await new Promise((resolve) => setTimeout(resolve, 50));
        expect(navigated).toBe(false);
    });

    test('of an action is reported', async ({ worker }) => {
        window.history.replaceState({}, '', '/');
        worker.use(
            http.post(
                '/$action',
                () => new HttpResponse(null, { status: 500 }),
            ),
        );
        const failure = failed();
        triggerAction({ action: 'Play' });
        expect(await failure).toMatchObject({ url: '$action', status: 500 });
    });
});

describe('a form', () => {
    test('shows the page it was redirected to', async ({ worker }) => {
        worker.use(
            http.post('/save', () => HttpResponse.redirect('/saved', 303)),
            http.get('/saved', () =>
                HttpResponse.html('<html><body><p id="ok"></p></body></html>'),
            ),
        );
        submit('<form action="/save" method="post"></form>');
        await vi.waitFor(() =>
            expect(document.getElementById('ok')).not.toBeNull(),
        );
        expect(location.pathname).toBe('/saved');
    });
});
