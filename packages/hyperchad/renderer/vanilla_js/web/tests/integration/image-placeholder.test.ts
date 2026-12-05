import { beforeAll, beforeEach, describe, expect, it } from 'vitest';

const PIXEL =
    'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=';
const PLACEHOLDER =
    'data:image/svg+xml,<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"/>';

function image(src: string): HTMLImageElement {
    const element = document.createElement('img');
    element.setAttribute('sx-placeholder', PLACEHOLDER);
    element.setAttribute('srcset', `${src} 1x`);
    element.style.backgroundImage = `url('${PLACEHOLDER}')`;
    element.src = src;
    return element;
}

function settled(element: HTMLImageElement): Promise<void> {
    return new Promise((resolve) => {
        element.addEventListener('load', () => resolve(), { once: true });
        element.addEventListener('error', () => resolve(), { once: true });
    });
}

describe('image placeholders', () => {
    beforeAll(async () => {
        await import('../../src/image-placeholder');
    });

    beforeEach(() => {
        document.body.innerHTML = '';
    });

    it('clears the placeholder once the image loads', async () => {
        const element = image(PIXEL);
        const done = settled(element);
        document.body.appendChild(element);
        await done;

        expect(element.style.backgroundImage).toBe('none');
        expect(element.getAttribute('src')).toBe(PIXEL);
    });

    it('shows the placeholder in place of an image that fails to load', async () => {
        const element = image('/does-not-exist.png');
        const done = settled(element);
        document.body.appendChild(element);
        await done;
        // The placeholder then loads in its place
        await settled(element);

        expect(element.getAttribute('src')).toBe(PLACEHOLDER);
        expect(element.hasAttribute('srcset')).toBe(false);
    });

    it('leaves an image without a placeholder alone', async () => {
        const element = document.createElement('img');
        element.style.backgroundImage = `url('${PLACEHOLDER}')`;
        element.src = '/does-not-exist.png';
        const done = settled(element);
        document.body.appendChild(element);
        await done;

        expect(element.getAttribute('src')).toBe('/does-not-exist.png');
        expect(element.style.backgroundImage).not.toBe('none');
    });

    it('clears the placeholder of an image that loaded before it was seen', async () => {
        const { processElement } = await import('../../src/core');
        const element = image(PIXEL);
        element.removeAttribute('sx-placeholder');
        const done = settled(element);
        document.body.appendChild(element);
        await done;

        element.setAttribute('sx-placeholder', PLACEHOLDER);
        processElement(element, true);

        expect(element.style.backgroundImage).toBe('none');
    });
});
