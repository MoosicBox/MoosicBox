import { describe, it, expect, beforeEach } from 'vitest';

type TestWindow = Record<string, unknown>;

function item(id: string): HTMLElement {
    const element = document.createElement('div');
    element.id = id;
    element.setAttribute('v-ondrop', `window.__dropped = [ctx.value, '${id}']`);
    return element;
}

function drag(type: string, target: HTMLElement): DragEvent {
    const event = new Event(type, {
        bubbles: true,
        cancelable: true,
    }) as DragEvent;
    target.dispatchEvent(event);
    return event;
}

async function load() {
    await import('../../src/core');
    await import('../../src/actions');
    await import('../../src/actions-drop');
    // Let attribute observers see the new elements
    await new Promise((resolve) => setTimeout(resolve, 0));
}

describe('actions-drop', () => {
    beforeEach(() => {
        document.body.innerHTML = '';
        delete (window as unknown as TestWindow).__dropped;
    });

    it('drops one element on another with the dragged ID as the value', async () => {
        const first = item('queue-1');
        const second = item('queue-2');
        document.body.append(first, second);
        await load();

        expect(first.draggable).toBe(true);
        drag('dragstart', first);
        expect(drag('dragover', second).defaultPrevented).toBe(true);
        drag('drop', second);

        expect((window as unknown as TestWindow).__dropped).toEqual([
            'queue-1',
            'queue-2',
        ]);
    });

    it('ignores dropping an element on itself', async () => {
        const only = item('queue-1');
        document.body.append(only);
        await load();

        drag('dragstart', only);
        drag('drop', only);

        expect((window as unknown as TestWindow).__dropped).toBeUndefined();
    });

    it('does not take drops when nothing of its kind is being dragged', async () => {
        const target = item('queue-2');
        document.body.append(target);
        await load();
        drag('dragend', document.body);

        expect(drag('dragover', target).defaultPrevented).toBe(false);
    });
});
