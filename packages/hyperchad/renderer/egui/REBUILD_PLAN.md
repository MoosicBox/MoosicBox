# HyperChad egui: completion plan

The goal is one proper native renderer for HyperChad: every MoosicBox native page
and flow works on egui, it looks like the HTML renderer, it never fails silently,
and a repeatable screenshot suite proves it in CI.

## Where things stand (2026-12-04, master `09437ed31`)

The October rebuild is in place. v1/v2 are gone. A single `EguiRenderer` handles
the shared calculator layout, geometry/clip/scroll projection, sticky and fixed
positioning, tables, native forms, images, canvas, async routing and resources.
Its tests pass: 236 unit, 11 feedback and 1 doctest. The native screenshot runs
recorded in October predate the egui 0.37 upgrade (`5b51ec1b2`), so they must be
re-run.

Since then the app-parity work added HyperChad primitives that egui either doesn't
implement or gets wrong. Audits on 2026-11-29 and 2026-12-04 found the gaps below.

## Decisions

* Box-model and scrollbar-gutter fixes go in the shared calculator
  (`transformer/src/layout/calc.rs`). FLTK changes too, and its tests are updated.
* The default font is **Inter**, bundled with real weights. A missing weight or
  family falls back instead of failing.
* Reference screenshots live in **Git LFS**. On the dev machine, `git-lfs` comes
  from `flake.nix`; CI installs it however it likes.
* App scenarios run against a **real `moosicbox_server` with a seeded SQLite
  library** and fixture audio.
* bmux already implements several of these primitives. Use it as the reference
  design where noted.

## Phase 0 — Feedback loop (everything else is verified through this)

- [x] `.#egui-visual-test` carries the Rust toolchain, `libX11`/`libXtst` (paths
      exported for the launcher) and `git-lfs`; the shells export the LFS filter.
- [x] `scripts/run-visual-suite` builds the binaries and runs every scenario in
      `scripts/scenarios/` (`--list`, patterns, `--bless`, `--skip-build`).
- [x] LFS reference screenshots in `scripts/baselines/` with a per-channel
      tolerance plus pixel budget and an environment manifest.
- [x] Headless layout snapshots of the real app views
      (`cargo test -p moosicbox_app_native_ui --test egui_layout`).
- [x] A real `moosicbox_server` seeded with 3 artists, 4 albums and 9 FLAC tones;
      23 scenarios cover every main page plus play, queue, search-as-you-type,
      Escape, hover reveal and drag seek. All pass.
- [x] HTML parity report (`scripts/html_parity.py`, report-only), measured in the
      app's own font and scrollbar gutter: 178 rectangles match within 4px, 71
      don't. The rest come from app state differing between the two runs and the
      browser's 13.33px form-control font.
- [ ] CI workflow `.github/workflows/egui-visual.yml` is written but has never
      run in Actions.
- [x] The October scenarios re-run and pass on egui 0.37.
- [x] The "interaction I/O worker disconnected" flake: the worker read a request
      the harness had just replaced (zero links) and failed; it now rereads it,
      and records the real cause of any later stop.

## Phase 1 — Broken interactions (MoosicBox flows)

- [x] Forms use their own `hx-post`/`hx-delete`/`hx-patch` and `hx-target`
      (`feedback.rs:734`, `forms.rs:541`). This breaks search, setup, settings,
      playlist creation and profile pick. Reference: `bmux/actions/forms.rs:559`.
- [x] A routed button inside a form must not also submit the form
      (`feedback.rs:705-729`).
- [x] `hx-trigger="change"`/`"input"` routes fire, honour `delay:` and include
      the control's value. This breaks search-as-you-type, filters, rename and
      select routes. Reference: `bmux/actions/forms.rs:284-296`.
- [x] `hx-trigger="load delay:Ns"` waits, and keeps polling when the response
      re-inserts the loader (`routing.rs:467-526`).
- [x] `fx-mouse-down` repeats while held with the live pointer position, so drag
      seek and volume work. Reference: `bmux/program.rs:3320`.
- [x] Global key events: `fx-global-key-down` and `fx-global-shortcut` (no
      modifiers, not while typing). This breaks Space, `/` and Escape.
- [x] Key names match the actions crate: Slash is `/`, letters are lowercase
      (`backend.rs:74-75`).
- [x] `get_event_value() == Key::X` compares equal: normalise Key to String in
      the shared handler (`actions/src/handler.rs`), with tests in vanilla-js.
- [x] `scroll_into_view` scrolls (egui `Host` override in `action_runtime.rs`).
- [x] External links and `navigate` to http/https open in the system browser.
      Reference: `app/native/src/renderer_bmux.rs:50-75`.
