import { onElement } from './core';

// An image with a placeholder is rendered with the placeholder as its CSS
// background, so it shows until the image paints over it. Once the image has
// loaded the background is cleared, so it can't show through transparent
// pixels, and an image that fails to load shows the placeholder instead.
const PLACEHOLDER_ATTR = 'sx-placeholder';

function placeholderImage(
    target: EventTarget | null,
): [HTMLImageElement, string] | undefined {
    if (!(target instanceof HTMLImageElement)) return;
    const placeholder = target.getAttribute(PLACEHOLDER_ATTR);
    if (!placeholder) return;
    return [target, placeholder];
}

function loaded(image: HTMLImageElement): void {
    image.style.backgroundImage = 'none';
}

function failed(image: HTMLImageElement, placeholder: string): void {
    // The placeholder itself failed: leave it to the browser
    if (image.src === new URL(placeholder, document.baseURI).href) return;
    image.removeAttribute('srcset');
    image.src = placeholder;
}

// Load and error events don't bubble, but they do pass the document while
// capturing
document.addEventListener(
    'load',
    (event) => {
        const image = placeholderImage(event.target);
        if (image) loaded(image[0]);
    },
    true,
);

document.addEventListener(
    'error',
    (event) => {
        const image = placeholderImage(event.target);
        if (image) failed(...image);
    },
    true,
);

// An image that loaded before this script ran
onElement(({ element }) => {
    const image = placeholderImage(element);
    if (image && image[0].complete && image[0].naturalWidth > 0) {
        loaded(image[0]);
    }
});
