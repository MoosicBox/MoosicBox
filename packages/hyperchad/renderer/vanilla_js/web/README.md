# MoosicBox HyperChad VanillaJS Web Library

A client-side JavaScript/TypeScript library that provides the browser runtime for HyperChad applications. This package contains the core client-side functionality that enables HyperChad's reactive UI system to work in web browsers.

## Overview

The HyperChad VanillaJS Web Library is the client-side counterpart to the HyperChad renderer system. It provides:

- **Event-driven DOM management** with custom event handling
- **HTMX-style routing** with declarative HTTP requests
- **Action system** for server communication
- **Server-sent events (SSE)** for real-time updates
- **Client-side navigation** with prefetching
- **Form handling** with automatic serialization
- **Canvas integration** for graphics rendering
- **Tauri integration** for desktop applications

## Features

### Core Event System

- Custom event handling with typed payloads
- DOM lifecycle management (load, swap, style updates)
- Element and attribute observers
- Message passing between components

### HTTP Integration

- HTMX-compatible request handling
- Declarative routing with `hx-*` attributes
- Automatic header management
- Fragment-based partial updates

### Action System

- Client-server action communication
- JavaScript evaluation in controlled contexts
- Style manipulation utilities
- Throttling and debouncing support

### Real-time Communication

- Server-sent events with automatic reconnection
- Stream ID management with localStorage
- Error handling and logging
- Cookie-based session management

### Navigation

- Client-side routing with history management
- Prefetching: hovering a link begins its request, which the click then uses
- Link handling that leaves new tabs, other targets and downloads to the browser
- Failed requests keep the page and raise an event

### Form Handling

- Automatic form serialization
- File upload support
- Validation integration
- Submit event handling

## Installation

```bash
npm install @hyperchad/vanilla-js
# or
pnpm add @hyperchad/vanilla-js
# or
yarn add @hyperchad/vanilla-js
```

## Usage

### Basic Setup

```typescript
import { on, onElement, onAttr } from '@hyperchad/vanilla-js';

// Listen for DOM load events
on('domLoad', ({ initial, navigation, elements }) => {
    console.log('DOM loaded', { initial, navigation });
    elements.forEach((element) => {
        // Process loaded elements
    });
});

// Handle element lifecycle
onElement(({ element }) => {
    console.log('Element processed:', element);
});

// Watch for specific attributes
onAttr('data-component', ({ element, attr }) => {
    console.log('Component attribute found:', attr);
});
```

### HTMX-Style Routing

```html
<!-- Declarative HTTP requests -->
<button hx-get="/api/data" hx-swap="innerHTML">Load Data</button>
<button hx-post="/api/submit" hx-trigger="click">Submit</button>
<div hx-get="/api/content" hx-trigger="load"></div>
```

```typescript
import { processRoute } from '@hyperchad/vanilla-js';

// Programmatic route processing
const button = document.querySelector('button');
processRoute(button, {
    headers: { Authorization: 'Bearer token' },
});
```

#### Routes that load by themselves

A `load` or `revealed` route with `hx-get` that fails is tried again: after 1
second, then after pauses that double up to 30 seconds, for as long as its
element is in the page with that route. It's tried at once when the browser is
back online or the page visible again. An answer resets the pause.

Each render that repeats such an element loads its route anew and aborts the
request under way, so an element that is rendered again faster than its route
can answer never gets an answer.

| Answer                                                 | What happens             |
| ------------------------------------------------------ | ------------------------ |
| Network error, `5xx`, 408, 425, 429                    | Tried again, not swapped |
| Not complete after 30 seconds                          | Tried again, not swapped |
| Another `4xx`, such as 401, 403, 404 or 410            | Final, swapped if HTML   |
| `204`, or another success that isn't HTML              | Final, nothing to swap   |
| Comes after its element has left, or got another route | Dropped                  |

A click, a form, a changed value, and any method other than GET are sent once.

While its route fails, an element has the attribute `data-hc-load-failed`, with
the value `retrying`, or `final` when it isn't tried again. Style it to tell the
user that the content may be old:

```css
[data-hc-load-failed]::before {
    content: "Not up to date";
}
```

### Open state of `<details>`

Once a `<details>` is in the page, the user decides whether it's open: a render
that repeats the server's earlier `open` leaves the element as it is. To change
it on purpose, render the other state than in the render before. An element that
a render adds takes the server's state.

Give each `<details>` an `id`, so that it's recognized when elements around it
come and go. Without one, a morph goes by its summary among its siblings, then
by its place, and the state isn't kept across pages, or at all without the
idiomorph plugin.

