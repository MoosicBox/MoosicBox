import { describe, expect, test, vi } from 'vitest';
import { http, HttpResponse } from 'msw';
import { triggerHandlers } from '../../src/core';
import '../../src/idiomorph';
import { test as testWithWorker } from '../helpers/test-extend';
import {
    describeDetailsState,
    details,
    html,
    render,
    renderDocument,
    start,
    toggle,
} from '../helpers/details-state';

describeDetailsState();

describe('the open state of <details> that a morph reuses', () => {
    const anonymous = (summary: string, content = '') =>
        `<details><summary>${summary}</summary>${content}</details>`;
    const first = () => document.querySelector('details') as HTMLDetailsElement;

    test('stays without an id', () => {
        start(anonymous('A'));
        toggle(first());
        render(anonymous('A', 'new'));
        expect(first().textContent).toContain('new');
        expect(first().open).toBe(true);
    });

    test('stays without an id when its summary changes', () => {
        start(anonymous('1 file') + anonymous('Log'));
        toggle(first());
        render(anonymous('2 files') + anonymous('Log'));
        expect(first().textContent).toBe('2 files');
        expect(first().open).toBe(true);
    });

    test('follows an element without an id by its summary', () => {
        const states = () =>
            Array.from(document.querySelectorAll('details')).map((element) => [
                element.textContent,
                element.open,
            ]);

        start(anonymous('A') + anonymous('B'));
        toggle(first());
        render(anonymous('New') + anonymous('A') + anonymous('B'));
        expect(states()).toEqual([
            ['New', false],
            ['A', true],
            ['B', false],
        ]);

        render(anonymous('B') + anonymous('A'));
        expect(states()).toEqual([
            ['B', false],
            ['A', true],
        ]);

        render(anonymous('B'));
        expect(states()).toEqual([['B', false]]);
    });

    test('stays when an element refreshes itself beside one with the same summary', () => {
        start(anonymous('Log') + anonymous('Log'));
        const [one, other] = document.querySelectorAll('details');
        toggle(one);

        for (const target of [one, other]) {
            triggerHandlers('swapHtml', {
                target,
                html: anonymous('Log', 'new'),
                strategy: 'this',
            });
            expect(target.textContent).toContain('new');
            expect(one.open).toBe(true);
            expect(other.open).toBe(false);
        }
    });

    test('stays with an element that moves', () => {
        start(html('a', false) + html('b', false));
        toggle(details('a'));
        render(`${html('b', false)}<section>${html('a', false)}</section>`);
        expect(details('a').open).toBe(true);
        expect(details('b').open).toBe(false);
    });

    test('is the one of the server for an added element with known content', () => {
        const inner = '<p id="known"></p>';
        start(inner);
        render(
            `<details open><summary>A</summary>${inner}</details>` +
                anonymous('B'),
        );
        expect(first().open).toBe(true);
    });

    test('is not passed on to an element with another id', () => {
        start(anonymous('A'));
        toggle(first());
        render(html('b', false));
        expect(details('b').open).toBe(false);
    });

    test('is not passed on to another page, except by id', () => {
        start(anonymous('A') + html('menu', false));
        toggle(first());
        toggle(details('menu'));

        const url = window.location.href;
        renderDocument(anonymous('B') + html('menu', false), '/other-page');
        history.replaceState({}, '', url);

        expect(first().textContent).toBe('B');
        expect(first().open).toBe(false);
        expect(details('menu').open).toBe(true);
    });
});

// The example of the README
describe('a form inside a <details>', () => {
    const page = (revision: number, name: string, error = '') =>
        `<div id="name">
            <details id="name-${revision}">
                <summary>Name: ${name}</summary>
                <form hx-post="/name" hx-target="#name">
                    ${error}
                    <input name="name" value="${name}" />
                    <button type="submit">Save</button>
                </form>
            </details>
        </div>`;
    const element = () =>
        document.querySelector('#name details') as HTMLDetailsElement;

    testWithWorker('closes it once it is saved', async ({ worker }) => {
        let requests = 0;
        worker.use(
            http.post('/name', () => {
                requests++;
                return new HttpResponse(
                    requests === 1
                        ? page(7, 'Ada', '<p>Too short</p>')
                        : page(8, 'Grace'),
                    { headers: { 'content-type': 'text/html' } },
                );
            }),
        );
        await import('../../src/form');
        start('');
        document.body.innerHTML = page(7, 'Ada');
        toggle(element());
        const save = () => element().querySelector('button')?.click();

        save();
        await vi.waitFor(() =>
            expect(element().textContent).toContain('Too short'),
        );
        expect(element().open).toBe(true);

        await vi.waitFor(() =>
            expect(element().querySelector('button')?.disabled).toBe(false),
        );
        save();
        await vi.waitFor(() =>
            expect(element().textContent).toContain('Grace'),
        );
        expect(element().open).toBe(false);
    });
});
