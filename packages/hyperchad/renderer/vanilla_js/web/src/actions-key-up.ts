import { evaluate } from './actions';
import { handleError, createEventDelegator } from './core';

createEventDelegator('keyup', 'v-onkeyup', (element, attr, event) => {
    const keyEvent = event as KeyboardEvent;
    handleError('onkeyup', () =>
        evaluate(attr, {
            element,
            event: keyEvent,
            value: keyEvent.key,
        }),
    );
});