- [x] Diagnostics and `Log` actions are written to `log` and the buffer is
      bounded (`backend.rs:890`, `action_runtime.rs:244`).

- [x] `fx-context-menu` (secondary click, 500 ms touch long press) and `fx-drop`
      (drag past 8 pt with a preview, drop runs the target's actions with the
      dragged ID, Escape cancels).

Confirmed in native scenarios: drag seek, volume drag, Escape closing modals,
search-as-you-type, hover reveal, Space and `/`, track and album menus, queue
drag reorder, the signal path inspector, "Now playing" scrolling, and external
links reaching the system opener (stubbed in the launcher).
Submissions send the fields of enclosing parent forms, as vanilla-js does.

## Phase 2 — Resilience and fonts

- [x] A layout or font error no longer blanks the whole window
      (`backend.rs:1057-1083`). Report it and keep painting what works.
- [x] `text-align: justify` no longer panics (`calc.rs:2663`).
- [x] Bundle Inter with real weights, add a fallback, and make headings bold by
      default.

## Phase 3 — Visual parity with HTML

- [x] Borders are part of the box model (shared calculator, border-box like
      the HTML renderer's `* { box-sizing: border-box }`).
- [x] Scrollbars painted in a gutter the calculator reserves
      (`with_scrollbar_size(SCROLLBAR_GUTTER_WIDTH)`), draggable, keyboard
      scrolling; the previously ignored calculator tests now run.
- [x] Touch scrolling; a disabled track for `overflow: scroll` without overflow. Un-ignore `calc.rs:3021`/`3083` and the gap tests at
      `13858`/`13934`.
- [x] `text-overflow: ellipsis` inherited from a container.
- [x] Rounded clipping for images and content.
- [x] `cursor` honoured. The window background from `init` is applied.
- [x] Stacking of positioned elements (CSS Appendix E, no z-index).
- [x] Flex grow/shrink/basis; `text-align` with mixed inline content; `translate`
      (paint-only, its own stacking context).
- [x] Rounded clipping for text and native form widgets (glyphs clipped in place).
- [x] `ImageFit::Default` fills like `object-fit: unset`; images size from their
      natural aspect ratio (`Container::intrinsic_size`, fed back from decoding).
- [x] A malformed table degrades like the CSS table model instead of failing.
- [x] `user-select` (browser-style selection and copy), `overflow-wrap` (in
      measurement and paint), link `target`, `debug` outlines (egui-only).
- [x] Flex text items shrink to their longest word; `overflow-y: wrap` columns
      share cross space like flex lines; `text-align` no longer moves row items.
- [x] Wrapping rows resolve each line on its own (items shrink to their line and
      re-wrap their text) and share free height between lines (`align-content:
      normal`). Unsized grid items fill their column; `space-evenly` spreads
      what the gaps leave.
- [x] Single-choice selects are dropdowns with browser field chrome; the
      "Profile:" label shares its row; the sidebar header is spaced.
- [x] Play queue titles wrap inside their row instead of running past the panel.

## Phase 4 — Contract and performance

- [x] Responsive triggers applied before layout (shared with bmux through
      `hyperchad_transformer`). `render_canvas`/`emit_event` wait instead of
      dropping when the queue is full.
- [x] Back/forward history (mouse buttons, Alt+arrows); a newer navigation
      supersedes an older one; 30 s request timeout (`HttpRequestTimeout`); a
      shared CSS selector subset (`hyperchad_transformer::selector`). A bare
      identifier now means a tag, as in HTML and bmux.
- [x] Page titles: `View.title` (None keeps the current one) sets the egui window
      title, the HTML `<title>` and, for swapped responses, `document.title`
      through `X-HyperChad-Title`; bmux documents a no-op. The app titles its
      main pages ("Albums - MoosicBox").
- [x] Route handlers run on the App runtime. `build_egui(custom)` gets assets and
      action wiring. The `egui` module in the app crate is public.
- [x] Wheel/touch scroll rebuild only geometry; background-only hover styles
      repaint without layout. `projected_roots` copies nodes without subtrees.
- [x] `Document::apply_view` makes one staging copy; per-frame passes are cached
      by document revision and geometry identity. Views over 64 MiB or deeper
      than 128 elements are rejected.
- [x] Frame-time benchmark on a 2000-card album grid (`tests/feedback/perf.rs`,
      `--release -- --ignored`): idle 9 ms, wheel 42 ms, hover 42 ms, first
      frames 82 ms.
- [x] The newest navigation wins across App renders and renderer navigations
      (a shared `NavigationClock`; stale full pages are dropped, fragments still
      apply), in egui and bmux.
- [x] Scroll frames rerun only position-dependent node state (`place_node`):
      wheel ~29 ms, hover ~16 ms at 2000 cards.
- [ ] SSE pushes (`view`/`partial_view`) don't carry titles yet.
- [x] The calculator caches text measurements across passes and measures flex
      min-content only when a line shrinks: a full relayout of 2000 cards takes
      ~22 ms (was ~43 ms). The second pass for the root's scrollbar gutter stays.

## Phase 5 — Platforms

- [x] Wayland: the real app under a private headless sway (wlroots, pixman,
      no Xwayland) driven by a pywayland virtual pointer and keyboard
      (`scripts/native-wayland.py`). Seven `wayland-*` scenarios (clicks, Escape,
      drag onto, typing, right-click, wheel, hover drag) pass against the X11
      baselines; winit logs `window=Ok("Wayland")`.
- [x] Window resize scenario (`acceptance-resize`): responsive overrides and the
      scrollbar gutter follow the window.
- [x] macOS and Windows in the clippier matrix; the crate and the app
      cross-check clean for `x86_64-pc-windows-gnu` and `aarch64-apple-darwin`.
- [x] `.github/workflows/egui-visual.yml` passes `actionlint`; still never run.
- [ ] macOS run on real hardware: steps in `packages/app/native/README.md`
      ("Egui on macOS through Nix"), including a checklist only a Mac can verify.
- [x] IME: scenarios run under a real input method (private D-Bus, `ibus-daemon
      --xim`, the m17n `latn-post` engine; `scripts/native-ime.py`).
      `acceptance-ime`, `acceptance-ime-control` and `seeded-ime-search` cover
      preedit, commit, cancel, focus loss mid-composition, and shortcuts not
      firing while composing. Fixed: a composition left open by focus loss kept
      swallowing global keys.
- [ ] winit 0.30 on X11 drops XIM preedit updates after a mid-composition commit
      until the next preedit start (commits still arrive).
- [x] `switchy_fs` builds warning-free on Windows.
- [ ] `.#hyperchad-web`'s Playwright headless shell (1228) doesn't match the
      lockfile's (1194), and the shell's `LD_LIBRARY_PATH` crashes Chrome, so
      local browser tests need a wrapper. CI uses the runner's Chrome.

## Phase 6 — Cleanup

- [x] Remove or implement the dead features (`debug`, `glow`, `profiling`).
- [x] Remove stale "v2"/"replacement"/"not exported" comments, stale README
      claims and the workspace `Cargo.toml` comment.
- [x] HyperChad examples get an egui feature. Fill in the simulator egui stub.
      Delete the stray `scripts/__pycache__/`.

The simulator's egui feature was removed rather than filled in: every simulator
renderer is still a placeholder. The examples are compiled, not yet run natively.

## Done when

* Every MoosicBox native page and flow passes on egui against the seeded server,
  with stored reference screenshots, in CI.
* Element rectangles match the HTML renderer within tolerance on the parity set.
* No silent failures, blank frames or panics.
* Verified on X11, Wayland and macOS.

## Lanes

Work runs in parallel lanes, each in its own worktree, integrated by rebasing onto
`bcode/hyperchad-egui` as logical commits.

| Lane | Scope | Main files |
|---|---|---|
| Harness | Phase 0 | `flake.nix`, `scripts/`, `tests/`, `.gitattributes`, `.github/` |
| Interaction | Phase 1 | `events.rs`, `feedback.rs`, `routing.rs`, `widgets/forms.rs`, `action_runtime.rs`, `actions/src/handler.rs` |
| Layout | Phase 2 justify, Phase 3 shared calculator items | `transformer/src/layout/calc.rs`, FLTK tests |
| Paint and fonts | Phase 2 fonts and resilience, Phase 3 egui paint items | `text_layout.rs`, `widgets/text.rs`, `widgets/paint.rs`, `resources.rs`, `geometry.rs` |
| Contract/perf | Phase 4, then Phase 6 | `backend.rs`, `document.rs`, `runtime.rs`, `app/src/renderer.rs` |

## Validation commands

```sh
nix develop .#egui-visual-test --command cargo test -p hyperchad_renderer_egui --features feedback
cargo clippy -p hyperchad_renderer_egui --all-targets --features feedback -- -D warnings
cargo check -p moosicbox_app_native --no-default-features --features dev,egui-wgpu
```

Native scenarios: see `scripts/README.md`.
