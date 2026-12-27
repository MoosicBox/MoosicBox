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

const throttles: { [id: string]: { last: number } } = {};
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
        if (!c.element.id) return;

        const existing = throttles[c.element.id];
        const now = Date.now();

        if (!existing) {
            const t = { last: now };
            throttles[c.element.id] = t;
            return f();
        }

        if (now - existing.last >= duration) {
            existing.last = now;
            return f();
        }
    }

    function delay(f: () => void, ms: number) {
        setTimeout(f, ms);
    }

    // prettier-ignore
    // get_context
    const g = () => ({
        a: a,
        drn: drn,
        ss: ss,
        cf: cf,
        rs: rs,
        throttle: throttle,
        delay: delay,
        us: setUiState,
        ust: toggleUiState,
        gus: getUiState,
        element: c.element,
        event: c.event,
        value: c.value,
    });

    return eval(`const ctx=${g.name}();${script}`);
}

declare global {
    interface Window {
        triggerAction: typeof triggerAction;
    }
}

window['triggerAction'] = triggerAction;
