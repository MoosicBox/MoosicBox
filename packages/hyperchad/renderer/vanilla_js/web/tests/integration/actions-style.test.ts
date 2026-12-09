import { describe, it, expect, beforeEach } from 'vitest';

describe('actions-style', () => {
    beforeEach(() => {
        document.body.innerHTML = '';
        document.head
            .querySelectorAll('style[data-test]')
            .forEach((x) => x.remove());
    });

    async function click(code: string) {
        await import('../../src/core');
        await import('../../src/actions');
        await import('../../src/actions-click');

        const btn = document.createElement('button');
        btn.id = 'btn';
        btn.setAttribute('v-onclick', code);
        document.body.appendChild(btn);
        btn.dispatchEvent(
            new MouseEvent('click', { bubbles: true, cancelable: true }),
        );
    }

    function rule(css: string) {
        const style = document.createElement('style');
        style.dataset.test = '';
        style.textContent = css;
        document.head.appendChild(style);
    }

    it('an action outranks a responsive rule', async () => {
        // What a matching breakpoint writes: an `!important` stylesheet rule
        rule('#panel { display: none !important; }');
        const panel = document.createElement('div');
        panel.id = 'panel';
        panel.style.display = 'flex';
        document.body.appendChild(panel);
        expect(getComputedStyle(panel).display).toBe('none');

        await click(
            "ctx.ss([document.getElementById('panel')],'display',null)",
        );

        expect(getComputedStyle(panel).display).toBe('flex');
    });

    it('showing a hidden flex element restores its flex layout', async () => {
        const panel = document.createElement('div');
        panel.id = 'panel';
        panel.style.display = 'none';
        panel.dataset.hcDisplay = 'flex';
        document.body.appendChild(panel);

        await click(
            "ctx.ss([document.getElementById('panel')],'display',null)",
        );

        expect(getComputedStyle(panel).display).toBe('flex');
    });

    it('showing a hidden block element gives it its natural display', async () => {
        const panel = document.createElement('div');
        panel.id = 'panel';
        panel.style.display = 'none';
        document.body.appendChild(panel);

        await click(
            "ctx.ss([document.getElementById('panel')],'display',null)",
        );

        expect(getComputedStyle(panel).display).toBe('block');
    });

    it('resetting a style restores the original without outranking rules', async () => {
        const panel = document.createElement('div');
        panel.id = 'panel';
        panel.style.backgroundColor = 'red';
        document.body.appendChild(panel);

        await click(
            "ctx.ss([document.getElementById('panel')],'backgroundColor','blue')",
        );
        expect(panel.style.getPropertyPriority('background-color')).toBe(
            'important',
        );
        await click(
            "ctx.rs([document.getElementById('panel')],'backgroundColor')",
        );

        expect(panel.style.backgroundColor).toBe('red');
        expect(panel.style.getPropertyPriority('background-color')).toBe('');
    });
});
