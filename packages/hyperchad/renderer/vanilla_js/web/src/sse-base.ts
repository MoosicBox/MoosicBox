import { isFinalStatus } from './backoff';
import { v } from './core';
import {
    EventStreamContentType,
    FetchEventSourceInit,
    fetchEventSource,
} from './vendored/fetch-event-source';

export const DEFAULT_SSE_STREAM_ID_STORAGE_KEY = 'streamId';
export const DEFAULT_SSE_STREAM_ID_COOKIE_NAME = 'v-sse-stream-id';

export interface EventSourceStreamOptions {
    streamIdStorageKey?: string;
    streamIdStorage?: Storage;
    streamIdCookieName?: string;
    streamKey?: string;
    signal?: AbortSignal;
    includeSessionIdQuery?: boolean;
    headers?: Record<string, string>;
    openWhenHidden?: boolean;
    /** Keeps trying after an answer that refuses the stream, such as a 401 */
    retryRefused?: boolean;
    onopen?: FetchEventSourceInit['onopen'];
    onmessage: NonNullable<FetchEventSourceInit['onmessage']>;
    onerror?: FetchEventSourceInit['onerror'];
}

type ActiveEventSourceStream = {
    streamId: string;
    controller: AbortController;
};

const activeEventSourceStreams = new Map<string, ActiveEventSourceStream>();

function resolveStreamKey(
    path: string,
    options: EventSourceStreamOptions,
): string {
    return options.streamKey ?? path;
}

export function hasActiveEventSourceStream(streamKey: string): boolean {
    const stream = activeEventSourceStreams.get(streamKey);
    return !!stream && !stream.controller.signal.aborted;
}

export function stopEventSourceStream(streamKey: string): boolean {
    const stream = activeEventSourceStreams.get(streamKey);
    if (!stream) {
        return false;
    }

    stream.controller.abort();
    activeEventSourceStreams.delete(streamKey);
    return true;
}

export function stopAllEventSourceStreams(): void {
    for (const stream of activeEventSourceStreams.values()) {
        stream.controller.abort();
    }

    activeEventSourceStreams.clear();
}

export function getOrCreateClientStreamId(
    streamIdStorageKey: string = DEFAULT_SSE_STREAM_ID_STORAGE_KEY,
    storage: Storage = localStorage,
): string {
    let id = storage.getItem(streamIdStorageKey);
    if (!id) {
        id = v.genUuid();
        storage.setItem(streamIdStorageKey, id);
    }
    return id;
}

export function clearClientStreamId(
    streamIdStorageKey: string = DEFAULT_SSE_STREAM_ID_STORAGE_KEY,
    streamIdCookieName: string = DEFAULT_SSE_STREAM_ID_COOKIE_NAME,
    storage: Storage = localStorage,
): void {
    storage.removeItem(streamIdStorageKey);
    document.cookie = `${streamIdCookieName}=; path=/; SameSite=Strict; max-age=0`;
}

export function setStreamIdCookie(cookieName: string, streamId: string): void {
    document.cookie = `${cookieName}=${streamId}; path=/; SameSite=Strict`;
}

export function createEventSourcePath(
    path: string,
    streamId: string,
    includeSessionIdQuery: boolean,
): string {
    if (!includeSessionIdQuery) {
        return path;
    }

    const url = new URL(path, window.location.origin);
    url.searchParams.set('session_id', streamId);
    return `${url.pathname}${url.search}`;
}

/** The answer says that the stream won't open, however often it's tried */
class StreamRefusedError extends Error {}

function assertEventStream(response: Response) {
    const { status } = response;
    // A 204 is how a server tells an event source to stop reconnecting
    if (status === 204) throw new StreamRefusedError(`HTTP ${status}`);
    if (!response.ok) throw new Error(`HTTP ${status}`);

    const contentType = response.headers.get('content-type');
    if (!contentType?.includes(EventStreamContentType)) {
        throw new Error(`Expected an event stream, got ${contentType}`);
    }
}

async function logOpenFailure(response: Response) {
    if (response.status >= 400) {
        const status = response.status.toString();
        console.error('Failed to open SSE', { status });
    }
}

function logStreamError(error: unknown) {
    if (error && typeof error === 'object' && 'message' in error) {
        console.error('SSE error', error.message);
    } else {
        console.error('SSE error', error);
    }
}

/**
 * Follows the event stream at `path` until it's stopped. A connection that
 * fails or ends is opened again, with pauses that grow while it keeps failing.
 * Only an answer that refuses the stream ends it: a 204, or without
 * `retryRefused` a status such as 403 or 404.
 */
export function startEventSourceStream(
    path: string,
    options: EventSourceStreamOptions,
): string {
    const streamKey = resolveStreamKey(path, options);
    const existing = activeEventSourceStreams.get(streamKey);

    if (existing && !existing.controller.signal.aborted) {
        return existing.streamId;
    }

    if (existing) {
        activeEventSourceStreams.delete(streamKey);
    }

    const streamId = getOrCreateClientStreamId(
        options.streamIdStorageKey,
        options.streamIdStorage,
    );
    const controller = new AbortController();

    if (options.signal) {
        if (options.signal.aborted) {
            controller.abort();
        } else {
            options.signal.addEventListener('abort', () => controller.abort(), {
                once: true,
            });
        }
    }

    setStreamIdCookie(
        options.streamIdCookieName ?? DEFAULT_SSE_STREAM_ID_COOKIE_NAME,
        streamId,
    );

    const streamPromise = fetchEventSource(
        createEventSourcePath(
            path,
            streamId,
            options.includeSessionIdQuery ?? false,
        ),
        {
            method: 'GET',
            headers: options.headers,
            signal: controller.signal,
            openWhenHidden: options.openWhenHidden,
            onopen: async (response) => {
                try {
                    await (options.onopen ?? logOpenFailure)(response);
                    assertEventStream(response);
                } catch (error) {
                    if (!options.retryRefused && isFinalStatus(response.status))
                        throw new StreamRefusedError(String(error));
                    throw error;
                }
            },
            onmessage: options.onmessage,
            onclose: () => {
                // Such as a server that restarts: throwing opens it again
                throw new Error('The server ended the stream');
            },
            onerror: (error) => {
                const pause = (options.onerror ?? logStreamError)(error);
                if (error instanceof StreamRefusedError) throw error;
                return pause;
            },
        },
    ).catch((error: unknown) => {
        if (!controller.signal.aborted) {
            console.error('SSE stream closed unexpectedly', error);
        }
    });

    activeEventSourceStreams.set(streamKey, {
        streamId,
        controller,
    });

    void streamPromise.finally(() => {
        const active = activeEventSourceStreams.get(streamKey);
        if (active && active.controller === controller) {
            activeEventSourceStreams.delete(streamKey);
        }
    });

    return streamId;
}
