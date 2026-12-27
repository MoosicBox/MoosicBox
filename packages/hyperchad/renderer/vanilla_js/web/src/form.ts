import { appendQueryParams, elementFetch } from './core';
import { withCsrfHeader } from './csrf';
import {
    beginNavigation,
    dropPrefetches,
    readPage,
    showAnswer,
} from './nav-base';
import { processRoute, waitForPendingRoutes } from './routing';

const pendingSubmissions = new WeakSet<HTMLFormElement>();

function submitControls(
    form: HTMLFormElement,
): (HTMLButtonElement | HTMLInputElement)[] {
    return Array.from(
        form.querySelectorAll<HTMLButtonElement | HTMLInputElement>(
            'button:not([type]), button[type="submit"], input[type="submit"], input[type="image"]',
        ),
    );
}

function beginSubmission(form: HTMLFormElement): () => void {
    pendingSubmissions.add(form);
    form.setAttribute('aria-busy', 'true');
    const controls = submitControls(form).map((control) => ({
        control,
        disabled: control.disabled,
    }));
    controls.forEach(({ control }) => {
        control.disabled = true;
    });

    return () => {
        pendingSubmissions.delete(form);
        form.removeAttribute('aria-busy');
        controls.forEach(({ control, disabled }) => {
            control.disabled = disabled;
        });
    };
}

function initFormHandler() {
    document.addEventListener(
        'submit',
        async (e) => {
            const element = e.target as HTMLElement;

            if (!(element instanceof HTMLFormElement)) return;

            const hasHxRoute = ['get', 'post', 'put', 'delete', 'patch'].some(
                (method) => element.hasAttribute(`hx-${method}`),
            );
            const action = element.getAttribute('action');

            // If no hx-* and no action, let browser handle natively
            if (!hasHxRoute && !action) return;

            e.preventDefault();

            if (pendingSubmissions.has(element)) return false;
            const endSubmission = beginSubmission(element);
            const isLatest = action ? beginNavigation() : undefined;

            try {
                // Preserve request ordering when a change-triggered draft save is
                // still in flight for this form.
                await waitForPendingRoutes(element);

                // Build form data
                let form: HTMLFormElement | null = element;
                const formData = new FormData();

                while (form) {
                    const current = new FormData(form);

                    for (const pair of current.entries()) {
                        formData.append(pair[0], pair[1]);
                    }

                    // TODO: Add support for no inheritance form
                    form = form.parentElement?.closest('form') ?? null;
                }

                // Step 1: Execute hx-* route first (if present)
                if (hasHxRoute) {
                    const ok = await processRoute(element, { body: formData });
                    // What it says about the error must stay to be read
                    if (!ok) return false;
                }

                // Step 2: Execute action navigation (if present)
                if (action) {
                    const method = (
                        element.getAttribute('method') || 'GET'
                    ).toUpperCase();
                    const fetchOptions: RequestInit = {
                        method,
                        headers: withCsrfHeader(),
                    };

                    let url = action;
                    if (method === 'GET') {
                        url = appendQueryParams(action, formData);
                    } else {
                        // POST/PUT/etc - send form data in body
                        fetchOptions.body = formData;
                    }

                    // Fetch and trigger swapDom (same as anchor navigation)
                    const answer = await readPage(
                        url,
                        method,
                        elementFetch(url, fetchOptions, element),
                    );

                    // What was sent and failed is reported in any case
                    const report =
                        method !== 'GET' && answer.type === 'failure';
                    if (!isLatest?.() && !report) return false;
                    if (answer.type === 'other' && method === 'GET') {
                        window.location.assign(url);
                    } else {
                        showAnswer(answer);
                    }
                }

                return false;
            } finally {
                dropPrefetches();
                endSubmission();
            }
        },
        true,
    );
}

if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', initFormHandler);
} else {
    initFormHandler();
}
