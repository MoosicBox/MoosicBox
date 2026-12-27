import { beforeEach, describe, expect, test, vi } from 'vitest';
import '../../src/core';
import { triggerHandlers } from '../../src/core';
import '../../src/actions';
import '../../src/actions-change';
import '../../src/actions-click';
import '../../src/actions-click-outside';
import '../../src/actions-context-menu';
import '../../src/actions-drop';
import '../../src/actions-event';
import '../../src/actions-http-events';
import '../../src/actions-immediate';
import '../../src/actions-key-down';
import '../../src/actions-key-up';
import '../../src/actions-mouse-down';
import '../../src/actions-mouse-over';
import '../../src/actions-resize';

const TITLES = [
    '50% off',
    '%41 %zz %',
    `"double" 'single' \`back\` \${no} $&`,
    '&#39;+alert(1)+&#39; &amp; &quot; <b>',
    'one\ntwo\r\n\ttab \\n \\',
    '🎵 é \u2028 日本',
];

/** The script as the renderer writes it: JSON in an escaped attribute */
function render(attr: string, title: string, prefix = '') {
    const script = `${prefix}window.__titles.push(${JSON.stringify(title)});`;
    const escaped = script
        .replaceAll('&', '&amp;')
        .replaceAll('"', '&quot;')
        .replaceAll('<', '&lt;');
    document.body.innerHTML = `<div id="root"><div id="other" v-ondrop=" "></div><input id="it" ${attr}="${escaped}"></div>`;
    triggerHandlers('domLoad', {
        initial: false,
        navigation: false,
        elements: [document.getElementById('root')!],
    });
    return document.getElementById('it')!;
}

const titles = () => (window as unknown as { __titles: string[] }).__titles;

const send = (event: Event) => (element: HTMLElement) =>
    void element.dispatchEvent(event);

const bubbles = { bubbles: true, cancelable: true };

const TRIGGERS: [string, (element: HTMLElement) => void, string?][] = [
    ['v-onclick', (x) => x.click()],
    ['v-onclickoutside', () => document.getElementById('other')!.click()],
    ['v-oncontextmenu', (x) => send(new MouseEvent('contextmenu', bubbles))(x)],
    ['v-onchange', (x) => send(new Event('change', bubbles))(x)],
    ['v-onkeydown', (x) => send(new KeyboardEvent('keydown', bubbles))(x)],
    ['v-onkeyup', (x) => send(new KeyboardEvent('keyup', bubbles))(x)],
    ['v-onmouseover', (x) => send(new MouseEvent('mouseenter'))(x)],
    ['v-onload', () => {}],
    ['v-onevent', () => dispatchEvent(new CustomEvent('v-a')), 'a:'],
    [
        'v-ondrop',
        (x) => {
            const other = document.getElementById('other')!;
            other.dispatchEvent(new DragEvent('dragstart', bubbles));
            x.dispatchEvent(new DragEvent('drop', bubbles));
        },
    ],
    [
        'v-onresize',
        (x) => {
            x.style.width = `${x.clientWidth + 10}px`;
            dispatchEvent(new Event('resize'));
        },
    ],
    [
        'v-onmousedown',
        (x) => {
            vi.useFakeTimers();
            x.dispatchEvent(new MouseEvent('mousedown', bubbles));
            vi.advanceTimersByTime(20);
            x.dispatchEvent(new MouseEvent('mouseup', bubbles));
            vi.useRealTimers();
        },
    ],
    ...[
        'before-request',
        'after-request',
        'success',
        'error',
        'abort',
        'timeout',
    ].map((name): [string, (element: HTMLElement) => void] => [
        `v-http-${name}`,
        (x) => send(new CustomEvent(`hyperchad:http-${name}`, bubbles))(x),
    ]),
];

describe('text in an action', () => {
    beforeEach(() => {
        (window as unknown as { __titles: string[] }).__titles = [];
    });

    test.each(TRIGGERS)('arrives as it is through %s', (attr, fire, prefix) => {
        for (const title of TITLES) {
            fire(render(attr, title, prefix));
            expect([...new Set(titles().splice(0))]).toEqual([title]);
        }
    });
});
