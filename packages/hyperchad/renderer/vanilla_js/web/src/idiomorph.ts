import {
    on,
    triggerHandlers,
    clearProcessedElements,
    renewDelivered,
} from './core';
import { recordDetails, trackDetails } from './details-state';
import { ConfigCallbacks, Idiomorph } from './vendored/idiomorph.esm';
import {
    captureReadingPosition,
    restoreReadingPosition,
} from './reading-position';

/**
 * Keeps the `open` state that the user chose for each <details> through a
 * morph of `root` (see details-state.ts)
 */
function keepDetails(root: Element, anotherPage: boolean): ConfigCallbacks {
    const renderDetails = trackDetails(root, anotherPage);
    // The new node that is being added, either as a clone or by morphing an
    // empty element into it
    let adding: Node | undefined;

    const render = (element: Node, node: Node | undefined, added: boolean) => {
        if (
            element instanceof HTMLDetailsElement &&
            node instanceof HTMLDetailsElement
        ) {
            renderDetails(element, node, added);
        }
    };

    return {
        beforeNodeAdded: (node) => {
            adding = node;
            return true;
        },
        beforeNodeMorphed: (element, node) => {
            render(element, node, node === adding);
            adding = undefined;
            return true;
        },
        afterNodeAdded: (node) => {
            // Unless it was morphed, and so rendered above
            render(node, adding, true);
            adding = undefined;
            if (node instanceof Element) recordDetails(node);
        },
        beforeAttributeUpdated: (attr, element) =>
            attr !== 'open' || !(element instanceof HTMLDetailsElement),
    };
}

on('swapDom', ({ html, url, replace, restored }) => {
    if (typeof url === 'string') {
        console.debug('Navigating to', url);
        if (replace) {
            history.replaceState({}, '', url);
        } else {
            history.pushState({}, '', url);
        }
    }
    if (typeof html === 'string' && html.indexOf('<!DOCTYPE') === 0) {
        html = html.substring(html.indexOf('>') + 1);
    }

    // Clear processed elements cache for full document swaps
    // This ensures elements get reprocessed even when returning to cached pages
    clearProcessedElements();

    Idiomorph.morph(document.documentElement, html, {
        head: { style: 'morph' },
        callbacks: keepDetails(
            document.documentElement,
            typeof url === 'string' && (!replace || restored === true),
        ),
    });
    renewDelivered(document.documentElement, true);

    triggerHandlers('domLoad', {
        initial: false,
        navigation: typeof url === 'string',
        elements: [document.documentElement],
    });
});
on('swapHtml', ({ target, html, strategy }) => {
    // Resolve target to element
    if (typeof target === 'string') {
        const element = document.querySelector(target);
        if (!element) return;

        target = element as HTMLElement;
    }

    // Handle delete
    if (strategy === 'delete') {
        target.remove();
        return;
    }

    // Handle none
    if (strategy === 'none') return;

    // Handle positional insertions using native DOM API
    if (
        ['beforebegin', 'afterbegin', 'beforeend', 'afterend'].includes(
            strategy,
        )
    ) {
        const htmlString = typeof html === 'string' ? html : html.outerHTML;
        const position = strategy as InsertPosition;

        target.insertAdjacentHTML(position, htmlString);

        // Collect newly inserted elements
        const newElement = getInsertedElements(target, position);

        if (newElement) {
            triggerHandlers('domLoad', {
                initial: false,
                navigation: false,
                elements: [newElement],
            });
        }
        return;
    }

    const resolvedTarget = target;
    const readingPosition = captureReadingPosition(resolvedTarget);

    // Handle morph strategies (children, this) using Idiomorph
    // Map to idiomorph's innerHTML/outerHTML terminology
    // Where the target sits, to find what takes its place if the morph
    // replaces it rather than morphing it in place
    const parent = resolvedTarget.parentNode;
    const previous = resolvedTarget.previousSibling;
    const next = resolvedTarget.nextSibling;

    Idiomorph.morph(resolvedTarget, html, {
        morphStyle: strategy === 'children' ? 'innerHTML' : 'outerHTML',
        callbacks: keepDetails(resolvedTarget, false),
    });

    restoreReadingPosition(readingPosition);

    // What the render delivered: the target, morphed in place, or the
    // elements that took its place when it couldn't be (such as a fragment
    // without the target's id), which need their routes and handlers too
    const delivered = resolvedTarget.isConnected
        ? [resolvedTarget]
        : replacements(parent, previous, next);
    if (delivered.length > 0) {
        for (const element of delivered) {
            renewDelivered(element, strategy !== 'children');
        }
        clearProcessedElements();
        triggerHandlers('domLoad', {
            initial: false,
            navigation: false,
            elements: delivered,
        });
    }
});

/** The elements between `previous` and `next` in `parent` */
function replacements(
    parent: ParentNode | null,
    previous: ChildNode | null,
    next: ChildNode | null,
): HTMLElement[] {
    if (!parent) return [];
    const elements: HTMLElement[] = [];
    let node = previous ? previous.nextSibling : parent.firstChild;
    while (node && node !== next) {
        if (node instanceof HTMLElement) elements.push(node);
        node = node.nextSibling;
    }
    return elements;
}

function getInsertedElements(
    target: HTMLElement,
    position: InsertPosition,
): HTMLElement | undefined {
    switch (position) {
        case 'beforebegin':
            if (target.previousElementSibling instanceof HTMLElement)
                return target.previousElementSibling;
            break;
        case 'afterbegin':
            if (target.firstElementChild instanceof HTMLElement)
                return target.firstElementChild;
            break;
        case 'beforeend':
            if (target.lastElementChild instanceof HTMLElement)
                return target.lastElementChild;
            break;
        case 'afterend':
            if (target.nextElementSibling instanceof HTMLElement)
                return target.nextElementSibling;
            break;
    }
}