#### Close it after saving a form inside

The server rendered this one closed and the user opened it, so rendering it
closed again leaves it open. Put something in its `id` that changes with each
save, such as a revision: the saved one is then another element, which takes the
server's state.

```html
<div id="name">
    <details id="name-7">
        <summary>Name: Ada</summary>
        <form hx-post="/name" hx-target="#name">
            <input name="name" value="Ada" />
            <button type="submit">Save</button>
        </form>
    </details>
</div>
```

Once it's saved, the answer to `/name` closes it with the next revision:

```html
<div id="name">
    <details id="name-8">
        <summary>Name: Grace</summary>
        <!-- The form again -->
    </details>
</div>
```

If the input is refused, answer with `name-7` again and the error inside, and it
stays open. Other updates in between repeat the current revision too, so they
leave it as the user has it.

### Action System

```typescript
import { triggerAction, evaluate } from '@hyperchad/vanilla-js';

// Trigger server actions
triggerAction({
    action: 'updateUser',
    value: { name: 'John', email: 'john@example.com' },
});

// Evaluate JavaScript with context
const result = evaluate('element.textContent = value', {
    element: document.querySelector('#target'),
    value: 'Hello World',
});
```

### Server-Sent Events

```typescript
import { onMessage } from '@hyperchad/vanilla-js';

// Listen for specific message types
onMessage('notification', (data, id) => {
    console.log('Notification received:', data, id);
});

onMessage('update', (data) => {
    const payload = JSON.parse(data);
    // Handle real-time updates
});
```

A stream that fails or ends is opened again, however often that happens, with
pauses that grow up to 30 seconds. They start over once a connection brings a
message or lasts 5 seconds. A server can set the first pause with `retry:`, to
500 ms or more. Only a `204` or a `4xx` other than 408, 425 and 429 ends it for
good, and the shared-state stream only a `204`.

### Navigation

```typescript
import { navigate } from '@hyperchad/vanilla-js';

// Programmatic navigation
navigate('/dashboard');

// Links to other pages of the site (`href="/…"`) are handled automatically
```

```html
<a href="/page">Navigate to Page</a>
<!-- Left to the browser, and not prefetched -->
<a href="/login" target="_self">Load the page as a whole</a>
```

Hovering a link begins to load its page. A click within 10 seconds shows that
page rather than loading it again, unless something else was clicked, a form was
submitted, an action or a request other than a GET ended, or the server sent an
update meanwhile. A page that takes longer than 30 seconds counts as failed.
Only the newest navigation is shown, be it a click, a
form, `navigate()` or the back button.

The browser keeps middle clicks, clicks with Cmd, Ctrl, Shift or Alt, links with
a `target` or `download`, and those to another part of the same page. What isn't
HTML, such as a file, is handed to the browser too.

A link that the server redirects to another site, such as to log in, needs
`target="_self"`: only the browser can follow it there.

### Failed Requests

A request that fails keeps the page as it is and raises `v-request-failed` on
`window`. This holds for links, forms, `hx-*` routes that a user triggers, and
actions:

```typescript
window.addEventListener('v-request-failed', (event) => {
    // `status` is left out if no answer came
    const { url, method, status, error } = (event as CustomEvent).detail;
});
```

A template can show something with `fx-global-request-failed=fx { show("error") }`.

An error status with HTML of the app is shown instead: a page as a page, and a
part of one in the target of its route. HTML with a 502, 503 or 504 counts as a
failure, since it's mostly from a proxy, unless it's a page that loads the
HyperChad script. Elements that load by themselves (`hx-trigger="load"`) try
again instead.

### Form Handling

```html
<!-- Forms are automatically handled -->
<form hx-post="/api/submit">
    <input name="username" type="text" />
    <input name="password" type="password" />
    <button type="submit">Submit</button>
</form>
```

### Canvas Integration

```typescript
import { setupCanvas } from '@hyperchad/vanilla-js';

// Canvas elements are automatically processed
const canvas = document.querySelector('canvas[data-canvas]');
// Canvas functionality is set up automatically
```

### Tauri Integration

```typescript
import { setupTauriEvents } from '@hyperchad/vanilla-js';

// Tauri event handling for desktop applications
// Events are automatically bridged between Tauri and web contexts
```

## Event Types

### Core Events

