import { Backoff, isFinalStatus } from './backoff';
import { on } from './core';
import { csrfToken, withCsrfHeader } from './csrf';
import {
    clearClientStreamId,
    createEventSourcePath,
    getOrCreateClientStreamId,
    hasActiveEventSourceStream,
    startEventSourceStream,
    stopEventSourceStream,
} from './sse-base';

const SHARED_STATE_CHANNEL_ATTR = 'data-shared-state-channel';
const SHARED_STATE_COMMAND_ATTR = 'data-shared-state-command';
const SHARED_STATE_COMMAND_ID_ATTR = 'data-shared-state-command-id';
const SHARED_STATE_IDEMPOTENCY_KEY_ATTR = 'data-shared-state-idempotency-key';
const SHARED_STATE_EXPECTED_REVISION_ATTR =
    'data-shared-state-expected-revision';
const SHARED_STATE_COMMAND_PAYLOAD_ATTR = 'data-shared-state-command-payload';
const SHARED_STATE_SESSION_STORAGE_KEY = 'sharedStateSessionId';
const SHARED_STATE_SESSION_COOKIE_NAME = 'v-shared-state-session-id';
const SHARED_STATE_TRANSPORT_POST_PATH = '/$shared-state/transport';
const SHARED_STATE_TRANSPORT_SSE_PATH = '/$shared-state/transport/sse';
const SHARED_STATE_STREAM_KEY = '/$shared-state/transport/sse';

type SharedStateTransportSubscribe = {
    channel_id: string;
    last_seen_revision: number | null;
};

type SharedStateTransportUnsubscribe = {
    channel_id: string;
};

type SharedStateTransportPing = {
    sent_at_ms: number;
};

type SharedStateTransportCommand = {
    command_id: string;
    channel_id: string;
    participant_id: string;
    idempotency_key: string;
    expected_revision: number;
    command_name: string;
    payload: unknown;
    metadata: Record<string, string>;
    created_at_ms: number;
};

type SharedStateTransportOutbound =
    | { Command: SharedStateTransportCommand }
    | { Subscribe: SharedStateTransportSubscribe }
    | { Unsubscribe: SharedStateTransportUnsubscribe }
    | { Ping: SharedStateTransportPing };

type SharedStateSnapshotEnvelope = {
    channel_id: string;
    revision: number;
};

type SharedStateEventEnvelope = {
    channel_id: string;
    revision: number;
};

type SharedStateTransportInbound =
    | { Snapshot: SharedStateSnapshotEnvelope }
    | { Event: SharedStateEventEnvelope }
    | {
          CommandAccepted: {
              command_id: string;
              resulting_revision: number;
          };
      }
    | {
          CommandRejected: {
              command_id: string;
              reason: string;
          };
      }
    | { Pong: SharedStateTransportPing };

const desiredChannels = new Set<string>();
const subscribedChannels = new Set<string>();
const lastSeenRevisionByChannel = new Map<string, number>();

let sharedStateSessionId: string | null = null;
let sharedStateConnected = false;
let sharedStateIdentityRecoveryAttempted = false;

function asRecord(value: unknown): Record<string, unknown> | null {
    if (typeof value !== 'object' || value === null || Array.isArray(value)) {
        return null;
    }

    return value as Record<string, unknown>;
}

function parseChannelList(value: string | null): string[] {
    if (!value) {
        return [];
    }

    return value
        .split(',')
        .map((entry) => entry.trim())
        .filter((entry) => entry.length > 0);
}

function getDesiredChannelsFromDocument(): Set<string> {
    const channels = new Set<string>();

    const elements = document.querySelectorAll<HTMLElement>(
        `[${SHARED_STATE_CHANNEL_ATTR}]`,
    );

    elements.forEach((element) => {
        parseChannelList(
            element.getAttribute(SHARED_STATE_CHANNEL_ATTR),
        ).forEach((channel) => channels.add(channel));
    });

    return channels;
}

function dispatchSharedStateEvent(eventName: string, detail: string): void {
    window.dispatchEvent(
        new CustomEvent(`v-${eventName}`, {
            detail,
        }),
    );
}

function extractInboundVariant(
    payload: unknown,
): [keyof SharedStateTransportInbound, unknown] | null {
    const record = asRecord(payload);
    if (!record) {
        return null;
    }

    const entries = Object.entries(record);
    if (entries.length !== 1) {
        return null;
    }

    const [variant, value] = entries[0];
    return [variant as keyof SharedStateTransportInbound, value];
}

