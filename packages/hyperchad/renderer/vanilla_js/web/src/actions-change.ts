import { evaluate } from './actions';
import { handleError, createEventDelegator } from './core';

createEventDelegator('input', 'v-onchange', (element, attr, event) => {
    const value = (event.target as HTMLInputElement).value;
    handleError('oninput', () => evaluate(attr, { element, event, value }));
});

createEventDelegator('change', 'v-onchange', (element, attr, event) => {
    const value = (event.target as HTMLInputElement).value;
    handleError('onchange', () => evaluate(attr, { element, event, value }));
});
