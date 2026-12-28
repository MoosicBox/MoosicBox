# egui visual and interaction suite

## One command

```sh
packages/hyperchad/renderer/egui/scripts/run-visual-suite
```

It enters `nix develop .#egui-visual-test` when it is not already inside it,
builds what the scenarios need (the app with `dev,egui-wgpu,x11,wayland`, the
`egui_acceptance` and `feedback` examples, and `moosicbox-server`, each with the
renderer's `feedback` feature), runs every scenario in `scenarios/` on its own
private Xvfb (Wayland scenarios: a private headless sway), compares every
capture with its reference screenshot and writes everything to
`target/egui-visual/<run>/`:

* `summary.md` / `summary.json`: one row per scenario with its status, the
  comparison of every capture and any tolerated diagnostics;
* `<scenario>/native/`: the launcher's artifacts (`interaction/capture-*.png`,
  `state.json`, per-phase evidence, `app.log`, `metadata.json`, ...);
* `<scenario>/compare/<capture>/`: `expected.png`, `actual.png` and `diff.png`
  (differing pixels in magenta over the dimmed baseline) when a capture differs;
* `seeded-template/`: the seeded server's library and databases.

The exit status is nonzero when a scenario that is expected to pass fails or a
capture differs from its baseline.

```sh
run-visual-suite --list                    # scenarios and their expected failures
run-visual-suite 'seeded-*' settings-disconnected   # a subset (shell patterns)
run-visual-suite --skip-build --run mine   # reuse binaries, name the run directory
run-visual-suite --bless                   # write/replace reference screenshots
run-visual-suite --skip-expected-failures
```

Statuses: `pass`, `fail`, `xfail` (marked expected to fail, and did), `xpass`
(marked expected to fail but ran to completion: remove the marker and bless),
`skipped` (needs another scenario's baseline first, or a Wayland scenario
without `sway`).

## Scenarios

Each `scenarios/<name>.json` is one registry entry:

```json
{
  "description": "...",
  "target": "app | acceptance | feedback",
  "mode": "interaction (default) | screenshot",
  "server": "seeded",
  "scale": 1.25,
  "fonts": "dejavu",
  "expect": "fail",
  "reason": "why it fails today",
  "tolerate_diagnostics": [{"message": "...", "reason": "..."}],
  "tolerance": {"channel": 2, "pixels": 0.0005},
  "ignore": [{"id": "download-task-1-file", "reason": "..."}],
  "ime": {"engine": "m17n:t:latn-post"},
  "plan": {"version": 1, "phases": [{"op": "capture", "name": "home"}]}
}
```

`capture` phases may be named; unnamed ones are `capture-01`, `capture-02`, ...
Screenshot-mode scenarios drive the feedback example's one-shot capture
(`required_ids`, `variant`, `expect_mismatch`, `baseline_from`).
`feedback-example-negative` is the comparator's negative self-test: the
alternate background must make the example's own comparator report a mismatch
against the `feedback-example` baseline.

`tolerate_diagnostics` names exact host diagnostic messages that are known and
declared with a reason. The host reports them as `tolerated_diagnostics`
instead of `diagnostics` (via `HYPERCHAD_EGUI_INTERACTION_TOLERATE`), so they
don't block settling; every one that occurs is listed in the summary. Any other
diagnostic still fails the scenario.

`ignore` names elements (by id) whose pixels a comparison leaves out, each
with a reason: what differs from machine to machine and run to run whatever
the app does, like a server's absolute path to a downloaded file. Each
capture's rectangles come from its own recorded state (`reply-NNNN.json`
beside `capture-NNNN.png`); an element that isn't there, or isn't visible,
leaves nothing out. The summary lists what each comparison left out
(`ignored`).

`"display": "wayland"` runs a scenario through `native-wayland.py` on a private
headless sway instead of Xvfb (see "Wayland" below). `"same_as":
"<scenario>"` repeats another scenario: it takes that scenario's target, server,
scale, fonts, tolerances and plan, and is compared with *its* baselines, so
`wayland-seeded-home` proves the Wayland frame is identical to the X11 one.
`--bless` never writes baselines for a `same_as` scenario. Wayland scenarios
run at scale 1 with the renderer's own fonts.

## Wayland (headless sway, virtual pointer and keyboard)

