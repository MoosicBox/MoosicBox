import { describe, expect, vi, beforeEach } from 'vitest';
import { http, HttpResponse } from 'msw';
import { test } from '../helpers/test-extend';

describe('routing', () => {
    beforeEach(() => {
        document.body.innerHTML = '';
        // Clean up window test globals
        Object.keys(window)
            .filter((k) => k.startsWith('__') && !k.startsWith('__vitest'))
            .forEach(
                (k) => delete (window as unknown as Record<string, unknown>)[k],
            );
    });

    describe('hx-* attributes', () => {
        test('hx-get triggers GET request on click', async ({ worker }) => {
            let requestReceived = false;

            worker.use(
                http.get('/api/data', () => {
                    requestReceived = true;
                    return new HttpResponse('<div>Response</div>', {
                        headers: { 'content-type': 'text/html' },
                    });
                }),
            );

            await import('../../src/core');
            await import('../../src/routing');

            const btn = document.createElement('button');
            btn.id = 'btn';
            btn.setAttribute('hx-get', '/api/data');
            btn.textContent = 'Load';
            document.body.appendChild(btn);

            btn.dispatchEvent(
                new MouseEvent('click', { bubbles: true, cancelable: true }),
            );

            await vi.waitFor(() => expect(requestReceived).toBe(true), {
                timeout: 3000,
            });
        });

        test('hx-post triggers POST request on click', async ({ worker }) => {
            let requestMethod = '';

            worker.use(
                http.post('/api/submit', () => {
                    requestMethod = 'POST';
                    return new HttpResponse('<div>Submitted</div>', {
                        headers: { 'content-type': 'text/html' },
                    });
                }),
            );

            await import('../../src/core');
            await import('../../src/routing');

            const btn = document.createElement('button');
            btn.id = 'btn';
            btn.setAttribute('hx-post', '/api/submit');
            btn.textContent = 'Submit';
            document.body.appendChild(btn);

            btn.dispatchEvent(
                new MouseEvent('click', { bubbles: true, cancelable: true }),
            );

            await vi.waitFor(() => expect(requestMethod).toBe('POST'), {
                timeout: 3000,
            });
        });

        test('hx-delete triggers DELETE request', async ({ worker }) => {
            let requestMethod = '';

            worker.use(
                http.delete('/api/item/123', () => {
                    requestMethod = 'DELETE';
                    return new HttpResponse(null, { status: 204 });
                }),
            );

            await import('../../src/core');
            await import('../../src/routing');

            const btn = document.createElement('button');
            btn.id = 'btn';
            btn.setAttribute('hx-delete', '/api/item/123');
            btn.textContent = 'Delete';
            document.body.appendChild(btn);

            btn.dispatchEvent(
                new MouseEvent('click', { bubbles: true, cancelable: true }),
            );

            await vi.waitFor(() => expect(requestMethod).toBe('DELETE'), {
                timeout: 3000,
            });
        });
    });

    describe('hx-target', () => {
        test('swaps content into specified target', async ({ worker }) => {
            worker.use(
                http.get('/api/content', () => {
                    return new HttpResponse(
                        '<div id="target"><span>New Content</span></div>',
                        {
                            headers: { 'content-type': 'text/html' },
                        },
                    );
                }),
            );

            await import('../../src/core');
            await import('../../src/idiomorph');
            await import('../../src/routing');

            const target = document.createElement('div');
            target.id = 'target';
            target.innerHTML = '<span>Old Content</span>';
            document.body.appendChild(target);

            const btn = document.createElement('button');
            btn.id = 'btn';
            btn.setAttribute('hx-get', '/api/content');
            btn.setAttribute('hx-target', '#target');
            btn.textContent = 'Load';
            document.body.appendChild(btn);

            btn.dispatchEvent(
                new MouseEvent('click', { bubbles: true, cancelable: true }),
            );

            await vi.waitFor(
                () => {
                    const content =
                        document.getElementById('target')?.textContent;
                    expect(content).toContain('New Content');
                },
                { timeout: 3000 },
            );
        });
    });

    describe('hx-trigger="load"', () => {
        test('triggers request immediately on element processing', async ({
            worker,
        }) => {
            let requestReceived = false;

            worker.use(
                http.get('/api/autoload', () => {
                    requestReceived = true;
                    return new HttpResponse('<div>Auto Loaded</div>', {
                        headers: { 'content-type': 'text/html' },
                    });
                }),
            );

            const { processElement } = await import('../../src/core');
            await import('../../src/routing');

            const div = document.createElement('div');
            div.id = 'autoload';
            div.setAttribute('hx-get', '/api/autoload');
            div.setAttribute('hx-trigger', 'load');
            document.body.appendChild(div);

            processElement(div, true);

            await vi.waitFor(() => expect(requestReceived).toBe(true), {
                timeout: 3000,
            });
        });
    });

    describe('hx-trigger="load delay:…"', () => {
        test('loads after the delay', async ({ worker }) => {
            let requests = 0;

            worker.use(
                http.get('/api/status', () => {
                    requests++;
                    return new HttpResponse('<div>Status</div>', {
                        headers: { 'content-type': 'text/html' },
                    });
                }),
            );

            const { processElement } = await import('../../src/core');
            await import('../../src/routing');

            const div = document.createElement('div');
            div.setAttribute('hx-get', '/api/status');
            div.setAttribute('hx-trigger', 'load delay:300ms');
            document.body.appendChild(div);

            processElement(div, true);

            await new Promise((resolve) => setTimeout(resolve, 100));
            expect(requests).toBe(0);

            await vi.waitFor(() => expect(requests).toBe(1), {
                timeout: 3000,
            });
        });
    });

    describe('hx-trigger="revealed"', () => {
        test('waits until the element scrolls into view', async ({
            worker,
        }) => {
            let requests = 0;

            worker.use(
                http.get('/api/next-page', () => {
                    requests++;
                    return new HttpResponse('<div>Next Page</div>', {
                        headers: { 'content-type': 'text/html' },
                    });
                }),
            );

            const { processElement } = await import('../../src/core');
            await import('../../src/routing');

            const spacer = document.createElement('div');
            spacer.style.height = '5000px';
            document.body.appendChild(spacer);

            const button = document.createElement('button');
            button.setAttribute('hx-get', '/api/next-page');
            button.setAttribute('hx-trigger', 'revealed');
            document.body.appendChild(button);

            processElement(button, true);

            await new Promise((resolve) => setTimeout(resolve, 200));
            expect(requests).toBe(0);

            button.scrollIntoView();

            await vi.waitFor(() => expect(requests).toBe(1), {
                timeout: 3000,
            });
        });
    });

    describe('parseTrigger', () => {
        test('reads the event and an htmx delay modifier', async () => {
            const { parseTrigger } = await import('../../src/routing');

            expect(parseTrigger('revealed')).toEqual({ event: 'revealed' });
            expect(parseTrigger(' input  delay:200ms ')).toEqual({
                event: 'input',
                delay: 200,
            });
            expect(parseTrigger('input delay:1.5s')).toEqual({
                event: 'input',
                delay: 1500,
            });
            expect(parseTrigger('change changed delay:soon')).toEqual({
                event: 'change',
            });
        });
    });

    describe('hx-trigger="input delay:…"', () => {
        test('sends the settled value once typing pauses', async ({
            worker,
        }) => {
            const searches: string[] = [];

            worker.use(
                http.get('/api/search', ({ request }) => {
                    searches.push(
                        new URL(request.url).searchParams.get('query') ?? '',
                    );
                    return new HttpResponse('<div>Results</div>', {
                        headers: { 'content-type': 'text/html' },
                    });
                }),
            );

            await import('../../src/core');
            await import('../../src/routing');

            const input = document.createElement('input');
            input.name = 'query';
            input.setAttribute('hx-get', '/api/search');
            input.setAttribute('hx-trigger', 'input delay:100ms');
            document.body.appendChild(input);

            for (const value of ['a', 'ab', 'abc']) {
                input.value = value;
                input.dispatchEvent(new Event('input', { bubbles: true }));
            }

            await vi.waitFor(() => expect(searches).toEqual(['abc']), {
                timeout: 3000,
            });
            await new Promise((resolve) => setTimeout(resolve, 200));
            expect(searches).toEqual(['abc']);
        });
    });

    describe('hx-trigger="change"', () => {
        test('triggers request on select change', async ({ worker }) => {
            let requestUrl = '';

            worker.use(
                http.get('/api/select', ({ request }) => {
                    requestUrl = request.url;
                    return new HttpResponse('<div>Updated</div>', {
                        headers: { 'content-type': 'text/html' },
                    });
                }),
            );

            await import('../../src/core');
            await import('../../src/routing');

            const select = document.createElement('select');
            select.id = 'select';
            select.name = 'choice';
            select.setAttribute('hx-get', '/api/select');
            select.setAttribute('hx-trigger', 'change');

            const opt1 = document.createElement('option');
            opt1.value = 'a';
            opt1.textContent = 'A';

            const opt2 = document.createElement('option');
            opt2.value = 'b';
            opt2.textContent = 'B';

            select.appendChild(opt1);
            select.appendChild(opt2);
            document.body.appendChild(select);

            select.value = 'b';
            select.dispatchEvent(new Event('change', { bubbles: true }));

            await vi.waitFor(
                () => {
                    expect(requestUrl).toContain('/api/select');
                    expect(requestUrl).toContain('choice=b');
                },
                { timeout: 3000 },
            );
        });

        test('uses FormData for non-GET requests on change', async ({
            worker,
        }) => {
            let requestBody: FormData | null = null;

            worker.use(
                http.post('/api/update', async ({ request }) => {
                    requestBody = await request.formData();
                    return new HttpResponse('<div>Updated</div>', {
                        headers: { 'content-type': 'text/html' },
                    });
                }),
            );

            await import('../../src/core');
            await import('../../src/routing');

            const input = document.createElement('input');
            input.id = 'input';
            input.name = 'value';
            input.type = 'text';
            input.setAttribute('hx-post', '/api/update');
            input.setAttribute('hx-trigger', 'change');
            document.body.appendChild(input);

            input.value = 'test-value';
            input.dispatchEvent(new Event('change', { bubbles: true }));

            await vi.waitFor(
                () => {
                    expect(requestBody).toBeTruthy();
                    expect(requestBody?.get('value')).toBe('test-value');
                },
                { timeout: 3000 },
            );
        });
    });

    describe('page titles', () => {
        test('X-HyperChad-Title sets the document title, and its absence keeps it', async ({
            worker,
        }) => {
            worker.use(
                http.get('/api/titled', () => {
                    return new HttpResponse('<div id="titled">Albums</div>', {
                        headers: {
                            'content-type': 'text/html',
                            'X-HyperChad-Title':
                                'Caf%C3%A9%20%E2%80%93%20MoosicBox',
                        },
                    });
                }),
                http.get('/api/untitled', () => {
                    return new HttpResponse('<div id="untitled">Plain</div>', {
                        headers: { 'content-type': 'text/html' },
                    });
                }),
            );

            await import('../../src/core');
            await import('../../src/idiomorph');
            await import('../../src/routing');

            document.title = 'Before';
            const titled = document.createElement('button');
            titled.setAttribute('hx-get', '/api/titled');
            document.body.appendChild(titled);
            titled.dispatchEvent(
                new MouseEvent('click', { bubbles: true, cancelable: true }),
            );
            await vi.waitFor(
                () => expect(document.title).toBe('Café – MoosicBox'),
                {
                    timeout: 3000,
                },
            );

            const untitled = document.createElement('button');
            untitled.setAttribute('hx-get', '/api/untitled');
            document.body.appendChild(untitled);
            untitled.dispatchEvent(
                new MouseEvent('click', { bubbles: true, cancelable: true }),
            );
            await vi.waitFor(
                () =>
                    expect(document.getElementById('untitled')).not.toBeNull(),
                { timeout: 3000 },
            );
            expect(document.title).toBe('Café – MoosicBox');
        });
    });

    describe('fragment responses', () => {
        test('handles X-HyperChad-Fragments header', async ({ worker }) => {
            worker.use(
                http.get('/api/fragments', () => {
                    const response =
                        '<div>Primary</div>\n<!--hyperchad-fragment-->\n#target\n<div id="target">Fragment Content</div>';
                    return new HttpResponse(response, {
                        headers: {
                            'content-type': 'text/html',
                            'X-HyperChad-Fragments': 'true',
                        },
                    });
                }),
            );

            await import('../../src/core');
            await import('../../src/idiomorph');
            await import('../../src/routing');

            const target = document.createElement('div');
            target.id = 'target';
            target.innerHTML = '<div>Old Fragment</div>';
            document.body.appendChild(target);

            const btn = document.createElement('button');
            btn.id = 'btn';
            btn.setAttribute('hx-get', '/api/fragments');
            btn.textContent = 'Load';
            document.body.appendChild(btn);

            btn.dispatchEvent(
                new MouseEvent('click', { bubbles: true, cancelable: true }),
            );

            await vi.waitFor(
                () => {
                    const content =
                        document.getElementById('target')?.textContent;
                    expect(content).toContain('Fragment Content');
                },
                { timeout: 3000 },
            );
        });
    });

    describe('request headers', () => {
        test('includes hx-request header', async ({ worker }) => {
            let hasHxHeader = false;

            worker.use(
                http.get('/api/check-header', ({ request }) => {
                    hasHxHeader = request.headers.get('hx-request') === 'true';
                    return new HttpResponse('<div>OK</div>', {
                        headers: { 'content-type': 'text/html' },
                    });
                }),
            );

            await import('../../src/core');
            await import('../../src/routing');

            const btn = document.createElement('button');
            btn.id = 'btn';
            btn.setAttribute('hx-get', '/api/check-header');
            btn.textContent = 'Load';
            document.body.appendChild(btn);

            btn.dispatchEvent(
                new MouseEvent('click', { bubbles: true, cancelable: true }),
            );

            await vi.waitFor(() => expect(hasHxHeader).toBe(true), {
                timeout: 3000,
            });
        });
    });
});
