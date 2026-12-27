import { evaluate } from './actions';
import { handleError, createEventDelegator } from './core';

// fx-context-menu runs an element's actions on a right-click (or a long press
// that the browser reports as one) in place of the browser's own menu
createEventDelegator(
    'contextmenu',
    'v-oncontextmenu',
    (element, attr, event) => {
        event.preventDefault();
        handleError('oncontextmenu', () => evaluate(attr, { element, event }));
    },
);
