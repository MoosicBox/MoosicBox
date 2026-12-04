import { evaluate } from './actions';
import { handleError, decodeHtml, createEventDelegator, onAttr } from './core';

// fx-drop makes an element draggable and a place to drop others like it.
// Dropping one on another runs the target's actions with the dragged
// element's ID as the event value, so a list can reorder itself.
let dragged: string | undefined;

onAttr('v-ondrop', ({ element }) => {
    element.draggable = true;
});

createEventDelegator('dragstart', 'v-ondrop', (element, _attr, event) => {
    const dragEvent = event as DragEvent;
    dragged = element.id;
    if (dragEvent.dataTransfer) {
        dragEvent.dataTransfer.effectAllowed = 'move';
        dragEvent.dataTransfer.setData('text/plain', element.id);
    }
});

// Only elements that take a drop let the browser drop there
createEventDelegator('dragover', 'v-ondrop', (_element, _attr, event) => {
    if (dragged !== undefined) event.preventDefault();
});

createEventDelegator('drop', 'v-ondrop', (element, attr, event) => {
    event.preventDefault();
    const value = dragged;
    dragged = undefined;
    if (!value || value === element.id) return;
    handleError('ondrop', () =>
        evaluate(decodeHtml(attr), { element, event, value }),
    );
});

document.addEventListener('dragend', () => {
    dragged = undefined;
});