function toSerializedPayload(payload: unknown): string {
    if (typeof payload === 'string') {
        return payload;
    }

    try {
        return JSON.stringify(payload);
    } catch (error) {
        console.error('Failed to serialize shared-state payload', error);
        return '';
    }
}

function updateLastSeenRevision(payload: unknown): boolean {
    const record = asRecord(payload);
    if (!record) {
        return false;
    }

    const channelId = record['channel_id'];
    const revision = record['revision'];

    if (typeof channelId !== 'string' || typeof revision !== 'number') {
        return false;
    }

    const lastSeenRevision = lastSeenRevisionByChannel.get(channelId);
    if (lastSeenRevision !== undefined && revision <= lastSeenRevision) {
        return false;
    }

    lastSeenRevisionByChannel.set(channelId, revision);
    return true;
}

function handleSharedStateInboundPayload(serializedInbound: string): void {
    if (!serializedInbound.trim()) {
        return;
    }
    dispatchSharedStateEvent('shared-state-message', serializedInbound);

    let payload: unknown;
    try {
        payload = JSON.parse(serializedInbound);
    } catch (error) {
        console.error(
            'Failed to parse shared-state transport inbound payload',
            error,
        );
        return;
    }

    const variant = extractInboundVariant(payload);
    if (!variant) {
        return;
    }

    const [type, value] = variant;
    const valueJson = toSerializedPayload(value);

    switch (type) {
        case 'Snapshot':
            if (updateLastSeenRevision(value)) {
                dispatchSharedStateEvent('shared-state-snapshot', valueJson);
                dispatchSharedStateEvent('shared-state-update', valueJson);
            }
            break;
        case 'Event':
            if (updateLastSeenRevision(value)) {
                dispatchSharedStateEvent('shared-state-event', valueJson);
                dispatchSharedStateEvent('shared-state-update', valueJson);
            }
            break;
        case 'CommandAccepted':
            dispatchSharedStateEvent(
                'shared-state-command-accepted',
                valueJson,
            );
            break;
        case 'CommandRejected':
            dispatchSharedStateEvent(
                'shared-state-command-rejected',
                valueJson,
            );
            break;
        case 'Pong':
            dispatchSharedStateEvent('shared-state-pong', valueJson);
            break;
        default:
            break;
    }
}

export function sharedStateEventSourcePath(): string {
    return createEventSourcePath(
        SHARED_STATE_TRANSPORT_SSE_PATH,
        getOrCreateClientStreamId(
            SHARED_STATE_SESSION_STORAGE_KEY,
            sessionStorage,
        ),
        true,
    );
}

function sharedStateTransportPath(): string {
    if (!sharedStateSessionId) {
        return SHARED_STATE_TRANSPORT_POST_PATH;
    }

    const url = new URL(
        SHARED_STATE_TRANSPORT_POST_PATH,
        window.location.origin,
    );
    url.searchParams.set('session_id', sharedStateSessionId);
    return `${url.pathname}${url.search}`;
}

/** A post that `failed` may succeed when sent again, one `rejected` won't */
type PostResult = 'sent' | 'failed' | 'rejected';

async function postSharedStateTransport(
    outbound: SharedStateTransportOutbound,
): Promise<PostResult> {
    if (!sharedStateSessionId) {
        return 'rejected';
    }

    try {
        const response = await fetch(sharedStateTransportPath(), {
            method: 'POST',
            headers: withCsrfHeader({
                'content-type': 'application/json',
            }),
            body: JSON.stringify(outbound),
        });

        if (response.status >= 400) {
            const responseText = await response.text();
            const diagnostic = response.headers.get(
                'x-hyperchad-transport-diagnostic',
            );
            const recoverable =
                response.status === 409 ||
                (response.status === 400 &&
                    (diagnostic === 'transport_identity_mismatch' ||
                        responseText === 'transport_identity_mismatch'));
            if (recoverable && recoverSharedStateIdentity()) {
                console.info('Shared-state transport session recovered', {
                    status: response.status,
                    requestId: response.headers.get('x-request-id') ?? '',
                    diagnostic,
                });
                return 'rejected';
            }
            console.error('Shared-state transport post failed', {
                status: response.status,
                statusText: response.statusText,
                requestId: response.headers.get('x-request-id') ?? '',
                diagnostic,
                responseText,
            });
            return isFinalStatus(response.status) ? 'rejected' : 'failed';
        }

        return 'sent';
    } catch (error) {
        console.error('Shared-state transport post errored', error);
        return 'failed';
    }
}

