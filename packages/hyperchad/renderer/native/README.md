# HyperChad Native Renderer Runtime

The toolkit-neutral runtime that native HyperChad renderers share.

## Overview

A native renderer keeps one document on its UI thread, projects geometry from
HyperChad's calculated layout, routes input through that geometry, runs actions,
and completes route and form requests. None of that depends on how pixels are
drawn, so it lives here. Each UI toolkit supplies only painting, platform input,
and text measurement:

- **egui** (`hyperchad_renderer_egui`) for desktop
- Android and iOS hosts, with their native toolkits, build on the same runtime

## Modules

- **`document`**: the UI-owned document, stable element identities and stamps
- **`runtime`**: the nonblocking, ordered command mailbox producers submit to
- **`geometry`**: border, padding and content boxes projected from the calculator
- **`events`**: ordered input routing, hover, drag and gesture handling
- **`action_runtime`**: shared-handler action execution and UI states
- **`routing`**: scoped route and form requests and their completions
- **`forms`**: captured form submissions and control value events
- **`session`**, **`wake`** (feature `app`): one app window for a platform host
- **`ffi`** (feature `ffi`): the C interface to a session, for toolkits that
  measure text with their own engine: the iOS toolkits and Flutter (on iOS and
  Android). An app's library exports it with `export_ffi_app!`

Coordinates are logical points in [`emath`](https://crates.io/crates/emath) types,
which carry no GUI toolkit. Toolkits convert their own input types (for example
egui's modifiers and pointer buttons) into the runtime's `Modifiers` and
`PointerButton`.

## Installation

```toml
[dependencies]
hyperchad_renderer_native = "0.1.0"
```
