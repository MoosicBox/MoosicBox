import { evaluate } from './actions';
import { handleError, createEventDelegator } from './core';

createEventDelegator('keydown', 'v-onkeydown', (element, attr, event) => {
    const keyEvent = event as KeyboardEvent;
    handleError('onkeydown', () =>
        evaluate(attr, {
            element,
            event: keyEvent,
            value: keyEvent.key,
        }),
    );
});