async function subscribeChannel(channelId: string): Promise<PostResult> {
    return postSharedStateTransport({
        Subscribe: {
            channel_id: channelId,
            last_seen_revision:
                lastSeenRevisionByChannel.get(channelId) ?? null,
        },
    });
}

async function unsubscribeChannel(channelId: string): Promise<PostResult> {
    return postSharedStateTransport({
        Unsubscribe: {
            channel_id: channelId,
        },
    });
}

function parseJsonAttribute(value: string | null): unknown {
    if (!value) {
        return null;
    }
    try {
        return JSON.parse(value);
    } catch (error) {
        console.error('Failed to parse shared-state command payload', error);
        return null;
    }
}

async function handleSharedStateCommandClick(event: Event): Promise<void> {
    const target = event.target;
    if (!(target instanceof Element)) {
        return;
    }
    const element = target.closest<HTMLElement>(
        `[${SHARED_STATE_COMMAND_ATTR}]`,
    );
    if (!element) {
        return;
    }

    const commandName = element.getAttribute(SHARED_STATE_COMMAND_ATTR);
    const commandId = element.getAttribute(SHARED_STATE_COMMAND_ID_ATTR);
    const idempotencyKey = element.getAttribute(
        SHARED_STATE_IDEMPOTENCY_KEY_ATTR,
    );
    const channelId = element.getAttribute(SHARED_STATE_CHANNEL_ATTR);
    const participantId = element.getAttribute('data-shared-state-participant');
    const expectedRevision = Number(
        element.getAttribute(SHARED_STATE_EXPECTED_REVISION_ATTR),
    );
    if (
        !commandName ||
        !commandId ||
        !idempotencyKey ||
        !channelId ||
        !participantId ||
        !Number.isSafeInteger(expectedRevision) ||
        expectedRevision < 0
    ) {
        console.error('Shared-state command metadata is incomplete');
        return;
    }

    await postSharedStateTransport({
        Command: {
            command_id: commandId,
            channel_id: channelId,
            participant_id: participantId,
            idempotency_key: idempotencyKey,
            expected_revision: expectedRevision,
            command_name: commandName,
            payload: parseJsonAttribute(
                element.getAttribute(SHARED_STATE_COMMAND_PAYLOAD_ATTR),
            ),
            metadata: {},
            created_at_ms: Date.now(),
        },
    });
}

let reconciliation: Promise<void> | null = null;
let reconciliationRequested = false;
// Without its subscription a channel gets no updates, however well the stream
// is connected, so subscribing is tried again. It's safe to repeat, unlike a
// command, which is sent once.
const reconciliationBackoff = new Backoff();

function reconcileChannelSubscriptions(): Promise<void> {
    reconciliationRequested = true;
    if (!reconciliation) {
        // Defer starting until the promise is installed: synchronous lifecycle callbacks must
        // join this reconciliation rather than opening a second subscription request.
        reconciliation = Promise.resolve().then(async () => {
            try {
                while (reconciliationRequested) {
                    reconciliationRequested = false;
                    await reconcileChannelSubscriptionsOnce();
                }
            } finally {
                reconciliation = null;
            }
        });
    }
    return reconciliation;
}

async function reconcileChannelSubscriptionsOnce(): Promise<void> {
    reconciliationBackoff.cancel();
    if (!sharedStateConnected) {
        // Connecting again subscribes again
        return;
    }

    let failed = false;

    for (const channelId of [...desiredChannels]) {
        if (!subscribedChannels.has(channelId)) {
            const result = await subscribeChannel(channelId);
            failed ||= result === 'failed';
            if (result === 'sent') {
                subscribedChannels.add(channelId);
                dispatchSharedStateEvent(
                    'shared-state-subscribed',
                    JSON.stringify({ channel_id: channelId }),
                );
            }
        }
    }

    for (const channelId of [...subscribedChannels]) {
        if (!desiredChannels.has(channelId)) {
            const result = await unsubscribeChannel(channelId);
            failed ||= result === 'failed';
            if (result === 'sent') {
                subscribedChannels.delete(channelId);
            }
        }
    }

    if (failed) {
        reconciliationBackoff.wait(() => void reconcileChannelSubscriptions());
    } else {
        reconciliationBackoff.reset();
    }
}

