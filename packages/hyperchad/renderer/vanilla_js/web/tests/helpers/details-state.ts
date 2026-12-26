/**
 * What holds for the open state of <details> with either plugin that swaps
 * content. Each has its own test file, since both would handle the same swaps.
 */
import { beforeEach, describe, expect, test } from 'vitest';
import { triggerHandlers } from '../../src/core';

export const details = (id: string) =>
    document.getElementById(id) as HTMLDetailsElement;

export const toggle = (element: HTMLDetailsElement) =>
    element.querySelector('summary')?.click();

export const html = (id: string, open: boolean, text = '') =>
    `<details id="${id}"${open ? ' open' : ''}><summary>${id}</summary>${text}</details>`;

export const root = (content: string) => `<div id="root">${content}</div>`;

/** Starts a page with `content` */
export function start(content: string) {
    document.body.innerHTML = root(content);
    triggerHandlers('domLoad', {
        initial: true,
        navigation: false,
        elements: [document.documentElement],
    });
}

export function render(content: string) {
    triggerHandlers('swapHtml', {
        target: '#root',
        html: root(content),
        strategy: 'this',
    });
}

export function renderDocument(content: string, url?: string) {
    triggerHandlers('swapDom', {
        html: `<!DOCTYPE html><html><head></head><body>${root(content)}</body></html>`,
        url,
    });
}

export function describeDetailsState() {
    describe('the open state of <details>', () => {
        beforeEach(() => start(html('closed', false) + html('open', true)));

        test('stays as the user chose it through updates', () => {
            toggle(details('closed'));
            toggle(details('open'));

            for (const text of ['one', 'two']) {
                render(html('closed', false, text) + html('open', true, text));

                expect(details('closed').textContent).toContain(text);
                expect(details('closed').open).toBe(true);
                expect(details('open').open).toBe(false);
            }
        });

        test('stays through an update of its children', () => {
            toggle(details('closed'));
            triggerHandlers('swapHtml', {
                target: '#root',
                html: html('closed', false, 'new'),
                strategy: 'children',
            });
            expect(details('closed').textContent).toContain('new');
            expect(details('closed').open).toBe(true);
        });

        test('stays when the whole document is rendered again', () => {
            toggle(details('closed'));
            renderDocument(html('closed', false, 'new'));
            expect(details('closed').textContent).toContain('new');
            expect(details('closed').open).toBe(true);
        });

        test('changes when the server renders another state than before', () => {
            render(html('closed', true) + html('open', false));
            expect(details('closed').open).toBe(true);
            expect(details('open').open).toBe(false);

            toggle(details('closed'));
            render(html('closed', true));
            expect(details('closed').open).toBe(false);

            // The user's choice gives way to a change of the server
            render(html('closed', false));
            render(html('closed', true));
            expect(details('closed').open).toBe(true);
        });

        test('is the one of the server for an added element', () => {
            toggle(details('closed'));
            render(
                html('new-open', true) +
                    html('closed', false) +
                    html('open', true) +
                    html('new-closed', false),
            );
            expect(details('new-open').open).toBe(true);
            expect(details('new-closed').open).toBe(false);
            expect(details('closed').open).toBe(true);

            toggle(details('new-closed'));
            render(html('new-closed', false));
            expect(details('new-closed').open).toBe(true);
        });
    });
}
