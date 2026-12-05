import { describe, it, expect, vi } from 'vitest';

import {
    BODY_HEADER,
    carryRequestBodies,
    withBodyHeader,
} from '../../src/tauri-request-body';

const ORIGIN = 'http://tauri.localhost';

function decode(header: string | null): string {
    return new TextDecoder().decode(
        Uint8Array.from(atob(header ?? ''), (c) => c.charCodeAt(0)),
    );
}

describe('withBodyHeader', () => {
    it('copies a body into the header and keeps the body', async () => {
        const body = JSON.stringify({ action: { type: 'PlayAlbum' } });
        const request = await withBodyHeader(
            new Request(`${ORIGIN}/$action`, {
                method: 'POST',
                headers: { 'content-type': 'application/json' },
                body,
            }),
            ORIGIN,
        );

        expect(decode(request.headers.get(BODY_HEADER))).toBe(body);
        expect(request.headers.get('content-type')).toBe('application/json');
        expect(request.method).toBe('POST');
        expect(await request.text()).toBe(body);
    });

    it('encodes form data with its multipart boundary intact', async () => {
        const form = new FormData();
        form.set('name', 'Bjork ✓');
        const request = await withBodyHeader(
            new Request(`${ORIGIN}/profiles`, { method: 'POST', body: form }),
            ORIGIN,
        );

        const boundary = request.headers
            .get('content-type')
            ?.split('boundary=')[1];
        const sent = decode(request.headers.get(BODY_HEADER));
        expect(boundary).toBeTruthy();
        expect(sent).toContain(`--${boundary}`);
        expect(sent).toContain('Bjork ✓');
    });

    it('leaves requests without a body alone', async () => {
        const request = new Request(`${ORIGIN}/albums`);
        expect(await withBodyHeader(request, ORIGIN)).toBe(request);
    });

    it('leaves requests to other origins alone', async () => {
        const request = new Request('https://example.com/upload', {
            method: 'POST',
            body: 'secret',
        });
        expect(await withBodyHeader(request, ORIGIN)).toBe(request);
    });
});

describe('carryRequestBodies', () => {
    it('sends what fetch is given with the body header', async () => {
        const send = vi.fn().mockResolvedValue(new Response());
        const target = {
            fetch: send as typeof fetch,
            location: { origin: ORIGIN },
        };

        carryRequestBodies(target);
        await target.fetch(`${ORIGIN}/$action`, { method: 'POST', body: '{}' });

        const sent: Request = send.mock.calls[0][0];
        expect(sent.url).toBe(`${ORIGIN}/$action`);
        expect(decode(sent.headers.get(BODY_HEADER))).toBe('{}');
    });

    it('passes on the arguments another fetch wrapper takes', async () => {
        const send = vi.fn().mockResolvedValue(new Response());
        const target = {
            fetch: send as typeof fetch,
            location: { origin: ORIGIN },
        };
        const element = { id: 'play-button' };

        carryRequestBodies(target);
        await (
            target.fetch as (
                input: string,
                init: RequestInit,
                element: unknown,
            ) => Promise<Response>
        )(`${ORIGIN}/$action`, { method: 'POST', body: '{}' }, element);

        expect(send.mock.calls[0][2]).toBe(element);
    });
});
