import { describe, it, expect, beforeEach } from 'vitest';

type TestWindow = Record<string, unknown>;

describe('actions-context-menu', () => {
    beforeEach(() => {
        document.body.innerHTML = '';
        delete (window as unknown as TestWindow).__menu;
    });

    it('runs the actions on right-click instead of the browser menu', async () => {
        await import('../../src/core');
        await import('../../src/actions');
        await import('../../src/actions-context-menu');

        const row = document.createElement('div');
        row.setAttribute('v-oncontextmenu', 'window.__menu = true');
        const title = document.createElement('span');
        row.appendChild(title);
        document.body.appendChild(row);

        const event = new MouseEvent('contextmenu', {
            bubbles: true,
            cancelable: true,
        });
        title.dispatchEvent(event);

        expect((window as unknown as TestWindow).__menu).toBe(true);
        expect(event.defaultPrevented).toBe(true);
    });

    it('leaves the browser menu alone elsewhere', async () => {
        await import('../../src/core');
        await import('../../src/actions');
        await import('../../src/actions-context-menu');

        const plain = document.createElement('div');
        document.body.appendChild(plain);

        const event = new MouseEvent('contextmenu', {
            bubbles: true,
            cancelable: true,
        });
        plain.dispatchEvent(event);

        expect(event.defaultPrevented).toBe(false);
    });
});