function setDesiredChannels(channels: Set<string>): void {
    desiredChannels.clear();
    channels.forEach((channel) => desiredChannels.add(channel));
}

function resetSharedStateSession(): void {
    stopEventSourceStream(SHARED_STATE_STREAM_KEY);
    clearClientStreamId(
        SHARED_STATE_SESSION_STORAGE_KEY,
        SHARED_STATE_SESSION_COOKIE_NAME,
        sessionStorage,
    );
    sharedStateSessionId = null;
    sharedStateConnected = false;
    subscribedChannels.clear();
}

function isRecoverableIdentityResponse(response: Response): boolean {
    const diagnostic = response.headers.get('x-hyperchad-transport-diagnostic');
    return (
        (response.status === 400 &&
            diagnostic === 'transport_identity_mismatch') ||
        (response.status === 409 && diagnostic === 'unknown_transport_session')
    );
}

function recoverSharedStateIdentity(): boolean {
    if (sharedStateIdentityRecoveryAttempted) {
        return false;
    }
    sharedStateIdentityRecoveryAttempted = true;
    resetSharedStateSession();
    window.setTimeout(connectSharedStateTransportStream, 0);
    return true;
}

function connectSharedStateTransportStream(): void {
    if (!hasActiveEventSourceStream(SHARED_STATE_STREAM_KEY)) {
        sharedStateConnected = false;
        subscribedChannels.clear();
    } else if (sharedStateConnected) {
        void reconcileChannelSubscriptions();
        return;
    }

    sharedStateSessionId = startEventSourceStream(
        SHARED_STATE_TRANSPORT_SSE_PATH,
        {
            streamKey: SHARED_STATE_STREAM_KEY,
            includeSessionIdQuery: true,
            headers: csrfToken()
                ? Object.fromEntries(withCsrfHeader().entries())
                : undefined,
            onopen: async (response) => {
                if (isRecoverableIdentityResponse(response)) {
                    if (!recoverSharedStateIdentity()) {
                        console.error(
                            'Shared-state identity recovery already attempted',
                            {
                                requestId:
                                    response.headers.get('x-request-id') ?? '',
                            },
                        );
                    }
                    throw new Error('shared-state transport identity changed');
                }
                if (response.status >= 400) {
                    const status = response.status.toString();
                    console.error('Failed to open shared-state SSE stream', {
                        status,
                        requestId: response.headers.get('x-request-id') ?? '',
                        diagnostic: response.headers.get(
                            'x-hyperchad-transport-diagnostic',
                        ),
                        responseText: await response.text(),
                    });
                    sharedStateConnected = false;
                    throw new Error(`shared-state SSE rejected with ${status}`);
                }

                sharedStateIdentityRecoveryAttempted = false;
                sharedStateConnected = true;
                subscribedChannels.clear();
                dispatchSharedStateEvent(
                    'shared-state-connected',
                    JSON.stringify({ session_id: sharedStateSessionId }),
                );
                await reconcileChannelSubscriptions();
            },
            onmessage: (message) =>
                handleSharedStateInboundPayload(message.data),
            onerror: (error) => {
                sharedStateConnected = false;
                subscribedChannels.clear();
                if (error && typeof error === 'object' && 'message' in error) {
                    console.error(
                        'Shared-state SSE stream error',
                        error.message,
                    );
                } else {
                    console.error('Shared-state SSE stream error', error);
                }
            },
            streamIdStorageKey: SHARED_STATE_SESSION_STORAGE_KEY,
            streamIdStorage: sessionStorage,
            streamIdCookieName: SHARED_STATE_SESSION_COOKIE_NAME,
            openWhenHidden: true,
            // A sign-in check or a proxy may refuse it for a moment, and the
            // page says nowhere that its shared state stands still
            retryRefused: true,
        },
    );
}

async function refreshSharedStateChannels(): Promise<void> {
    const channels = getDesiredChannelsFromDocument();
    setDesiredChannels(channels);

    if (channels.size === 0) {
        await reconcileChannelSubscriptions();
        return;
    }

    connectSharedStateTransportStream();
    await reconcileChannelSubscriptions();
}

export function initSharedStateTransport(): void {
    void refreshSharedStateChannels();
    document.addEventListener('click', (event) => {
        void handleSharedStateCommandClick(event);
    });

    on('domLoad', () => {
        void refreshSharedStateChannels();
    });
}

if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', initSharedStateTransport);
} else {
    initSharedStateTransport();
}
