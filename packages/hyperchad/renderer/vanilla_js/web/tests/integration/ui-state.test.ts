import { describe, it, expect, beforeEach } from 'vitest';

describe('ui-state', () => {
    beforeEach(() => {
        document.body.innerHTML = '';
        document.head
            .querySelectorAll('style[data-test]')
            .forEach((x) => x.remove());
        for (const attr of [...document.documentElement.attributes]) {
            if (attr.name.startsWith('data-hc-state-')) {
                document.documentElement.removeAttribute(attr.name);
            }
        }
        sessionStorage.clear();
    });

    async function click(code: string) {
        await import('../../src/core');
        await import('../../src/actions');
        await import('../../src/actions-click');

        const btn = document.createElement('button');
        btn.setAttribute('v-onclick', code);
        document.body.appendChild(btn);
        btn.dispatchEvent(
            new MouseEvent('click', { bubbles: true, cancelable: true }),
        );
        btn.remove();
    }

    it('a state flip restyles what depends on it', async () => {
        const style = document.createElement('style');
        style.dataset.test = '';
        style.textContent =
            'html[data-hc-state-sidebar="collapsed"] #nav{width:60px !important;}';
        document.head.appendChild(style);
        const nav = document.createElement('div');
        nav.id = 'nav';
        nav.style.width = '240px';
        document.body.appendChild(nav);

        await click("ctx.us('sidebar','collapsed')");
        expect(getComputedStyle(nav).width).toBe('60px');

        await click("ctx.ust('sidebar','collapsed','expanded')");
        expect(getComputedStyle(nav).width).toBe('240px');
    });

    it("reads the server's initial value until the client changes it", async () => {
        const { getUiState, setUiState } = await import('../../src/ui-state');
        document.documentElement.setAttribute(
            'data-hc-state-drawer-side',
            'right',
        );

        expect(getUiState('drawer side')).toBe('right');
        setUiState('drawer side', 'left');
        expect(getUiState('drawer side')).toBe('left');
    });

    it('survives a swap that replaces the root attributes', async () => {
        const { setUiState } = await import('../../src/ui-state');
        const { triggerHandlers } = await import('../../src/core');
        setUiState('sidebar', 'collapsed');

        // What a full-page morph does: the server's attributes come back
        document.documentElement.setAttribute(
            'data-hc-state-sidebar',
            'expanded',
        );
        triggerHandlers('domLoad', {
            initial: false,
            navigation: true,
            elements: [document.documentElement],
        });

        expect(
            document.documentElement.getAttribute('data-hc-state-sidebar'),
        ).toBe('collapsed');
        expect(
            JSON.parse(sessionStorage.getItem('hyperchad-ui-state')!).sidebar,
        ).toBe('collapsed');
    });
});
