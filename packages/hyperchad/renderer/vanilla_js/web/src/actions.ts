import { withCsrfHeader } from './csrf';
import { dropPrefetches } from './nav-base';
import { errorText, requestFailed, statusText } from './response';
import { getUiState, setUiState, toggleUiState } from './ui-state';

export function triggerAction(action: {
    action: unknown;
    value?: unknown | undefined;
}) {
    const url = '$action';
    const method = 'POST';

    fetch(url, {
        method,
        headers: withCsrfHeader({ 'content-type': 'application/json' }),
        body: JSON.stringify(action),
    })
        .then(
            (resp) => {
                if (resp.ok) return;
                const { status } = resp;
                requestFailed({ url, method, status, error: statusText(resp) });
            },
            (error) => requestFailed({ url, method, error: errorText(error) }),
        )
        .finally(dropPrefetches);
}

// When each throttled script of an element last ran. An element with an ID
// keeps them when a render replaces it.
type Throttles = Map<string, { last: number; duration: number }>;
const throttlesById: { [id: string]: Throttles } = {};
const throttlesByElement = new WeakMap<HTMLElement, Throttles>();

function throttlesOf(element: HTMLElement): Throttles {
    let throttles = element.id
        ? throttlesById[element.id]
        : throttlesByElement.get(element);
    if (!throttles) {
        throttles = new Map();
        if (element.id) throttlesById[element.id] = throttles;
        else throttlesByElement.set(element, throttles);
    }
    return throttles;
}

// Runs a script, and returns the value of its last statement. It's a `Function`
// so that the script sees `ctx`, but none of the names in this file, which its
// variables could hide. Strict, so that those variables stay in it.
//
// Made when the first script runs: where a page's policy forbids `eval`, making
// it throws, which would stop everything else in this module too.
let run: ((ctx: object, script: string) => unknown) | undefined;

const styleOverrides: { [id: string]: Set<string> } = {};

export function evaluate<T>(
    script: string,
    c: Record<string, unknown> & {
        element: HTMLElement;
        event?: Event | undefined;
        value?: unknown;
    },
): T {
    // for all non-null elements
    function a(elements: (HTMLElement | null)[], f: (x: HTMLElement) => void) {
        elements.filter((x) => !!x).forEach(f);
    }

    // data_reset_name
    // The CSS property of a style name (`backgroundColor` is
    // `background-color`)
    function cssProperty(name: string): string {
        return name.replace(/[A-Z]/g, (c) => `-${c.toLowerCase()}`);
    }

    function drn(name: string): string {
        return `vReset${name[0].toUpperCase()}${name.slice(1)}`;
    }

    // call_function
    function cf(
        elements: (HTMLElement | null)[],
        name: keyof HTMLElement,
        ...args: unknown[]
    ) {
        a(elements, (x) => {
            (x[name] as (...x: unknown[]) => void).apply(x, args);
        });
    }

    // set_style
    function ss<
        T extends Exclude<keyof CSSStyleDeclaration, 'length' | 'parentRule'>,
    >(
        elements: (HTMLElement | null)[],
        name: T,
        value: CSSStyleDeclaration[T] | null,
    ) {
        a(elements, (x) => {
            const dataName = drn(name as string);
            if (typeof x.dataset[dataName] === 'undefined') {
                x.dataset[dataName] = x.style[name] as string;
            }
            // `display: null` shows the element: with its own display, else
            // the layout the renderer noted for a hidden element, else its
            // natural one
            let css = value as string | null;
            if (name === 'display' && css === null) {
                const original = x.dataset[dataName];
                css =
                    original && original !== 'none'
                        ? original
                        : (x.dataset.hcDisplay ?? '');
            }
            // An action outranks a responsive rule (`!important` in a
            // stylesheet), as it does on every renderer
            x.style.setProperty(
                cssProperty(name as string),
                css ?? '',
                'important',
            );

            if (x.id && c.element.id) {
                (styleOverrides[x.id] = styleOverrides[x.id] ?? new Set()).add(
                    c.element.id,
                );
            }
        });
    }

    // reset_style
    function rs<
        T extends Exclude<keyof CSSStyleDeclaration, 'length' | 'parentRule'>,
    >(elements: (HTMLElement | null)[], name: T) {
        a(elements, (x) => {
            if (x.id && c.element.id) {
                const o = styleOverrides[x.id];
                o?.delete(c.element.id);
                if ((o?.size ?? 0) > 0) return;
            }

            x.style.setProperty(
                cssProperty(name as string),
                x.dataset[drn(name as string)] ?? '',
                '',
            );
        });
    }

    function throttle(f: () => T, duration: number): T | undefined {
        const throttles = throttlesOf(c.element);
        const script = f.toString();
        const last = throttles.get(script)?.last;
        const now = Date.now();

        if (last === undefined || now - last >= duration) {
            // A script with another value in each render would add up
            throttles.forEach((x, key) => {
                if (now - x.last >= x.duration) throttles.delete(key);
            });
            throttles.set(script, { last: now, duration });
            return f();
        }
    }

    function delay(f: () => void, ms: number) {
        setTimeout(f, ms);
    }

    const range = (start: number, end: number, inclusive: boolean) =>
        Array.from(
            { length: Math.max(0, end - start + (inclusive ? 1 : 0)) },
            (_, i) => start + i,
        );

    // The scripts that undo the branches this one took
    const resets: string[] = [];

    // add_reset
    function ar(reset: string) {
        resets.push(reset);
    }

    // get_resets, after the `reset` of what runs in any case
    function gr(reset: string): string {
        return reset + resets.join('');
    }

    run ??= new Function(
        'ctx',
        '"use strict";return eval(arguments[1])',
    ) as NonNullable<typeof run>;

    return run(
        {
            a: a,
            drn: drn,
            ss: ss,
            cf: cf,
            rs: rs,
            throttle: throttle,
            delay: delay,
            range: range,
            ar: ar,
            gr: gr,
            us: setUiState,
            ust: toggleUiState,
            gus: getUiState,
            element: c.element,
            event: c.event,
            value: c.value,
        },
        script,
    ) as T;
}

declare global {
    interface Window {
        triggerAction: typeof triggerAction;
    }
}

window['triggerAction'] = triggerAction;