`wayland-seeded-home`, `wayland-seeded-escape-closes-modals` (clicks, Escape),
`wayland-seeded-queue-reorder` (a drag onto another row),
`wayland-seeded-search-as-you-type` (typed text), `wayland-seeded-track-menu`
(a right click), `wayland-seeded-now-playing-scroll` (wheel ticks) and
`wayland-seeded-volume-drag` (hover reveal, a drag) run their X11 scenario's
plan on Wayland and compare every capture with that scenario's X11 baseline.

`native-wayland.py` starts `sway` from `sway-unwrapped` (the wrapped package
would start a D-Bus session and fork) with `WLR_BACKENDS=headless
WLR_RENDERER=pixman`, one 1000x600 output at scale 1, no bar, borders or
Xwayland, so the app's one window is tiled over the whole output. The pointer
starts in the output's bottom right corner, so that nothing is hovered before a
plan moves it, as on Xvfb, where it starts outside the window. Its sockets
live in a short private runtime directory (a Unix socket path is limited to
108 bytes, which the artifact directory can exceed). The app runs with
`WAYLAND_DISPLAY` set and no `DISPLAY`.

Input goes through the `zwlr_virtual_pointer_v1` and `zwp_virtual_keyboard_v1`
protocols that sway offers. A small pywayland client, generated at launch
from the protocol XML in `$HYPERCHAD_EGUI_WLR_PROTOCOLS` (wlroots' own copies;
the `wlr-protocols` package lacks the virtual keyboard), creates one virtual
pointer and one virtual keyboard on sway's seat. The keyboard's keymap is `us`
(`evdev`/`pc105`), compiled by libxkbcommon (`$HYPERCHAD_EGUI_XKBCOMMON_LIBRARY`),
the same keymap Xvfb uses; the client tracks the modifier state its own key
events imply and sends it, as the protocol requires. Plans, selectors, the
seeded-mode vocabulary and the disconnected-mode refusals are the X11
launcher's own: both launchers turn a phase into the same device-neutral steps
(`input_actions` in `native-screenshot.py`: move, button, wheel tick, key,
character, pause) and only the last step differs (XTEST or the virtual
devices). Pointer motion is absolute, at the same whole pixel XTEST would use;
a wheel tick is one discrete step, which winit reports as one line (24 px in
the renderer), as a real mouse wheel does. An XTEST tick scrolls twice as far:
winit's X11 backend reports a non-emulated button 4/5 as a line on both press
and release (a real wheel's button events are emulated and ignored). A plan
that needs a container at its end therefore scrolls enough ticks for the
Wayland distance and lets X11 stop at the limit (`seeded-now-playing-scroll`
uses 20). `resize` changes the output's mode, which the one tiled window
follows.

Sway's IPC stands in for `_NET_WM_PID`: before every phase the tree must hold
exactly one view, owned by the launched PID, an `xdg_shell` (native Wayland)
surface, focused, and exactly the client size the app reports. The run also
fails unless `app.log` shows `HyperChad native platform window=Ok("Wayland")`
and an llvmpipe adapter (the renderer's `feedback` feature logs both at
startup); `metadata.json` records them under `platform`. Artifacts add
`sway.log` and, when `eglinfo` is available, `graphics.txt`. Seeded scenarios
get the X11 launcher's paced audio sink and URL-opener stubs.

## Input method (ibus over XIM)

`"ime": {"engine": "<ibus engine>"}` runs an X11 interaction scenario through
`native-ime.py`, which wraps the X11 launcher (through its `prepare` hook) and,
on the launcher's private Xvfb before the app starts:

* starts a private D-Bus session (`dbus-daemon --nofork` with a generated config
  that only listens in a short private directory, as a Unix socket path is
  limited to 108 bytes);
* starts `ibus-daemon --xim` on it with no panel, config or emoji processes,
  its own bus address in the same directory and in-memory GSettings;
* selects the engine and reads it back (`ibus engine NAME` exits 1 even when it
  succeeds, so only the read-back counts);
* waits until ibus's XIM bridge is listed in the display's `XIM_SERVERS`, then
  launches the app with `XMODIFIERS=@im=ibus` (winit's X11 IME is XIM only).

The plan's `text` phases type physical keys through XTEST and the engine
composes them; assertions read the field's value, which includes the preedit
while composing. ibus handles keys asynchronously, and at XTEST speed commits
arrive late, out of order or not at all, so the IME launcher types one key at a
time and waits after each key (and after `key` phases): 0.2 s, then until the app
is at rest, however long a slow machine takes.
`ime.log`/`dbus.log` are kept with the artifacts and `metadata.json` records
the engine under `ime`. The `egui-visual-test` shell carries `dbus`, `ibus` and
the m17n engines (`HYPERCHAD_EGUI_IBUS_COMPONENT_PATH`,
`HYPERCHAD_EGUI_IBUS_SCHEMAS`); without `ibus-daemon` the scenarios are skipped.

The scenarios use m17n's `latn-post` (`m17n:t:latn-post`): a letter starts a
composition and a following accent key composes it (`a` `'` gives `á`, `a` `/`
gives `å`), so the keys are plain ASCII.

* `acceptance-ime`: the fixture's `egui_acceptance ime` page. The preedit shows
  in the field and its commit replaces it; `/` and BackSpace consumed while
  composing reach neither the field nor a global `key-down`/`shortcut`
  listener; a field that loses focus mid-composition keeps the composed text
  once; Escape, which the engine passes on, still reaches global listeners.
* `acceptance-ime-control`: the same keys without an input method type `a/`
  and the `/` reaches the global `key-down` listener, so the markers work.
* `seeded-ime-search`: with playback paused, composing `É` into the search
  field runs search-as-you-type with the preedit (as browsers fire `input`
  during composition), `/` and BackSpace while composing don't reselect the
  field, and `Équator ` (Space commits the composition) finds the Equator track
  while playback stays paused.

Known limitation (winit 0.30, X11): after a commit in the middle of a
composition (each letter commits the previous one in `latn-post`), ibus keeps
composing without a new preedit start, and winit drops those preedit updates
until the next start. The field then doesn't show that preedit, though the
commits arrive intact, so plans assert values only where the preedit is
visible: at the start of a composition and after its commit.

## Reference screenshots (Git LFS)

`baselines/<scenario>/<capture>.png` are stored in Git LFS (`.gitattributes`
covers that directory and the screenshots specs record under `spec/`). No
setup is needed: the default, egui and `egui-visual-test` shells in
`flake.nix` carry `git-lfs` and export the LFS filter (`filter.lfs.*`)
through `GIT_CONFIG_*` variables. Outside those shells git has no filter
and leaves the files as LFS pointers, so add, commit and check out baselines
from inside one. Don't run `git lfs install`: it writes to the
repository config and, when `core.hooksPath` is shared, to every repository's
hooks. To upload new baselines, push from a shell whose `pre-push` hook runs
`git lfs pre-push` (any shell that has `git-lfs`, if your hooks are set up for
it), or run `git lfs push origin <branch>` from inside a Nix shell.

A capture matches when the size is equal and at most the pixel
budget of pixels differ by more than the per-channel tolerance (defaults: 2 and
0.05% of the image, per scenario `tolerance` overrides; a budget of 1 or more
is an absolute pixel count). On the pinned software renderer captures are
normally bit-identical.

`--bless` replaces the baselines of every scenario that ran to completion and
records `baselines/manifest.json`: Mesa and the GL renderer string, the font
package, egui/eframe/wgpu versions, rustc, and per scenario its scale and each
capture's size and SHA-256. The summary flags environment drift from that
manifest. Review the new PNGs before committing them.

## Seeded server

App scenarios with `"server": "seeded"` run against a real `moosicbox-server`
(`seeded_server.py`) with a temporary HOME, so its config and library SQLite
databases are fresh. The library is generated deterministically: three
artists, four albums and nine ~30 s FLAC sine tones with Vorbis comments and a
PNG cover per album. It is scanned album by album through the server's own
`/scan/run-scan-path`, so album and artist IDs are fixed (`EXPECTED_*_IDS`).
The suite seeds once per run and gives each scenario its own copy of the server
on a random loopback port. Run one by hand with
`python3 seeded_server.py --server target/debug/moosicbox-server --root /tmp/x`.

Its YouTube is a stand-in (`fake_youtube.py`): the server's
`YOUTUBE_INNERTUBE_URL` points at a local server answering InnerTube with the
captured fixtures of `packages/youtube/tests/fixtures/innertube/` (a search
for "blender" finds the Blender open movies, any other search nothing; any
`UC…` channel is the Blender channel under its own id, with its tabs, sorts,
about and search; any `VL…` playlist its playlist), every
thumbnail rewritten to the stand-in's own image hosts (`/img/<host>/...`, a PNG
made from its URL; `YOUTUBE_THUMBNAIL_URL` points there too), and a stand-in `yt-dlp` first
on the server's `PATH` reports version 2026.11.23 with a Deno runtime. Each
video's player is the captured one under that video's id and with the title
the captured lists give it, and the stand-in `yt-dlp` extracts every video as
one Opus-in-WebM stream the stand-in serves with byte ranges
(`GET /media/<id>.webm`, `media/video_stream.webm`: a quiet 330 Hz tone, 2:30
long like the captured player, made with `ffmpeg -f lavfi -i
"sine=frequency=330:sample_rate=48000:duration=150" -af volume=0.3 -ac 1 -c:a
libopus -b:a 8k`), so videos play, seek to a chapter and download, except
"Sprite Fright" (`UNAVAILABLE_VIDEO`, the second video found for "blender"),
which it answers as YouTube answers a video that's gone. The account menu answers signed in as the fixtures'
account to a jar whose `SAPISID` is `signed-in` and signed out to any other,
and the phone sign-in's OAuth endpoints (`YOUTUBE_OAUTH_URL`) hand out the
code `MBX-QRS-TUVW` and wait forever. The server's HOME has a signed-in
Firefox profile ("default"), a signed-out one ("work") and an unreadable
Chromium, whose cookies the stand-in `yt-dlp` exports. A scenario's
`"youtube_sign_in": "revoked-cookies"` signs the server in with cookies the
account menu answers signed out, so the sign-in needs a reconnect from the
start. The `seeded-youtube-*` scenarios screenshot YouTube's search, a
channel (its home, its Videos tab in each order, its Shorts, Live, Podcasts
and Playlists tabs, a search of it and its About), a playlist, a video's
page (its header and actions, its description collapsed and expanded, its
chapters and its related videos), a chapter playing (the player bar, the
queue and now playing with the video's artwork and chapter), downloads (each
row's button, the toast, a video that's gone failing with Retry, one
downloading to its check mark, the Downloads page, the page's Downloaded
button, Library → Videos → Downloaded, and Download all in a channel's tab
asking to confirm), and the settings section's sign-in states: signed out
(and the Advanced disclosure), waiting for the phone, detected browsers,
signed in, and needing a reconnect (the sidebar's banner and the page it
leads to). The server is built with the encoders, as `cargo server` builds
it: playing from a position (a chapter) is the server transcoding from
there.

Only the server fetches those images: the app gets every image resized from
the server's `/files/videos|channels|video-playlists/...`, as it does from
real YouTube. A seeded scenario fails when any recorded state has an image
whose source is the stand-in YouTube (`direct_images` in the summary), and
`youtube_images` counts the images the server fetched from it.

The launcher's `--connection http://127.0.0.1:<port>` writes that connection
into the isolated config root exactly as the app persists it
(`app/profiles/master/persistence.db`), routes ALSA's default device to a
FIFO that a thread drains in real time (ALSA's null device would let a 30 s
track finish in a few seconds), so playback keeps time but never reaches the
host's speakers, and lifts the
disconnected-mode refusals (Save/New/Connect/Select/Play, navigation outside
`/` and `/settings`) for that run.

## Headless layout snapshots

```sh
cargo test -p moosicbox_app_native_ui --test egui_layout
EGUI_LAYOUT_BLESS=1 cargo test -p moosicbox_app_native_ui --test egui_layout
```

Home, the albums grid, an album, artists, an artist, the open search modal,
settings, the open play queue and downloads are built from the real templates
with fixture data (`tests/fixtures/library.json`, captured from the seeded
server), laid out and painted by the production egui frame headlessly, and
their semantic trees with rounded rectangles are compared with
`tests/snapshots/egui_layout/*.txt`. No display, server or GPU is needed.

## HTML parity (report only)

```sh
nix develop .#hyperchad-web --command python3 -B \
  packages/hyperchad/renderer/egui/scripts/html_parity.py --egui-run target/egui-visual/<run>
```

Builds the app with the vanilla-js HTML renderer (in `target/egui-visual-html`,
with its port baked in at compile time), serves it against a copy of that run's
seeded server, measures the pages in `parity.json` in headless Chromium
(`html_parity.mjs`, Playwright from `vanilla_js/web`) and compares element
rectangles by id, and by anchor href where it is unique, with the `state.json`
the matching egui scenario captured. The HTML app leaves the font to the
browser (16px serif), so the run gives each page the egui app's font and root
size (`font` in `parity.json`: bundled Inter at 14px) to keep the rectangles
comparable. `<run>/parity/parity.md` lists the
per-page counts and the worst mismatches; it never fails the build.

## Contract tests and CI

```sh
nix develop .#egui-visual-test --command python3 -B -m unittest discover \
  -s packages/hyperchad/renderer/egui/scripts -p 'test_*.py' -v
black --check packages/hyperchad/renderer/egui/scripts/*.py
```

`.github/workflows/egui-visual.yml` runs the renderer unit and feedback tests,
the layout snapshots and these contract tests on every relevant change, and the
native suite under Nix with the screenshots and evidence uploaded as an
artifact.

---

The rest of this file is the launcher's contract (`native-screenshot.py`), which
the suite drives.

# Isolated native screenshot

Enter `nix develop .#egui-visual-test`, then run:

```sh
python3 packages/hyperchad/renderer/egui/scripts/native-screenshot.py \
  --kind hyperchad --executable /absolute/path/to/built-hyperchad-example \
  --required-id feedback-submit --required-id feedback-name \
  --required-id feedback-enabled --required-id feedback-next \
  --artifacts /tmp/hyperchad-native-proof

python3 packages/hyperchad/renderer/egui/scripts/native-screenshot.py \
  --kind moosicbox --executable /absolute/path/to/built-moosicbox-app-native \
  --required-id root --artifacts /tmp/moosicbox-native-proof
```

Executables must already be built with the production egui screenshot seam.
This script does not build, substitute a demonstration renderer, or attach to an
existing desktop. `--kind` labels caller intent; it does not authenticate the
executable as that product. Inspect the PNG and app log before accepting proof.
The two captures are separate acceptance requirements.

The feedback example's comparator is enabled with `--feedback-example`; this
never adds legacy capture aliases. Only the agreed production screenshot/ready
names are forwarded. Use `--variant alternate` for a genuine same-scale fixture
variation (rather than editing captured pixels).
Repeat `--required-id` for visible semantic IDs, for example `feedback-submit`,
`feedback-name`, `feedback-enabled`, `feedback-next`. The app's existing `root`
ID encloses its fresh no-connection home page; its presence alone does not prove
interaction correctness or connection state. `ready` is a geometry/assets marker,
not semantic application readiness. Capture success requires this marker and no
`screenshot.error.txt`; failure artifacts are retained and included in metadata.
Pass `--feedback-example --baseline /absolute/path/to/prior-native.png` to invoke
the example's strict comparison and retain actual/expected/diff artifacts.
A mismatch normally returns nonzero even though a native PNG was captured.
For an intentional negative check, add `--expect-mismatch --variant alternate`
against a prior unmodified fixture capture: the launcher requires a nonzero application exit,
explicit comparator mismatch, and readable expected/actual/diff PNGs. It verifies
the expected pixels against the baseline and checks the baseline hash is unchanged.
The launcher rejects baseline paths inside its fresh artifacts and never creates,
updates, or automatically blesses a baseline. This variation changes actual native
fixture background at unchanged scale/dimensions; it does not edit image pixels. The baseline must come from a real
captured frame, not manufactured pixels.

## Launcher contract validation

```sh
nix develop .#egui-visual-test --command python3 -B -m unittest discover \
  -s packages/hyperchad/renderer/egui/scripts -p 'test_*.py' -v
black --check packages/hyperchad/renderer/egui/scripts/*.py
```

These checks cover invalid arguments without side effects, repeatable semantic
IDs/variant parsing, invalid/tiny/uniform image rejection, hash preservation and
owned process cleanup. Generated pixels in these unit checks are **not** native
renderer acceptance or a baseline. Native acceptance still requires inspected
actual rendered frames and deliberate matching/mismatching comparisons.

## Opt-in bounded interaction consumer (v1)

The Rust producer must implement the agreed interaction protocol; a one-shot-only
binary fails closed rather than receiving guessed input. This mode does not use
READY as evidence and never supplies screenshot/baseline aliases.

```sh
python3 -B packages/hyperchad/renderer/egui/scripts/native-screenshot.py \
  --kind moosicbox --executable /absolute/frozen/moosicbox-app-native \
  --artifacts /tmp/fresh-interaction \
  --interaction-plan /absolute/reviewed-plan.json -- serve
```

`--x11-library`/`--xtst-library` default to `$HYPERCHAD_EGUI_X11_LIBRARY` and
`$HYPERCHAD_EGUI_XTST_LIBRARY`, which the egui-visual-test shell exports; there
is no other discovery or install fallback.
The launcher checks XTEST, host nonce/PID/window identity and native client size,
then targets only the newly owned private display/window. Input uses XTEST physical
pointer/buttons/keycodes, not XSendEvent or host semantic mutations. X focus is
verified. Printable ASCII text uses the actual X keymap (unsupported levels fail).
No Return/submit key is supported. Save/New/Connect/Select/Play clicks and navigation
outside `/` and `/settings` are refused, except in seeded mode (`--connection`).
Plans remain trusted, reviewed task input:
these guards are not a general policy engine or application/network sandbox.

Plan shape (max 32 phases; this example edits without submitting):

```json
{"version":1,"phases":[
  {"op":"capture"},
  {"op":"click","selector":{"href":"/settings"}},
  {"op":"assert","expect":{"route":"/settings"}},
  {"op":"click","selector":{"tag":"input","name":"name"}},
  {"op":"assert","expect":{"selector":{"tag":"input","name":"name"},"focused":true}},
  {"op":"key","key":"Ctrl+A"},
  {"op":"text","text":"temporary-unsaved"},
  {"op":"assert","expect":{"selector":{"tag":"input","name":"name"},"value":"temporary-unsaved"}},
  {"op":"capture"}
]}
```

Other operations: `key` (Tab, Shift+Tab, Ctrl+A, BackSpace, Escape, Left, Right;
seeded mode adds Return, Space, Slash, Up, Down), `wheel` with semantic
`selector` and signed nonzero `ticks` (max 20), `hover` (pointer only), `click`
with an optional fractional `at` point and `"button": "right"` (a right click),
and in seeded mode `drag` (press at `from`, move in `steps` to `to`, rest there
until the app painted two more frames or has none to paint, release;
fractions of the target's rectangle, or of the `onto` selector's to drag one
element onto another).
`capture` takes an optional unique `name`. Assertions support `route` (the path,
without the query string), node `visible`, `focused`, `value`, `text_matches`
(full-match regex on the node text), `scroll_y_min`, `scroll_max_y_min` and
`rect` (inclusive `[min, max]` physical-pixel bounds for any of `x`, `y`,
`width`, `height` of the node's clipped rectangle), and wait (up to the phase
deadline) while their selector does not resolve yet. `opened` asserts that the
app asked the system to open that external URL: every launch puts stubs of the
openers the `open` crate tries (`xdg-open`, `gio`, ...) first on `PATH`, which
record the URL in `state/opened-urls.txt`, so no browser ever starts.
`{"op":"resize","logical_client":[700,400]}` resizes the window with
`XResizeWindow` (there is no window manager on the private display, so the
client's own window takes the new size, as a user resize would), waits for a
settled frame at that size times `--scale`, and records the before/after client
size; `acceptance-resize` uses it to cross the fixture's `narrow` responsive
breakpoint and to make the root overflow and reserve its scrollbar gutter.
Selectors use exact id/tag/name/href/src/text/parent matches (`src` is an
image's source), plus `id_prefix` (the start of an id that ends in what differs
from run to run, such as a queued track's database id), `inside` (a
descendant of one unique node), `containing` (an ancestor of one) and `nth`
(the n-th visible match in reading order, negative from the end), and must
resolve uniquely, including hidden nodes. Missing/ambiguous selectors fail;
input requires a visible/enabled clipped rectangle. Hidden rectangles may be null.
No-overflow wheel input fails instead of claiming sticky coverage. Sticky-header
proof additionally requires comparing captured header/content geometry and actual
scroll offsets; a wheel event alone is not that assertion. Close/reopen/reset
scenarios need explicit assertions and screenshots, not implicit success.

Wire protocol: env `HYPERCHAD_EGUI_INTERACTION_DIR` and
`HYPERCHAD_EGUI_INTERACTION_NONCE` select fresh `interaction/` under artifacts.
Host atomically publishes `state.json` containing version=1, nonce, pid, window_id,
revision, canvas_revision, frame, route, ready, diagnostics,
tolerated_diagnostics, pending routes/resources, client_pixels,
focused_key and nodes. Each node has parent, id/tag/name/href/src/text, visible/enabled,
rect_pixels, value, scroll_pixels and scroll_max_pixels. Secret/password/file values
must be null/redacted at the producer; consumer never requires those values.
Node keys are generation-qualified; rects are clipped client-relative physical pixels.

Consumer atomically replaces `request.json` with
`{version,nonce,seq,op,after_frame,expected_revision}`. Sequence starts at 1 and
strictly increases. `capture` requires a later settled frame in the same revision;
producer publishes `capture-0001.png` **before** `reply-0001.json` containing
`{version,nonce,seq,status,error,state}`. State is from the exact captured frame.
Errors/stale revisions are explicit; no silent rebase or arbitrary output path.
`canvas_revision` counts how often the pixels of a shown canvas changed, which
`revision` leaves out (drawing the same again is no change).
Before requesting a capture the consumer waits until the revision has held for
0.3 s, and the canvases, once anything is drawn on one, for 1 s, so an app that
pushes updates is captured at rest. When the app still changes before the host
gets to a `capture` or `finish`, the host refuses it as stale and the consumer
asks again for the new state, for up to ten seconds. The files of a capture are
then renamed to its number in the plan.
`finish` uses the same envelope/reply and acknowledges before orderly exit.
Producer must ignore already-consumed requests and repaint/poll while waiting.
Limits: 1 MiB regular non-symlink JSON, 4096 nodes, 64 MiB PNG, ten seconds per
phase since the app last made progress with its pending routes and resources,
bounded by the overall 1..300-second deadline. Duplicate keys/NaN, regressed
frames/revisions, missing semantics, diagnostic states, stale replies and incorrect
capture dimensions fail closed. Per-phase evidence is retained in fixed
`phase-0001.json` files with before/after states; failed evidence is not acceptance.

Producer integration and actual native interaction execution remain required;
mock wire tests prove only the consumer contract. Production-template modal
fixtures with synthetic overflowing data must be labeled fixtures, not real
connected-App acceptance. No test silently creates a backend/server connection.

## Production-template fixture consumer extensions

The `production-template*` scenarios are **synthetic local fixture coverage, not
connected MoosicBox acceptance**. The full plan (`production-template-outside-close`)
has 29 phases/eight captures and uses the actual native example/modal template;
`production-template` and `production-template-125` stop after the reopen capture.

Narrow font options (both weights required, only interaction mode):

```sh
--font-regular /nix/store/0lhf2h2fnjqvpzmk92s5axr2ybvs981s-dejavu-fonts-2.37/share/fonts/truetype/DejaVuSans.ttf \
--font-regular-sha256 58568c88a01b80dfc056daca3eeafd434a0380df1a48dda53f0de0d716109bbd \
--font-bold /nix/store/0lhf2h2fnjqvpzmk92s5axr2ybvs981s-dejavu-fonts-2.37/share/fonts/truetype/DejaVuSans-Bold.ttf \
--font-bold-sha256 7c7aef63328a765586cda41bf9d2c227ff1ad82816326dae4d7fe2fd1b7f613a
```

Hashes are checked before artifact creation/launch. Paths and hashes are recorded
in `metadata.json.fixture_fonts`; only `HYPERCHAD_ACCEPTANCE_FONT_REGULAR` and
`HYPERCHAD_ACCEPTANCE_FONT_BOLD` are exported. No arbitrary environment forwarding,
font search/download or dependency install. Weight 300 remains the fixture's bundled
Ubuntu Light; OS/2 weight provenance of the supplied 400/700 files is separate from
visual proof of their actual rendering.

New plan-only operations, unchanged v1 producer wire protocol:

* `{"op":"scale","logical_client":[1000,700]}` checks actual physical client
  dimensions against requested `--scale` (one-pixel rounding tolerance), recording
  independent effective X/Y ratios. Run scale 1 and 1.25 separately on new private
  displays and artifact directories. Host/native geometry and screenshot dimensions
  must still agree. This proves client-size ratio, not every internal font metric.
* Structural selectors `{"scroll_ancestor":{"id":"modal-first-row"}}` and
  `{"button_within":{"id":"acceptance-modal"}}` resolve exactly once from
  the current generation-qualified tree. A unique ancestor must actually have
  positive vertical overflow. No fallback IDs/paint-order indices or fixed points.
* `{"op":"sticky","before":5,"after":6,"header":{"id":"modal-heading"},
  "content":{"id":"modal-first-row"}}` compares exact prior capture states.
  The same-generation header stays visible/stationary within one physical pixel;
  actual ancestor offset increases by more than one pixel; content moves upward or
  becomes clipped. Zero overflow, stale identities/native dimensions, unchanged
  content and moved header all reject. Evidence records actual scroll delta.
* `{"op":"outside","selector":{"id":"acceptance-modal"},
  "content":{"id":"modal-first-row"}}` chooses the center of a positive free
  strip inside the current overlay and outside its actual scroll panel. Containment
  is verified before XTEST click; no available outside area fails. Template-button
  close and outside close are each followed by hidden-state assertions; reopen is
  separately asserted/captured. The selector never mutates host semantics.
* `{"op":"pixels","before":2,"after":4,"selector":{"id":"acceptance-canvas"},
  "equal":true}` decodes both fixed numbered captures to RGBA and compares only
  the same-generation canvas's clipped physical rectangle, inward-rounded to whole
  pixels. Bounds/geometry/frame/native identity must agree. Draw equals replay,
  clear differs from draw, initial equals clear. Control focus/hover is outside the
  crop. Evidence records crop and RGBA hashes. This is a comparison of immutable
  run captures, **not** a baseline update/approval. Wrong equality assertions fail;
  tests also deliberately perturb an inside pixel to verify rejection while an
  outside focus-like pixel does not affect the comparison.

Wheel completion now requires the selected same-generation scroll target to move
in the requested direction by more than one physical pixel, followed by **two
 distinct settled frames** with identical revision/window/client/tree state. Re-reading
one frame does not count; readiness loss or changed offset restarts the two-frame
check. The fixture wheel declares `"settle_frames":2`; no effect, saturation,
identity change or deadline exhaustion fails closed. Capture rejection remains
terminal: there is no stale-request retry/rebase. This prevents a later but still
pre-wheel ready snapshot from authorizing capture (C22's frames 61→62 had offset 0,
while frame 63 first exposed offset 192 at a new revision).

The fixture label, modal header/content geometry, font glyphs/weights, canvas draw,
clear, replay and close/reopen images still require real visual review. Passing
mock unit contracts never substitutes for native captures. Pending async producer
work must satisfy the existing readiness gates; the consumer does not sleep-and-
assume success or weaken diagnostics to make fixture comparisons pass.

## Production contract

* `HYPERCHAD_EGUI_SCREENSHOT` is the absolute destination PNG.
* `HYPERCHAD_EGUI_SCREENSHOT_EXIT=1` requests clean exit after successful capture.
* Request `egui::ViewportCommand::Screenshot` only after production routed
  content/layout has been painted. Handle `egui::Event::Screenshot` on a later
  update, save the returned pixels (prefer atomic publication), and surface errors.
* A window existing or a fixed number of blank frames is not content readiness.
  The launcher rejects missing, invalid, tiny and uniform PNGs, but cannot prove
  semantic readiness from pixels alone.
* Adjacent `screenshot.json` is recommended for renderer/backend, content-ready
  generation, painted frame count, dimensions and scale. It complements, rather
  than replaces, the launcher's `metadata.json`, GL probe and executable hash.
* The hidden eframe `__screenshot`/`EFRAME_SCREENSHOT_TO` facility is not used:
  eframe 0.33.3 only implements it for Glow, not WGPU.

## Isolation and artifacts

Each invocation refuses an existing artifact directory and creates a fresh
HOME, XDG config/data/state/cache/runtime/temp and `MOOSICBOX_CONFIG_DIR`. The app
must honor that config-root override before logging/state initialization.
Inherited app credentials, DISPLAY, Wayland, D-Bus and audio endpoints are not
forwarded. Arguments are explicit and must not point at real persisted state.
The application runs from its fresh state directory, not the source tree.

Xvfb uses a randomly selected high display, an authentication cookie, disabled
TCP, and its readiness pipe; an occupied display fails closed. Neither `:0` nor
`wayland-1` is used. Mesa must identify as llvmpipe. Fontconfig lists only the
shell's pinned DejaVu fonts. egui does not use fontconfig: text renders with the
renderer's embedded faces (Inter 300–700 by default, Hack for monospace) unless the
app installs its own registry, so DejaVu does not change what is rendered.
The display and application have separate process groups; success, failure,
timeout, SIGINT and SIGTERM clean up owned groups. State/logs remain for audit.

This is configuration/display isolation, **not an OS filesystem/network sandbox**.
Explicit executable/arguments remain trusted. Do not use bundled-server or
discovery-enabled builds without auditing their network/port/audio side effects;
HOME/XDG isolation does not block those. A persisted production connection must
never be copied into the test root.

Artifacts: `screenshot.png` on success, `app.log`, `xvfb.log`, `x11.txt`,
`graphics.txt`, `fonts.txt`, `metadata.json`, and `state/`. Overall capture deadline
is 45 seconds by default (`--timeout 1..300`); setup subprocesses have individual
5-second limits and process termination has bounded grace periods. Exit code is
nonzero on failed capture. A generated PNG alone is not product acceptance.

Wayland coverage is the separate `native-wayland.py` (see "Wayland"),
which runs its own private headless sway. Never point either launcher at the
user's compositor or X server.