```typescript
// DOM lifecycle events
on('domLoad', ({ initial, navigation, elements }) => {
    // Handle DOM load
});

on('swapDom', ({ html, url }) => {
    // Handle DOM replacement
});

on('swapHtml', ({ target, html, inner }) => {
    // Handle HTML swapping
});

on('swapStyle', ({ id, style }) => {
    // Handle style updates
});
```

### Custom Events

```typescript
// Element-specific handlers
onElement(({ element }) => {
    // Process any element
});

onAttr('custom-attr', ({ element, attr }) => {
    // Handle specific attributes
});

onAttrValue('data-type', 'modal', ({ element, attr }) => {
    // Handle specific attribute values
});
```

## API Reference

### Core Functions

- `on<T>(event: T, handler: Handler<T>)` - Register event handler
- `onElement(handler: ElementHandler)` - Register element handler
- `onAttr(attr: string, handler: AttrHandler)` - Register attribute handler
- `onAttrValue(attr: string, value: string, handler: AttrHandler)` - Register attribute value handler
- `onMessage(type: string, handler: MessageHandler)` - Register message handler
- `triggerHandlers<T>(event: T, payload: EventPayloads[T])` - Trigger event handlers
- `triggerMessage(type: string, data: string, id?: string)` - Trigger message handlers

### Routing Functions

- `processRoute(element: HTMLElement, options?: RequestInit)` - Process route for element
- `handleResponse(element: HTMLElement, text: string)` - Handle HTTP response

### Action Functions

- `triggerAction(action: { action: unknown; value?: unknown })` - Trigger server action
- `evaluate<T>(script: string, context: Record<string, unknown>)` - Evaluate JavaScript with context

### Navigation Functions

- `navigate(url: string)` - Navigate to URL

### Utility Functions

- `splitHtml(html: string)` - Split HTML and style content
- `processElement(element: HTMLElement)` - Process element and children
- `handleError<T>(type: string, func: () => T)` - Error handling wrapper

## Configuration

### TypeScript Configuration

The package includes a comprehensive TypeScript configuration:

```json
{
    "compilerOptions": {
        "target": "ESNext",
        "module": "ESNext",
        "moduleResolution": "node",
        "strict": true,
        "lib": ["ESNext.Array", "DOM", "ESNext", "DOM.iterable"]
    }
}
```

### Build Scripts

```json
{
    "scripts": {
        "build": "tsc",
        "typecheck": "tsc --noEmit",
        "lint": "eslint src",
        "lint:write": "eslint src --fix",
        "pretty": "prettier --check \"**/*.{js,ts,tsx}\"",
        "pretty:write": "prettier --write \"**/*.{js,ts,tsx}\"",
        "validate": "pnpm typecheck && pnpm lint && pnpm pretty"
    }
}
```

## Architecture

### Event-Driven Design

The library uses an event-driven architecture where:

1. **DOM events** trigger application logic
2. **HTTP responses** update the DOM declaratively
3. **Server actions** provide bidirectional communication
4. **SSE messages** enable real-time updates
5. **Navigation events** manage client-side routing

### Integration Points

- **HyperChad Renderer**: Provides the HTML/CSS that this library enhances
- **Server Components**: Communicates via HTTP and SSE
- **Tauri Desktop**: Bridges web and native functionality
- **Canvas Graphics**: Provides interactive graphics capabilities

### Performance Features

- **Prefetching** of hovered links
- **Throttling** for action evaluation
- **Efficient DOM updates** with targeted swapping

## Browser Compatibility

- **Modern Browsers**: Chrome 80+, Firefox 75+, Safari 13+, Edge 80+
- **ES Modules**: Native ES module support required
- **Fetch API**: Built-in fetch support required
- **EventSource**: Server-sent events support required

## Development

### Building

```bash
pnpm build
```

### Type Checking

```bash
pnpm typecheck
```

### Linting

```bash
pnpm lint
pnpm lint:write  # Auto-fix issues
```

### Code Formatting

```bash
pnpm pretty
pnpm pretty:write  # Auto-format code
```

### Full Validation

```bash
pnpm validate  # Run all checks
```

## Integration with HyperChad

This library is designed to work seamlessly with the HyperChad ecosystem:

1. **Server-side rendering** generates the initial HTML
2. **Client-side hydration** adds interactivity
3. **Partial updates** maintain state during navigation
4. **Real-time sync** keeps multiple clients in sync
5. **Action handling** provides server communication

## Contributing

This package is part of the MoosicBox project. See the main repository for contribution guidelines.

## License

Licensed under the ISC License. See the main MoosicBox repository for details.
