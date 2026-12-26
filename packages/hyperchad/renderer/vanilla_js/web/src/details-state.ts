import { on } from './core';

// Whether each <details> is open is the user's choice once it's in the page. A
// render that repeats what the server rendered before leaves it alone. The
// server changes it on purpose by rendering the other state than it did last
// time (as the egui renderer does), which then holds for the user too.

// What the server last rendered for each element, whatever the user did since
const rendered = new WeakMap<HTMLDetailsElement, boolean>();

/** A <details> before a swap: how it is, and how the server rendered it */
interface DetailsState {
    open: boolean;
    rendered: boolean | undefined;
}

function detailsIn(root: ParentNode): HTMLDetailsElement[] {
    const details = Array.from(root.querySelectorAll('details'));
    return root instanceof HTMLDetailsElement ? [root, ...details] : details;
}

function stateOf(element: HTMLDetailsElement): DetailsState {
    return { open: element.open, rendered: rendered.get(element) };
}

/**
 * Gives `element`, which the server renders as `open`, the state that the user
 * chose for it `before`, unless the server changes it or there was none
 */
function renderDetails(
    element: HTMLDetailsElement,
    open: boolean,
    before: DetailsState | undefined,
) {
    rendered.set(element, open);

    const keeps =
        before && (before.rendered === undefined || before.rendered === open);
    const state = keeps ? before.open : open;
    if (element.open !== state) element.open = state;
}

/** Notes the state of the new <details> in `root`, before the user changes it */
export function recordDetails(root: ParentNode) {
    for (const element of detailsIn(root)) {
        if (!rendered.has(element)) rendered.set(element, element.open);
    }
}

/**
 * For a swap that replaces elements instead of morphing them: remembers the
 * <details> in `root`, and returns a function that gives those with the same
 * id in the new content their state back
 */
export function captureDetails(root: ParentNode): (root: ParentNode) => void {
    const before = new Map(
        detailsIn(root)
            .filter((element) => element.id)
            .map((element) => [element.id, stateOf(element)]),
    );

    return (root) => {
        for (const element of detailsIn(root)) {
            renderDetails(element, element.open, before.get(element.id));
        }
    };
}

function summaryOf(element: HTMLDetailsElement): string {
    return element.querySelector('summary')?.textContent?.trim() ?? '';
}

/**
 * The <details> without an id among the children of `parent`, by summary. Those
 * that share theirs can't be told apart by it, and are `null`.
 */
function bySummary(
    parent: ParentNode | null,
): Map<string, HTMLDetailsElement | null> {
    const found = new Map<string, HTMLDetailsElement | null>();
    for (const child of parent?.children ?? []) {
        if (!(child instanceof HTMLDetailsElement) || child.id) continue;
        const summary = summaryOf(child);
        found.set(summary, found.has(summary) ? null : child);
    }
    return found;
}

/**
 * For a morph of `root`: remembers its <details>, and returns a function that
 * renders `node` into `element`, before the morph changes its content.
 *
 * A morph reuses elements for others that happen to be in their place, whose
 * state must not pass on. So the state comes from the element with the same id
 * or, without one, from the sibling with the same summary, else from the one
 * in the same place, unless that is now somewhere else. On `anotherPage` only
 * an id counts. An element that the morph `added` has no place of its own yet.
 */
export function trackDetails(root: Element, anotherPage: boolean) {
    const before = new Map<HTMLDetailsElement, DetailsState>();
    const siblingsBefore = new Map<ParentNode, ReturnType<typeof bySummary>>();
    for (const element of detailsIn(root)) {
        before.set(element, stateOf(element));
        const parent = element.parentNode;
        if (parent && !siblingsBefore.has(parent)) {
            siblingsBefore.set(parent, bySummary(parent));
        }
    }

    const siblingsNow = new Map<
        ParentNode | null,
        ReturnType<typeof bySummary>
    >();
    const now = (parent: ParentNode | null) => {
        let siblings = siblingsNow.get(parent);
        if (!siblings) {
            siblings = bySummary(parent);
            siblingsNow.set(parent, siblings);
        }
        return siblings;
    };

    const previous = (
        element: HTMLDetailsElement,
        node: HTMLDetailsElement,
        added: boolean,
    ): HTMLDetailsElement | undefined => {
        if (node.id) return node.id === element.id ? element : undefined;
        if (anotherPage) return undefined;

        const siblings = now(node.parentNode);
        const summary = summaryOf(node);
        const same =
            siblings.get(summary) &&
            element.parentNode &&
            siblingsBefore.get(element.parentNode)?.get(summary);
        if (same) return same;

        // Finding `node` itself doesn't put the element somewhere else: it had
        // siblings with the same summary, and is now rendered without them
        const other = siblings.get(summaryOf(element));
        return added || (other && other !== node) ? undefined : element;
    };

    return (
        element: HTMLDetailsElement,
        node: HTMLDetailsElement,
        added: boolean,
    ) => {
        const from = previous(element, node, added);
        renderDetails(element, node.open, from && before.get(from));
    };
}

on('domLoad', () => recordDetails(document));

if (document.readyState !== 'loading') {
    recordDetails(document);
}
