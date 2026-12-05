/**
 * Android's WebView hands the app's custom-protocol requests over without their
 * body, so actions and form posts would arrive empty. On Android, requests to
 * the app carry their body base64-encoded in this header as well, and the
 * app's protocol handler reads it back when the body is missing.
 */
export const BODY_HEADER = 'x-hyperchad-body';

function toBase64(bytes: Uint8Array): string {
    let binary = '';
    const chunk = 0x8000;
    for (let i = 0; i < bytes.length; i += chunk) {
        binary += String.fromCharCode(...bytes.subarray(i, i + chunk));
    }
    return btoa(binary);
}

/**
 * The request with its body copied into {@link BODY_HEADER}, or the request
 * unchanged when it has no body or goes to another origin.
 */
export async function withBodyHeader(
    request: Request,
    origin: string,
): Promise<Request> {
    if (request.body === null || new URL(request.url).origin !== origin) {
        return request;
    }
    const body = new Uint8Array(await request.clone().arrayBuffer());
    if (body.length === 0) {
        return request;
    }
    const headers = new Headers(request.headers);
    headers.set(BODY_HEADER, toBase64(body));
    return new Request(request, { headers });
}

type Fetch = (
    input: RequestInfo | URL,
    init?: RequestInit,
    ...rest: unknown[]
) => Promise<Response>;

/**
 * Sends `fetch` bodies in {@link BODY_HEADER} too (Android only). Arguments
 * past `init`, like the element another `fetch` wrapper takes, are passed on.
 */
export function carryRequestBodies(target: {
    fetch: typeof fetch;
    location: { origin: string };
}) {
    const send = target.fetch.bind(target) as Fetch;
    const wrapped: Fetch = async (input, init, ...rest) =>
        send(
            await withBodyHeader(
                new Request(input, init),
                target.location.origin,
            ),
            undefined,
            ...rest,
        );
    target.fetch = wrapped as typeof fetch;
}

// Only the Tauri app's Android WebView drops the bodies: a page served to an
// Android browser sends them as usual.
if ('__TAURI__' in globalThis && /Android/.test(navigator.userAgent)) {
    carryRequestBodies(window);
}
