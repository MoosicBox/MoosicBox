# HyperChad Native Renderer Protocol

The wire protocol between HyperChad's native runtime and a platform UI toolkit.

## Overview

The runtime lays out the document in Rust and describes the result as a tree of
nodes. A toolkit (Android Views, Compose, UIKit, SwiftUI, Flutter, egui, ...)
mirrors that tree with its own views and draws them; it never lays anything out.

- **Frames** (runtime to toolkit): ordered patches (`Insert`, `Remove`, `Move`,
  `Update`, `SetRect`, `SetScroll`, `SetBackground`, `SetTitle`, `Focus`) from one
  revision to the next, or a `reset` frame that rebuilds the tree from nothing.
- **Inputs** (toolkit to runtime): resizes, pointers, native scroll offsets, keys,
  text edits, toggles, selections, activations, focus, back and lifecycle.

Rectangles are logical points relative to the parent node's border box, before
scrolling. Scroll containers scroll natively and report their offsets, so flinging
never waits on the runtime.

## Encoding

`codec` encodes both directions compactly: a `HCNP` magic, a little-endian `u16`
version, a kind byte, then LEB128 varints, little-endian `f32`s, length-prefixed
UTF-8 strings and lists, one-byte option flags and enum tags in declaration
order. Decoders reject other versions, unknown tags and trailing bytes. Fields are
only ever added in a new version; nothing is reordered or repurposed.

## Reference scene

`scene::Scene` applies frames exactly as a toolkit must: atomically, only at the
frame's base revision, with whole subtrees removed and moved. Toolkits are tested
against it, and runtime tests use it as a headless toolkit.

## Installation

```toml
[dependencies]
hyperchad_renderer_native_protocol = "0.1.0"
```
