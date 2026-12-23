# Clippier

Monorepo workspace analysis and automation tool for managing multi-package projects, with focus on CI/CD pipeline generation and dependency analysis.

## Overview

Clippier is a command-line utility designed to analyze monorepo workspaces and automate various development tasks. It supports multiple workspace types including Cargo (Rust) and Node.js (npm, pnpm, bun):

- **CI/CD Pipeline Generation**: Generate feature matrices for testing
- **Dependency Analysis**: Analyze workspace dependencies and relationships
- **Feature Management**: Generate feature combinations for comprehensive testing
- **Selective Package Processing**: Filter operations to specific packages for targeted analysis
- **Feature Propagation Validation**: Ensure features are correctly propagated across workspace dependencies
- **Parent Package Validation**: Validate that parent packages expose all features from their workspace dependencies
- **Unified Linting & Formatting**: Auto-detect and run multiple linters and formatters with `check` and `fmt` commands
- **Docker Integration**: Generate optimized Dockerfiles for workspace packages
- **Change Impact Analysis**: Determine which packages are affected by file changes
- **External Dependency Tracking**: Detect changes in external dependencies via git diff analysis
- **Multi-Workspace Support**: Native support for Cargo and Node.js (npm, pnpm, bun) monorepos

## Native unused-dependency analysis

The default-enabled `machete` feature provides independent, native dependency
analysis within Clippier. Builds using
`--no-default-features` must opt in with `--features machete`.

```bash
clippier machete                         # Analyze without changing files
clippier machete check                   # Strict: fail on findings or incomplete analysis
clippier machete check --allow-incomplete # Advisory coverage: still fail on known unused dependencies
clippier machete plan --diff --output json # Preview proposed changes; read-only
clippier machete apply --yes             # Explicitly apply reviewed changes
```

All forms accept `--manifest-path` and `--config`. With the default-enabled
`machete-verify` feature, ordinary analysis/check executes an offline compiler
capture in one disposable workspace copy per invocation, sharing its target cache
across the selected finite configurations. Build scripts and procedural macros
execute with the caller's privileges: this copy is **not an OS sandbox**.

By default the isolated Cargo home and target directory persist between runs in a
private per-checkout directory under the system temporary directory
(`clippier-machete-<hash>`, reported as `cache_directory`), so dependency builds,
build scripts and procedural macros are reused. Workspace members are recompiled on
every run, so compiler evidence is never reused. Cache entries are copied in only
when missing (or, for index and git database files, when changed), and concurrent
runs on one checkout wait for each other. Set `cache = "temporary"` under
`[machete.verification]` (note that any verification table replaces the CLI's
cold-build timeout defaults) or `CLIPPIER_MACHETE_CACHE=temporary` to use a fresh
directory per run; delete the cache directory to discard cached builds.
Installed tools are discovered without installing a toolchain or accessing the
network. Native tools can be explicitly selected through
`[machete.verification.native_tools]`; `max_metadata_bytes` bounds metadata and
Cargo's structured protocol independently of ordinary diagnostic capture.

Compiler execution keeps the colored source-analysis marks visible and shows
live stage/elapsed-time and compiled-artifact updates. Marks describe source
analysis, not successful compilation. A failed or timed-out build does not erase
proven source/compiler usage; unresolved absence remains incomplete. The terminal
report shows the actual compiler/build error and a coverage summary; exact
missing-unit identities remain available by comparing the structured unit lists.

Use `--static-only` for non-executing source analysis. Builds with only the
`machete` feature remain source-only. `plan` and `apply` retain the conservative
source/removal contract: finite compiler absence does not authorize global
removal. `apply` displays a plan and
asks for confirmation; `apply --yes` explicitly accepts it non-interactively.
Cargo.lock is preserved. Incomplete or stale evidence prevents application.
Review a plan before applying it.

Default text output shows status counts, findings grouped by package, and a bounded
summary of coverage diagnostics—not every ignored declaration or repeated warning.
Incomplete analysis is explicitly distinguished from a clean result. CI opts in to
`check --allow-incomplete` while native analysis coverage matures: incomplete reports
stay labeled INCOMPLETE, but do not alone fail the check. Known unused findings still
fail. This option cannot be used for apply or execution-backed verification; strict
checks remain the default. Use
`--verbose` for all declarations and diagnostics, `--explain` for source evidence,
or `--output json` for the complete unchanged structured report.

Terminal reports use BMUX styled text and its inline ANSI renderer: cyan headings,
green successful results, amber uncertainty, and coral findings/errors. Colors are
automatic on terminals; redirected output stays plain. `NO_COLOR` and `TERM=dumb`
disable automatic colors. Override with `--color always` or `--color never`.
JSON never contains styling. Reports do not enter raw mode or use an alternate screen.

On interactive terminals, discovery is announced immediately and package analysis
emits live BMUX-styled progress: green `.` for complete/no findings, coral `!` for
unused findings, amber `?` for uncertainty. Each mark represents a completed
selected package, not a timer tick; the final report remains authoritative.
Progress goes to stderr, is disabled for redirected output/JSON, and can be
suppressed with `--no-progress`. Progress uses the current terminal width (one
column is reserved to avoid wrapping), reflows as dimensions change, and stays
within the visible terminal height. Its entire temporary region is erased before
the final report or error, rather than remaining in scrollback. Without colors
the symbols remain distinct; `TERM=dumb` disables transient progress.

Normal and build dependencies are checked by default;
dev dependencies are opt-in with `--kinds normal,build,dev`. A member manifest
selects that member by default; use a workspace root to scan the workspace.
`.gitignore` and `.ignore` are respected; `--no-ignore` includes those files
without disabling explicit `ignored-dirs` settings.

For dependencies whose library crate name differs from their package name,
local path dependencies are resolved natively. `--with-metadata` explicitly runs
`cargo metadata --format-version 1 --offline --locked` for resolved library names;
it requires a current lockfile and cached dependencies. This is opt-in, not part
of ordinary read-only planning. It does not run builds or expand macros.

`clippier check --tools clippier-machete` uses the same native analyzer once per
selected scope, entirely within Clippier without installing or spawning an
external dependency analyzer.

Configuration belongs only in `clippier.toml`, not Cargo metadata:

```toml
[machete]
ignored = ["tokio"]
ignored-dirs = ["test-resources"]
```

These are example suppressions, not recommended defaults. Ancestor/root defaults
and descendant configuration layers accumulate; ignored directories are relative
to the directory declaring their `clippier.toml`.

Compiler-backed reports include exact package/unit identities, extern artifacts,
compiled source files and explicit coverage failures. `INACTIVE` means Cargo did
not activate that optional/target declaration in the selected configurations;
it does not mean globally unused. Compiler evidence can supersede static import
namespace gaps only for the covered source inputs. Original source diagnostics
remain available in `report.compiler.source_diagnostics`. Missing tools, failed
builds and unsupported protocols remain incomplete, never blanket “used”.

## General macro analysis and configurable limits

There are no dependency-specific macro parsers. Ordinary analysis interprets
supported Rust builtins and declarative macro forms, retaining explicit gaps for
unsupported matchers, mixed-site hygiene, procedural macros and exhausted budgets.
It never guesses dependency usage from arbitrary macro input tokens.

```toml
[machete.macro-expansion]
max-depth = 32
max-tokens = 1000000
max-expansions = 10000
```

These are cumulative per-source budgets (token-tree nodes include nested groups).
A zero budget disables the corresponding expansion work; exhaustion cannot make a
dependency removable. The nearest configuration layer replaces this limits table.
Parsed/static source evidence is reused within a package analysis; changed inputs
are re-read on subsequent calls.

For actual procedural expansion and compiler name resolution, explicitly select
an installed compatible nightly Cargo/rustc pair in `[machete.verification]`, then:

```bash
clippier machete compiler-dependencies --resolved --unit library \
  --packages my_package --allow-execution --output json
clippier machete expand --unit binary --target-name my_binary \
  --packages my_package --allow-execution --output json
```

Resolved capture joins the compiler's **explicit exhaustive unused-extern event**
(including an empty unused set) with the actual rustc extern arguments and Cargo
artifact/package identities. Missing, duplicate, truncated, failed or unsupported
protocols produce no usage facts. This handles arbitrary proc-macro input languages
through the actual compiler, not per-package adapters. It reports compiler extern
usage for the selected unit/profile—not per-expression source locations, an entire
workspace coverage certificate, or permission to remove dependencies globally.
Expanded text alone is **not** hygiene-preserving semantic evidence.

Compiler execution bounds can be configured separately:

```toml
[machete.verification]
# Also configure absolute cargo_path/rustc_path and explicit profiles below.
timeout_ms = 120000
# Optional stall deadline: stop once Cargo completes no artifact and (on Linux)
# the command's processes use no CPU for this long.
idle_timeout_ms = 900000
max_output_bytes = 1048576
# Optional Linux per-process virtual-address-space ceiling, inherited by children:
max_memory_bytes = 8589934592
# Optional nightly recursion-limit injection; conflicting source attributes fail:
macro_recursion_limit = 128

# Copied-input provenance records each file's length and SHA-256; contents are
# streamed, not retained, so only enumeration is bounded:
[machete.verification.expansion_limits]
max_input_files = 100000
max_directory_depth = 128
```

The memory ceiling is not a total process-tree memory quota or a sandbox. Token
budgets apply to the static interpreter; compiler captures use compiler recursion,
time, memory and output bounds instead. Compiler captures execute fresh and do not
reuse persisted outputs: file snapshots alone cannot validate undeclared filesystem,
environment or nondeterministic proc-macro/build-script inputs. Cross-run semantic
caching requires a tracked input/execution environment; this implementation does
not claim that guarantee.

## What ordinary `clippier machete` enables

The bare command enables structural scope/target analysis, collects evidence,
retains conditional references, and consumes fresh configured generated captures.
`--precision` is now a compatibility no-op: correctness does not require it.

Unexpanded function-like macros, derives and unknown attributes can introduce
external crate paths absent from handwritten source. Unreferenced declarations
in affected packages are **INCOMPLETE**, not UNUSED; they produce no removal edits.
`check` and `apply` return an incomplete outcome rather than silently succeeding.
Even fresh captured expansion is positive usage evidence, not proof of global
absence. Disabling precision through the library also cannot authorize removals.

Compiler observations are enabled in the ordinary default flow:

```bash
clippier machete --output json
clippier machete check --output json
clippier machete --static-only --output json # No Cargo/build scripts/procedural execution
```

Compiler children inherit the caller's exported environment, including project
build variables such as `TUNNEL_ACCESS_TOKEN`; no per-variable flags or config
are required. Clippier overrides the selected toolchain and disposable HOME,
Cargo home, target and temporary paths, and keeps Cargo offline. Selected tools
are prepended to the caller's PATH. Build scripts and procedural macros can read
inherited credentials, just as in a normal Cargo invocation; only run trusted code.

The default response distinguishes finite compiler coverage from global removal
authority. Input inventories compare paths and bytes independently of enumeration
order. Additive scratch build outputs (including generated schemas and lockfiles)
are captured separately as run provenance, never written back to the checkout.
Changed existing scratch inputs invalidate their owning packages and transitive
consumers; independent completed units are retained. Shared configuration changes
or unverifiable provenance invalidate all compiler facts. Checkout changes trigger
fresh source analysis. Failures remain incomplete reports, not absence proofs.
The ordinary CLI discovers installed Git and JavaScript tools in addition to
native compiler tools. Caller build environment variables are inherited; disposable
build paths and explicitly selected toolchain controls remain overridden.
Unconfigured, a cold build has no practical elapsed-time limit (a 24-hour backstop)
and is stopped only after 15 minutes with neither a completed Cargo artifact nor
(on Linux) CPU use by the build, so long native build scripts keep running; explicit
verification policy still takes precedence. Source-only APIs and `plan`/`apply` remain conservative. The legacy
`--static-only --allow-execution` mode still requires explicit verification
configuration and shows candidate-check outcomes separately. A build failure
is never attributed to a dependency without corroborating evidence. No flag
upgrades scoped observations to global removal approval.

## Saved dependency reports and compiler progress

Ordinary analysis prints findings first, grouped by manifest, followed by root
build blockers, unresolved declarations and coverage causes.

#### Partial checkouts and missing submodules

Machete inventories local submodule declarations, indexed gitlinks, and available
content without fetching or initializing submodules. Absent/empty sources,
populated source exports, broken metadata and bounded-inventory limitations are
recorded separately; populated does not mean complete. Repository build scripts,
features and tests do not need Machete-specific changes.

Independent compiler units and positive usage evidence survive unrelated build
failures. Explicit missing-input diagnostics can be associated with unavailable
source paths; directory proximity alone never establishes a dependency. Unknown
errors remain errors. If missing Cargo member manifests prevent metadata resolution,
available source analysis is retained with incomplete coverage—no replacement
manifests, stub libraries or silently excluded members are created.

Saved reports retain per-required-unit coverage dispositions, accepted compiler
invocation variants and bounded rejected-invocation evidence. Multiple legitimate
feature/host/target variants are distinct; absence conclusions require accepted
coverage, not a successful sibling alone. Missing sources and capture limitations
never authorize dependency removal. `inspect --view coverage` exposes these details.
No submodules are downloaded, and the analyzed checkout and lockfile are not modified.

#### Terminal severity

Severity is attached
to report rows, not inferred from their wording: build failures are bold red,
incomplete coverage is amber, candidates are cyan, and supporting context is
muted. Plain output retains explicit ERROR/WARNING labels. Saved summaries and
details retain semantic styles for inspection; old snapshots without row styles
remain readable as plain text. Color respects `--color` and `NO_COLOR`.
Compiler candidates
are explicitly limited to the checked configurations; none are automatic removal
authority. Original diagnostics remain available, including limitations not yet
classified into a more specific coverage group.

Each analysis retains a private temporary directory and prints its `report.json`
path. The report omits captured input/generated file bytes and does not snapshot
the environment. Build logs are bounded, mark truncation, and may contain anything
project build scripts print (including secrets); keep them private. Temporary
reports survive command exit but may be removed by OS temporary-file cleanup.
Remove a retained report directory manually when it is no longer needed.

```bash
clippier machete inspect /tmp/clippier-machete-report-EXAMPLE/report.json
clippier machete inspect /tmp/clippier-machete-report-EXAMPLE/report.json --view findings --package my_package
clippier machete inspect /tmp/clippier-machete-report-EXAMPLE/report.json --view evidence --package my_package --dependency my_dependency
clippier machete inspect /tmp/clippier-machete-report-EXAMPLE/report.json --view blockers
clippier machete inspect /tmp/clippier-machete-report-EXAMPLE/report.json --view coverage
clippier machete inspect /tmp/clippier-machete-report-EXAMPLE/report.json --view details
clippier machete inspect /tmp/clippier-machete-report-EXAMPLE/report.json --view logs
```

Inspection is data-only: it neither invokes Cargo nor authorizes applying a saved
result. `--view json` exposes the retained snapshot. Package/dependency selectors
filter findings/evidence; package selectors also filter uncovered units. Summary,
details and log listings show the whole run. Live terminal progress separates
source analysis from compiler activity. Observed artifacts are not accepted
coverage or an ETA. Non-TTY text emits sparse milestones to stderr; JSON stdout
stays machine-readable. `--no-progress` suppresses milestones. Ctrl-C requests
compiler cancellation, kills the active process group, retains completed results
and exits 130. Incomplete analysis exits 2; findings/check semantics are unchanged.

## Dependency evidence, profiles, and hygiene

```bash
clippier machete analyze --precision --explain
clippier machete analyze --profile linux-minimal --explain
clippier machete audit --precision --review-date 2026-10-16
clippier machete analyze --generated-evidence captured-evidence.json
```

JSON reports include declaration-owned evidence with source file/line/column,
reference origin, source-target role/name, conditions, uncertainty and coverage.
`--explain` includes it in text output. Conservative local
scope/import resolution and distinct development/build ownership are enabled by default. This is not
compiler-complete name resolution; unsupported scopes remain explicit gaps.

### Evidence-size and performance regression checks

`tests/machete_performance.rs` checks bounded nested-module and dependency-width
fixtures without wall-clock thresholds. Its contracts require exact duplicate
facts to disappear while retaining distinct source positions, conditions,
declaration kinds and target predicates. Repeated analysis also checks source
edits and missing-module arrival/deletion; these are freshness checks, not a claim
that a persistent incremental cache exists. The tests do not execute Cargo or
compiler subprocesses themselves.

For runtime comparisons, use the same release executable arguments, coverage
scope and JSON output destination. Record the executable SHA-256, wall/CPU time,
peak RSS and report size; compare repeated paired runs on the same machine.
Correct report size alone does not establish linear execution: parse counts and
observation-index work need separate instrumentation. A faster report with lost
contexts, suppressed gaps or reduced coverage is not a performance improvement.
Passing these regression checks does not prove arbitrary macro expansion or
compiler-complete dependency absence.

Named profiles belong in `clippier.toml`:

```toml
[machete.profiles.linux-minimal]
default-features = false
features = ["json"]
target = "x86_64-unknown-linux-gnu"
cfg = ['unix', 'target_os="linux"']

[[machete.rules]]
packages = ["my-package"]
ignored = ["my-runtime"]
reason = "Required by generated bindings"
review-after = "2027-01-01"
```

Conditional evaluation is three-valued. Unknown custom/multivalued cfg facts are
not assumed false. Local feature activation is expanded offline. A selected
profile is finite coverage, **never global removal approval**: profile-specific
unreferenced candidates stay protected from apply. No host cfg is inferred.

`audit` is advisory and read-only. It reports unmatched/broad suppressions,
positive source use hidden by ignores, missing rationale, review deadlines,
excluded-directory uncertainty, development-only move candidates, redundant
occurrences and conservative workspace consistency/consolidation opportunities.
It inventories declarations before selectors; incomplete discovery cannot prove
an ignore stale or a workspace entry unreferenced. Deadlines use only the
explicit `--review-date`, not the system clock. Recommendations do not rewrite
kinds, features or suppressions automatically.

Supplied generated/expanded evidence is explicit JSON data, not configuration.
Each `GeneratedSource` declares its root-relative owner manifest, target role,
profile, output fingerprint and generation-time input fingerprints. Fingerprints
contain exact bytes (`path`, `bytes`); all declared inputs, including the owner
manifest and generated output, must still match. Symlinks and escaping paths are
rejected. Evidence is additive positive usage only; no generated output proves
global absence or complete producer-input coverage. Analysis never runs producers.
The public `machete::generated` APIs support injectable collectors and fingerprint
capture. `evidence-path` in the declaring `clippier.toml` can select captured data.

## Explicit compiler verification and expansion

The default feature set includes `machete-verify`; minimal builds may enable it
explicitly with `--features machete-verify`. This makes execution available, not authorized. Configuration still belongs only in `clippier.toml`:

```toml
[machete.verification]
cargo_path = "/absolute/path/to/installed/toolchain/bin/cargo"
rustc_path = "/absolute/path/to/installed/toolchain/bin/rustc"
# Optional canonical linker path, needed when cc is unavailable in the isolated PATH:
linker_path = "/absolute/path/to/installed/linker"
combined = true
individual = false
timeout_ms = 120000
max_output_bytes = 65536

[[machete.verification.profiles]]
name = "minimal-check"
operation = "CHECK"
no_default_features = true
all_targets = true
```

```bash
clippier machete verify --allow-execution --output json
# Expansion requires exactly one configured library profile (all_targets=false):
clippier machete expand --allow-execution --output json
```

`--yes` does not authorize execution. Verification checks one unchanged baseline per profile
and removal candidates in separate temporary project copies, reports each finite
profile and manifest/combined scope, bounds output and deadlines, and never edits
the live manifests or lockfile. Baselines use locked compilation. When a candidate
changes dependency declarations, its **temporary-copy-only** lockfile is explicitly
regenerated offline before locked compilation; preparation is reported separately
and a preparation failure prevents compilation. Individual mode means each manifest replacement,
not each dependency separately. Only a passing baseline and candidate support a
profile-specific validation observation; environmental failures are not proof.

Existing target build directories are pruned before copying; evidence under a
pruned directory is rejected rather than silently lost. Baseline compilation is
reused across candidate scopes within each profile; no persistent build cache is
assumed. Candidate builds still use isolated target directories.

Execution uses deliberately selected absolute Cargo/rustc binaries, an empty
isolated Cargo home and offline operations. Uncached registry dependencies cause
baseline environment failures; local/path-only or otherwise self-contained
projects work without host credential/cache inheritance. Project Cargo/toolchain
configuration, symlinks and external local paths are refused rather than silently
executing with different semantics. Temporary copies are **not a security
sandbox**: build scripts and procedural macros execute with the caller's OS
privileges. Execution-backed verification currently requires Unix process-group
supervision.

Expansion requests compiler-specific `-Zunpretty=expanded` for a library using the
explicit installed toolchain. Stable rejection is reported, not bypassed: no
nightly is selected/installed and no bootstrap environment is enabled. Results
include bounded expanded text and input/toolchain provenance; truncation or
command failure never yields usable expansion evidence. Captured output must be
explicitly associated with its owner/profile before supplying it to analysis.
Verification and expansion report evidence; they do not automatically apply a
removal or turn finite coverage into global safety proof.

## Ecosystem coverage

The catalog includes Oxfmt, Oxlint, isort, Pyright, Bandit, RuboCop,
SwiftFormat, ktlint, SQLFluff, and Dart formatting. Additional integrations cover
Flake8, ty, YAPF, autopep8, PHPStan, PHP_CodeSniffer (`phpcs`),
google-java-format, Vale, codespell, and CSpell. PHP tools resolve standard
Composer `vendor/bin` executables before PATH; CSpell supports local Node bins.
google-java-format expects a native executable or installed launcher on PATH,
not an unconfigured Java JAR. Spelling/prose coverage is limited to the catalog's
explicit text/source extensions, not arbitrary binary or extensionless files.
Source-matched linters appear
in init even without native config, but remain unchecked unless configuration or
other discovery evidence selects them. Formatter overlap is not assumed safe:
for example, isort and a Python formatter still need an explicit pipeline.

Oxfmt coverage includes JS/TS, JSON/JSONC/JSON5, YAML, TOML, HTML, Vue,
CSS/SCSS/Less, Markdown/MDX, GraphQL, and Handlebars. Oxlint independently
covers JS/TS and script blocks in Vue, Svelte, and Astro. Oxfmt's conditional
Svelte support is not advertised yet: upstream requires an installed Svelte
package and an enabled option. See upstream [Oxfmt language support](https://oxc.rs/docs/guide/usage/formatter/language-support)
and [Oxlint usage](https://oxc.rs/docs/guide/usage/linter).

Language integrations also include Zig formatting (`.zig`/`.zon`), Ormolu and
Fourmolu formatting (`.hs`), HLint (`.hs`/`.lhs`), and Scalafmt
(`.scala`/`.sbt`/`.sc`). Fourmolu's native configuration takes precedence over
source-only formatter defaults. Scalafmt retains native configuration/version
resolution, which may require downloading its configured formatter version.
These integrations pass selected files explicitly; HLint does not apply fixes.

The catalog also supports CSharpier's current `check`/`format` CLI for C#/XML,
Elixir's `mix format`, and actionlint. CSharpier requires an installed `csharpier`
launcher on PATH (or an explicit executable path); automatic local .NET tool
manifest resolution is not implemented. Mix preserves native `.formatter.exs`
behavior, which may compile formatter plugins; plugin-only extensions such as
HEEx are not advertised. Actionlint receives only files directly under
`.github/workflows`, while those files remain eligible for YAML formatters.
Its scope key is `github-workflow`; unrelated YAML is never passed to it.

Protocol Buffers formatting uses Buf's local source plus repeated `--path`
filters for planned `.proto` files; check mode uses `--diff --exit-code` and
format mode uses `--write`. The separate `buf-lint` integration invokes
`buf lint . --path ...` for planned files. Buf still loads module/import context
and may require dependencies to be available; path filters are not an isolated
sandbox. Cppcheck is available as an opt-in C/C++ linter with
`--error-exitcode=1`, so reported errors fail checks. It uses native default
checks and explicit files, not automatic compilation-database discovery.
OCamlFormat supports `.ml`/`.mli` with native `.ocamlformat` configuration
(required by normal upstream behavior). Standard Ruby is available as the
`standardrb` lint-only integration, respecting `.standard.yml`; automatic
RuboCop corrections are intentionally not treated as formatting.

Fish scripts (`.fish`) use `fish_indent`; Jsonnet (`.jsonnet`/`.libsonnet`)
uses `jsonnetfmt`; Typst (`.typ`) uses `typstyle`. Each has a non-writing check
mode and an explicit in-place formatting mode over selected files. These
source-only alternatives appear in init without a native configuration file.

Elm formatting uses `elm-format --validate` for checking and `--yes` for
non-interactive writes. JavaScript Standard Style (`standard`) is lint-only;
its `package.json` configuration activates discovery. Both support local Node
executables. Markdown's `rumdl` supports lint and format separately through
`check` and `fmt`, with `.rumdl.toml`/`rumdl.toml` and `[tool.rumdl]`
discovery. Native rule configuration determines what rumdl reports and fixes.

Air formats R source (`.R` and `.r`, using the `r` policy key) and discovers
`air.toml`. Selene provides Lua/Luau linting with `selene.toml`; Luau-specific
analysis depends on the installed build and native standard-library settings.
Squawk provides PostgreSQL migration linting with `.squawk.toml`, including
local Node resolution through `squawk-cli`. SQL files alone expose Squawk as an
unchecked alternative rather than activating migration checks automatically.

Go formatting alternatives include `gofumpt` and `goimports` alongside `gofmt`.
For all three, check mode interprets nonempty `-l` output as formatting failure,
even when the native process exits zero; formatting uses `-w`. This applies to
live, streaming, and captured execution. Goimports also adjusts imports and may
inspect package context. These are competing formatters, not implicitly safe
pipeline companions.

`dotnet-format` runs `dotnet format whitespace` for C# and Visual Basic, with
`--include` containing the planned files and `--no-restore`. Checks add
`--verify-no-changes`. It loads the project/solution discoverable in the invocation
directory; missing or ambiguous workspaces fail through the native CLI. Nested
workspace fan-out and analyzer/style fixes are not implemented. Project evaluation
is not sandboxed; use it only with trusted repositories. Existing restored project
assets may be required.

Zizmor audits GitHub workflows and `action.yml`/`action.yaml` definitions via
explicit paths, with `--offline --strict-collection`. This disables network-dependent
audits and makes collection/schema errors fail rather than silently skip inputs.
It discovers `zizmor.yml`/`zizmor.yaml`; source-only recommendations remain unchecked.
The `github-action` scope key matches action definitions without changing their
eligibility for normal YAML formatting. Other Zizmor input kinds and online audits
are not exposed by this integration.

TFLint uses a dedicated per-module adapter: planned `.tf` files are grouped by
parent directory and each module runs with `--call-module-type=none` plus selected
filename `--filter` arguments. Filters restrict diagnostics, not reads: TFLint
still loads the whole selected module. Native configuration resolves from each
module's working directory; plugins must already be installed (no implicit
`--init`). Output is buffered per module, including in the live TUI. Cancellation stops
subsequent modules and terminates the invocation's Unix process group while
reaping the child and draining both pipes, including when the parent exits first.
Windows uses best-effort `taskkill /T /F` (not validated on Windows). Processes
that deliberately detach from the Unix group are not covered; tree termination
also depends on the platform kill utility being available.

Filename-aware integrations include Hadolint (lint), Buildifier (format), and
cmake-format (format). Shared inventory/scope matching recognizes Dockerfile and
Containerfile variants, BUILD/WORKSPACE/MODULE.bazel, and CMakeLists.txt. Their
policy format keys are `dockerfile`, `bzl`/`bazel`, and `cmake`; ordinary `.txt`
files are not treated as CMake. Native include/exclude policies still apply.
Buildifier configuration injection and lint fixes are not implemented.

These integrations use native CLIs and planned file arguments. RuboCop and
SQLFluff are currently lint-only; Dart is format-only. Bandit is opt-in and uses
its CLI defaults (Clippier does not inject a Bandit config path). Native binaries
must be installed; Node tools also support project-local executable resolution.

## Guided Setup

Run `clippier init` from the repository directory you want to configure. It uses
Clippier's shared ignore-aware inventory to recommend tools from native configs,
manifest settings, and source files—even when those tools are not installed.
On an interactive terminal, setup shows one inline BMUX checklist with separate
sections: arrow keys or Tab/Shift-Tab navigate across checkboxes and Submit/Cancel
buttons. Space or Enter toggles a checkbox or activates a button; Ctrl+Enter
submits from anywhere. Escape or q cancels. Long lists scroll with keyboard focus. It does not enter an
alternate screen. Formatter alternatives are grouped by supported file extensions;
native configuration takes priority over catalog defaults. Formatter selections are saved with explicit capabilities and selected extension
coverage, so choosing a formatter for Markdown does not enable it for other
languages. Lint capabilities are selected separately. Section headers show language,
capability, and candidate file counts; focused details show evidence and sample
paths. Counts are inventory candidates; native tool exclusions still apply. Existing explicit tool choices are preserved.
For unattended setup, use the same recommendations without prompts:

```sh
clippier init --non-interactive
clippier init --non-interactive --enable prettier --disable biome \
  --capabilities prettier=format --format-extensions prettier=js,ts --required false
```

Tool lists are comma-separated; capability and extension overrides use repeatable
`tool=value,value` arguments. Invalid or conflicting overrides fail before writing.
Unspecified settings use wizard defaults, including installed-tool fallbacks and
current configuration. New configurations require selected tools by default;
existing required-tool membership is preserved unless `--required true/false` is
specified. No tools are installed or executed. Without `--non-interactive`, piped
input and builds without `tools-tui` retain line-oriented prompts.
Interactive input is processed in order by `bmux_tui_runtime`; redraw requests are
coalesced at its default 60 Hz cadence. Ignored keys and unchanged navigation do
not request frames. Set `CLIPPIER_INIT_PROFILE=1` to print render/output totals,
maximum first-update-to-presentation time, and scheduler counters after accepting
the checklist. These timings exclude terminal-emulator display latency; output
includes diff encoding, writing, and flushing. Changed-cell counters are not
reported by the inline presenter and remain zero.

Answer the tool-selection and installation-requirement prompts, review the TOML
preview, and confirm creation or additive updates to `clippier.toml`.

Rerun setup after adding languages or upgrading Clippier to discover newly relevant
tools. Existing required tools, skips, per-tool policies, and executable overrides
are left alone. Only approved additions are made using formatting-preserving TOML
edits; unrelated settings and comments are retained. Cancelling or finding no new
tools does not rewrite the file. Accepted non-required tools get an explicit `auto`
policy so setup does not ask about them again.

Setup never runs or installs tools or changes native configs. Declined tools are
skipped; other tools remain eligible
for automatic discovery. Native configuration and automatic formatter ownership
remain authoritative. Review overlaps and advanced per-tool scope/ownership with
`clippier check --list` and `clippier fmt --list` after setup.
The command is available when tool support (`check` or `format`) is enabled.

## Supported Workspace Types

Clippier supports multiple monorepo workspace types with automatic detection:

### Cargo Workspaces (Rust)

- **Detection**: `Cargo.toml` with `[workspace]` section
- **Lockfile**: `Cargo.lock`
- **Package manifest**: `Cargo.toml`

### Node.js Workspaces

Clippier supports three Node.js package managers:

| Package Manager | Workspace Config                       | Lockfile            |
| --------------- | -------------------------------------- | ------------------- |
| **npm**         | `package.json` with `workspaces` field | `package-lock.json` |
| **pnpm**        | `pnpm-workspace.yaml`                  | `pnpm-lock.yaml`    |
| **bun**         | `package.json` with `workspaces` field | `bun.lock`          |

### Auto-Detection and Priority

When multiple workspace types exist in the same directory:

1. **Cargo** workspaces take priority by default
2. Use `--workspace-type node` to explicitly select Node.js workspace
3. Use `--workspace-type cargo` to explicitly select Cargo workspace

```bash
# Auto-detect (Cargo takes priority if both exist)
clippier packages .

# Explicitly use Node.js workspace
clippier packages . --workspace-type node

# Explicitly use Cargo workspace
clippier packages . --workspace-type cargo
```

## Installation

### From Source

```bash
cargo install --path packages/clippier
```

### Features

Clippier supports optional features:

- **`cargo-workspace`** (default): Enable support for Cargo (Rust) workspaces
- **`node-workspace`** (default): Enable support for Node.js workspaces (npm, pnpm, bun)
- **`check`** (default): Enable the `check` command for running linters
- **`dist`** (default): Enable the `dist` command: build, package and publish executables (archives, deb/rpm/apk, npm, Homebrew, Scoop, winget, AUR, Nix, OCI)
- **`format`** (default): Enable the `fmt` command for running formatters
- **`git-diff`** (default): Enhanced change analysis using git diff to detect external dependency changes
- **`publish`** (default): Enable the `publish` command for Cargo workspace crate publishing
- **`upgrade`** (default): Native Cargo dependency upgrade plans, confirmation, and lockfile updates
- **`versioning`** (default): Enable the `version` command for Cargo workspace version bumps
- **`transforms-vendored`** (default): Enable Lua transform scripts with vendored Lua runtime
- **`transforms-system`**: Enable Lua transform scripts using system Lua installation
- **`fail-on-warnings`**: Fail build on warnings

## Binary distribution

`clippier dist` releases a workspace's executables through package channels.
A `[dist]` section in `clippier.toml` names the products (one Cargo package
and its executables each, plus any of other packages) and the channels each goes through; everything a
channel needs is generated from it, and every target is built once, with
those exact binaries reused by every format.

```toml
[dist]
repository    = "acme/tools"                 # GitHub owner/name of the releases
maintainer    = "Jane Doe <jane@example.com>"
license-files = ["LICENSE"]
# packages-url = "https://packages.example.com/tools"   # self-hosted apt/rpm, installers

[dist.npm]
scope = "@acme"

[dist.homebrew]
tap = "acme/homebrew-tap"

[dist.scoop]
bucket = "acme/scoop-bucket"

[dist.winget]
publisher = "Acme"

[[dist.products]]
id      = "tool"                 # names archives, packages and the tag `tool-v<version>`
package = "tool"                 # the Cargo package; bins default to [id]
formats = ["archive", "deb", "rpm", "npm", "homebrew", "scoop", "winget", "aur", "nix", "binstall", "installer"]

[[dist.products]]
id      = "toold"
package = "tool_server"
kind    = "service"              # Linux packages add a systemd unit, user and state directory
formats = ["archive", "deb", "rpm", "oci"]
targets = ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"]

[dist.products.service]
args = ["--port", "8080"]

[dist.products.linux]
deb-depends = ["libasound2"]
rpm-depends = ["alsa-lib"]
```

The default targets are Linux GNU (x86_64, aarch64), Linux musl (x86_64),
macOS (x86_64, aarch64) and Windows (x86_64). A product's version is its
package version; its release tag is `<id>-v<version>` unless `tag` sets
another template (`tag = "v{version}"` for a single-product repository).

To ship an executable of another workspace package too, list it in `bins` and
name its package. It is built apart, with that package's default features, and
takes the product's version and place in every format:

```toml
[[dist.products]]
id           = "tool"
package      = "tool"
bins         = ["tool", "tool-helper"]
bin-packages = { tool-helper = "tool_helper" }
```

The pipeline, with every file of one release under a dist directory
(`target/dist/<product>` by default):

```bash
clippier dist plan --tag tool-v1.2.3 --output github   # version, tag, build matrix
clippier dist build -p tool --target x86_64-unknown-linux-gnu --stage
clippier dist package -p tool --format archive --format deb --format npm
clippier dist package -p tool --format npm-main --format checksums
clippier dist render -p tool                           # Homebrew, Scoop, winget, AUR, Nix, installers
clippier dist publish -p tool --to github --to npm --dry-run
clippier dist repo apt --dist target/dist/tool --repo-dir repo --origin acme --gpg-key KEYID
```

* `stage` copies the build outputs into a flat payload with an
  `artifacts.json` inventory (sizes and SHA-256 digests); every later step
  verifies the payload against it (`clippier dist verify <dir>`).
* Archives are flat and reproducible: `.tar.gz` on Unix, `.zip` on Windows,
  listed in `SHA256SUMS`.
* `clippier dist install <payload> --prefix ~/.local` installs a payload into
  an immutable `lib/<product>/versions/<version>-<target>` directory and
  points `bin/<executable>` at it; installed versions are never replaced.
* Publishing skips what already exists and refuses to replace a published
  asset or version.
* Linux executables built inside a Nix shell (whose dynamic loader lives in
  `/nix/store`) are refused at staging: build release binaries the way CI
  does, or for a musl target.

### Channels

| Format | Produced | Published by |
| --- | --- | --- |
| `archive` | `<id>-<version>-<target>.tar.gz` / `.zip` and `SHA256SUMS` | `publish --to github` (GitHub Release) |
| `deb`, `rpm`, `apk` | nFPM packages; service products add a systemd unit, `sysusers.d` and `tmpfiles.d` | `repo apt` / `repo rpm` (signed repository trees for a package host) |
| `npm` | `<scope>/<id>-<platform>` packages plus a `<scope>/<id>` main package whose launchers run the installed platform's executable | `publish --to npm` (platform packages first, `--provenance` in GitHub Actions) |
| `homebrew` | `Formula/<id>.rb` (with a `service` block for services) | `publish --to homebrew` (commits to `[dist.homebrew] tap`) |
| `scoop` | `bucket/<id>.json` with `checkver`/`autoupdate` | `publish --to scoop` (commits to `[dist.scoop] bucket`) |
| `winget` | Portable-zip manifests for `<publisher>.<id>` | `publish --to winget` (komac; a new package's first version is submitted for moderator review) |
| `aur` | `<id>-bin` `PKGBUILD` and `.SRCINFO` | `publish --to aur` (pushes to `aur@aur.archlinux.org`) |
| `nix` | A `callPackage`-able derivation of the prebuilt binaries | — (vendor it or send it to an overlay/NUR) |
| `oci` | A multi-platform `docker buildx` context | the release workflow (GHCR) |
| `binstall` | The `[package.metadata.binstall]` table to add to the package | — |
| `installer` | `install.sh` and `install.ps1`, verifying `SHA256SUMS` before extracting | uploaded to the package host by the release workflow |

Environment variables:

* `CLIPPIER_DIST_SIGNING_KEY_FILE` signs deb and rpm packages with an
  armored private key; nFPM reads its passphrase from `NFPM_PASSPHRASE`.
* `GPG_PASSPHRASE` unlocks the key given to `repo --gpg-key`.
* `GH_TOKEN`/`GITHUB_TOKEN` authenticate `gh`, the tap and bucket pushes and
  komac. With `CLIPPIER_DIST_GITHUB_PROTOCOL=ssh` the tap and bucket are
  pushed over SSH instead, with the key `GIT_SSH_COMMAND` names (such as a
  deploy key with write access).
* `<ID>_DOWNLOAD_URL` makes `install.sh`/`install.ps1` download from a mirror
  instead of the GitHub release (`<ID>` is the product id in
  `SCREAMING_SNAKE_CASE`); `<BIN>_BINARY_PATH` makes an npm launcher run
  another executable.

### Release workflow

`.github/workflows/clippier-dist.yml` in this repository is a reusable
workflow running the whole pipeline: plan, one build job per target,
packaging, provenance attestation, and publishing to the requested
channels. Call it on a product's tags:

```yaml
on:
    push:
        tags: ["*-v[0-9]*"]
jobs:
    dist:
        uses: MoosicBox/MoosicBox/.github/workflows/clippier-dist.yml@<commit>
        with:
            clippier-ref: <commit>
            publish: github,npm,homebrew,scoop,aur,winget,repos,oci
        secrets: inherit
        permissions:
            contents: write
            id-token: write
            packages: write
            attestations: write
```

The workflow's header lists the secrets each channel needs. The Homebrew
tap and Scoop bucket repositories must exist, and the AUR account must have
the workflow's SSH key; a new AUR package is created by its first push, and
a new winget package is submitted for review by its first release.

A caller can prepare and check each target's build: `rust-components`
adds rustup components (such as `llvm-tools`), `pre-build` runs shell
commands on the build runner before `clippier dist build` (with `TARGET`
set; `KEY=VALUE` lines it appends to `$GITHUB_ENV`, such as `RUSTFLAGS`
for a profile-guided build's profile, reach the build), and `post-build`
runs after it, before packaging, to check the binaries. All three are
empty by default.

## Usage

Clippier provides several subcommands for different analysis tasks:

### Native Cargo dependency upgrades

Clippier discovers registry releases and edits requirements natively; it does not
install, invoke, or depend on `cargo-edit`. Cargo itself performs lockfile resolution.

```bash
clippier upgrade plan --compatible
clippier upgrade plan --incompatible --diff
clippier upgrade plan --output json
clippier upgrade                         # summary, then Apply? [y/N]
clippier upgrade --incompatible --yes    # explicit non-interactive acceptance
clippier upgrade --no-lockfile           # manifests only
clippier upgrade --lockfile-only --yes   # preserve manifests, refresh Cargo.lock
clippier upgrade plan --resolve-lockfile --diff
clippier upgrade --dependency serde --exclude tokio --package 'my_*'
```

`--dry-run` is equivalent to `upgrade plan`; `--check` is a read-only CI check.
Compatible mode is the default. Incompatible mode allows releases outside existing
requirements; it does not implicitly permit changing pins or introducing prereleases.
`--pinned upgrade`, `--prerelease allow`, and `--msrv <VERSION>` are independent
controls. Dependency kinds can be restricted with `--kinds normal,dev,build`.

Text output shows changed declarations and warnings by default, with inherited
workspace dependencies listed once. Use `--verbose` (`-v`) to include unchanged
and skipped declarations and their policy explanations. The summary always reports
lockfile work, even when no manifest requirement changes. JSON retains all consumer
occurrences regardless of verbosity. `--color auto|always|never` controls BMUX
inline styling; auto respects `NO_COLOR`, `TERM=dumb`, and redirected output.

Application displays a summary before prompting. Only `y`/`yes` (case-insensitive)
accepts; any other input or EOF cancels. Non-interactive application requires
`--yes` when work exists. Preview and no-work operations never prompt. `--yes`
does not bypass validation or policy. JSON output remains on stdout, with prompts
and diagnostics on stderr.

Unused `[workspace.dependencies]` declarations can be upgraded without a lockfile
entry. Missing entries for used dependencies are reconciled in the isolated Cargo
workspace; existing matching versions are updated by source/version identity.
Resolution errors leave live manifests and lockfile untouched. In particular, the
tool does not relax explicit pins to work around dependency conflicts.

By default, upgrades also refresh the lockfile, even if requirements are already
current. `--lockfile resolve` requests minimal reconciliation; `--no-lockfile`
(or `--lockfile none`) disables lockfile changes. Lockfile-only mode cannot be
combined with incompatible mode. Git and path declarations remain untouched by
default; `--skip-git-dependencies` explicitly selects the existing safe default.
Cargo resolution must preserve protected locked identities or fail before live
writes. Transitive changes can be required by resolution.

Ordinary plans show exact manifest edits and label unresolved lockfile work.
`--resolve-lockfile` performs isolated Cargo resolution to preview exact lockfile
changes. Application rechecks captured inputs and uses that staged result; it does
not silently replace an approved exact preview with a fresh resolution.

Configure defaults in the workspace `clippier.toml`; policy enum values use
`SCREAMING_SNAKE_CASE`, and CLI values use kebab-case:

```toml
[upgrade]
policy = "COMPATIBLE"
pinned = "PRESERVE"
prerelease = "PRESERVE"
source = "REGISTRY_ONLY"
lockfile = "REFRESH"
exclude = ["some_dependency"]
kinds = ["NORMAL", "DEV", "BUILD"]

[upgrade.registry]
offline = false
timeout-seconds = 30
max-retries = 2
max-concurrency = 8

[[upgrade.rules]]
dependency = "some_dependency"
registry = "crates-io"
policy = "COMPATIBLE"
pinned = "PRESERVE"
```

Rules apply in order and may also restrict aliases, consumer packages, targets,
and dependency kinds. They cannot broaden global selection. Explicit CLI policy
overrides win over matching rules. Shared workspace dependencies with conflicting
consumer policies are rejected rather than given an arbitrary policy.

CLI overrides take precedence over file configuration. Registry settings are
presence-tracked, so omitted CLI flags do not erase configured values. Automatic
acceptance is deliberately a CLI-only decision. Unknown upgrade settings are
errors. Sparse registries and Cargo source replacements are source-aware; unsupported
authenticated/git/local-index arrangements fail explicitly rather than falling back
to crates.io. Offline discovery supports the canonical crates.io sparse cache;
alternate-registry offline disk caches are not supported.

Isolated lockfile resolution snapshots Cargo inputs rather than copying arbitrary
assets or dotenv/credential files. External path dependencies, required symlinked
inputs, relative environment entries, and unsupported path-bearing Cargo settings
fail explicitly before project writes. Discovery does not prove that an upgrade
builds; run your normal checks afterward. GitHub Actions upgrades use `--yes` and
retain separate compatible and incompatible validation branches.

### Dependencies Analysis

Analyze workspace dependencies for a specific package:

```bash
clippier dependencies Cargo.toml --output json
```

With specific OS and feature filters:

```bash
clippier dependencies Cargo.toml --os linux --features "feature1,feature2"
```

### Environment Configuration

Generate environment configurations:

```bash
clippier environment Cargo.toml --os ubuntu-latest --output json
```

### CI Steps Generation

Generate CI pipeline steps for testing:

```bash
clippier ci-steps Cargo.toml --os ubuntu-latest --features "default,feature1"
```

### Feature Matrix Analysis

Analyze and generate feature combinations for testing:

```bash
clippier features Cargo.toml \
  --max 10 \
  --max-parallel 4 \
  --chunked 2 \
  --spread \
  --randomize \
  --features "default,audio,video" \
  --skip-features "test,dev" \
  --output json
```

#### Wildcard Pattern Support in skip-features

The `--skip-features` flag supports powerful wildcard patterns and negation:

**Wildcard Patterns:**

```bash
# Skip all features ending with -default
clippier features Cargo.toml --skip-features "*-default" --output json

# Skip all features starting with test-
clippier features Cargo.toml --skip-features "test-*" --output json

# Skip features with single character after prefix (v1, v2, but not v10)
clippier features Cargo.toml --skip-features "v?" --output json

# Combine multiple patterns
clippier features Cargo.toml --skip-features "*-default,test-*,dev-*" --output json
```

**Negation Patterns (Skip All Except):**

```bash
# Skip everything except enable-bob
clippier features Cargo.toml --skip-features "*,!enable-bob" --output json

# Skip everything except features starting with enable-
clippier features Cargo.toml --skip-features "*,!enable-*" --output json

# Complex: skip *-default and test-* features, but keep test-utils
clippier features Cargo.toml \
  --skip-features "*-default,test-*,!test-utils" \
  --output json
```

**Pattern Syntax:**

| Pattern     | Matches                            | Example                                            |
| ----------- | ---------------------------------- | -------------------------------------------------- |
| `*`         | Zero or more characters            | `*-default` matches `bob-default`, `sally-default` |
| `?`         | Exactly one character              | `v?` matches `v1`, `v2` but not `v10`              |
| `!pattern`  | Negation (excludes matching items) | `*,!enable-bob` includes all except `enable-bob`   |
| Exact match | No wildcards                       | `default` matches only `default`                   |

**Pattern Evaluation:**

- Patterns are evaluated in order from left to right
- For `--skip-features`: The last matching pattern determines if a feature is skipped
- For `--features`, `--packages`, `--required-features`: Negations remove items from the result set
- Negation (`!`) works in all wildcard-supporting arguments

**Configuration File Usage:**

```toml
[[config]]
os = "ubuntu"
rust = { skip-features = ["*-default", "test-*", "!test-utils"] }
```

#### Wildcard Pattern Support in --features

The `--features` flag supports wildcard patterns and negation for selecting features:

```bash
# Include all features starting with enable-
clippier features Cargo.toml --features "enable-*" --output json

# Include multiple wildcard patterns
clippier features Cargo.toml --features "enable-*,test-*" --output json

# Mix exact features with wildcards
clippier features Cargo.toml --features "enable-*,production,default" --output json

# Use negation to include all except specific features
clippier features Cargo.toml --features "*,!test-*" --output json

# Include enable-* features except enable-experimental
clippier features Cargo.toml --features "enable-*,!enable-experimental" --output json

# Combine with skip-features for powerful filtering
clippier features Cargo.toml \
  --features "enable-*,test-*" \
  --skip-features "test-integration" \
  --output json
```

**Note:** The `--features` flag uses **inclusion** (expand matching features), while `--skip-features` uses **exclusion** (remove matching features). Both support negation with `!` prefix. They can be combined for precise control.

#### Wildcard Pattern Support in --required-features

The `--required-features` flag supports wildcard patterns and negation for specifying required features. These patterns are **expanded to concrete feature names** in the JSON output, making them suitable for consumption by CI tools and scripts.

```bash
# Require all features starting with enable-
clippier features Cargo.toml --required-features "enable-*" --output json

# Require multiple wildcard patterns
clippier features Cargo.toml --required-features "enable-*,test-*" --output json

# Mix exact features with wildcards
clippier features Cargo.toml --required-features "enable-*,production,default" --output json

# Use negation to require enable-* except enable-experimental
clippier features Cargo.toml --required-features "enable-*,!enable-experimental" --output json

# Combine with other feature flags
clippier features Cargo.toml \
  --features "enable-*,production" \
  --skip-features "test-*,!test-utils" \
  --required-features "enable-*,!enable-experimental" \
  --output json
```

**Important:** Unlike `--skip-features` (which removes features) and `--features` (which selects features to process), `--required-features` is **metadata** that gets included in the JSON output. Wildcards and negations are expanded so downstream consumers receive concrete feature names, not glob patterns.

**Example output:**

```json
{
  "name": "my-package",
  "features": ["default", "production", "enable-bob"],
  "requiredFeatures": ["enable-bob", "enable-sally", "enable-feature"],
  "os": "ubuntu-latest",
  ...
}
```

**Configuration File Usage:**

```toml
[[config]]
os = "ubuntu"
rust = { required-features = ["enable-*", "production"] }
```

The wildcards will be expanded when the configuration is processed, ensuring the JSON output contains concrete feature names.

#### Deterministic Randomization with Seed

Use a specific seed for reproducible randomized feature combinations:

```bash
clippier features Cargo.toml \
  --chunked 3 \
  --randomize \
  --seed 12345 \
  --output json
```

When `--randomize` is used without `--seed`, a random seed is generated and printed to stderr (not affecting JSON output):

```bash
clippier features Cargo.toml \
  --chunked 3 \
  --randomize \
  --output json
# Outputs: Generated seed: 1234567890 (to stderr)
```

This enables replaying the same randomized distribution by using the printed seed value.

#### Package Filtering

Filter feature matrix generation to specific packages by name or by Cargo.toml properties:

**Wildcard Pattern Support:**

The `--packages` flag supports wildcard patterns for selecting packages:

```bash
# Process all packages starting with moosicbox_
clippier features . --packages "moosicbox_*" --output json

# Process all server packages except test servers
clippier features . --packages "*_server,!*_test_server" --output json

# Process specific API packages
clippier features . --packages "moosicbox_*_api" --output json

# Mix wildcards with exact names
clippier features . --packages "moosicbox_server,moosicbox_*_api,core" --output json
```

**Property-Based Filtering:**

```bash
# Filter by package properties (exclude unpublished and examples)
clippier features . \
  --skip-if "package.publish=false" \
  --skip-if "package.name$=_example" \
  --output json

# Include only packages with specific characteristics
clippier features . \
  --include-if "package.name^=moosicbox_" \
  --include-if "package.categories@=audio" \
  --output json
```

**Combined Filtering:**

```bash
# Combine wildcards with other filters
clippier features . \
  --packages "moosicbox_*_server" \
  --os ubuntu \
  --features "enable-*,production" \
  --skip-features "test-*" \
  --output json
```

This is particularly useful for:

- **Focused testing**: Test only specific packages during development
- **CI optimization**: Build matrix for selected components based on criteria
- **Monorepo management**: Process subsets of large workspaces with naming conventions
- **Quality gates**: Filter by documentation completeness, categories, etc.

#### Enhanced Change Impact Analysis

Include only features for packages affected by specific file changes:

```bash
clippier features Cargo.toml \
  --changed-files "src/lib.rs,packages/server/src/main.rs" \
  --max 10 \
  --output json
```

#### Git-Based External Dependency Analysis (Requires git-diff feature)

Analyze feature matrices considering both file changes and external dependency changes:

```bash
clippier features Cargo.toml \
  --changed-files "Cargo.lock,src/lib.rs" \
  --git-base "origin/main" \
  --git-head "HEAD" \
  --max 10 \
  --output json
```

### Packages Command

Generate a list of workspace packages (useful for CI matrix generation with one job per package):

```bash
# List all packages in workspace
clippier packages . --output json

# List packages for specific OS
clippier packages . --os ubuntu --output json

# Filter to specific packages
clippier packages . --packages "server,auth,database" --output json

# Limit number of packages (useful for parallel job limits)
clippier packages . --max-parallel 10 --output json
```

#### With Change Detection (Requires git-diff feature)

List only packages affected by file changes:

```bash
# Using manual changed files
clippier packages . \
  --changed-files "src/lib.rs,packages/server/src/main.rs" \
  --output json

# Using git diff
clippier packages . \
  --git-base "origin/main" \
  --git-head "HEAD" \
  --output json

# Combined: manual files + git diff + external dependency tracking
clippier packages . \
  --changed-files "Cargo.lock" \
  --git-base "origin/main" \
  --git-head "HEAD" \
  --output json
```

#### Node.js Workspaces

The packages command works with Node.js monorepos (npm, pnpm, bun):

```bash
# List packages in a Node.js monorepo (auto-detected from lockfile)
clippier packages . --output json

# Explicitly use Node.js workspace type
clippier packages . --workspace-type node --output json

# With change detection using lockfile changes
clippier packages . \
  --workspace-type node \
  --changed-files "pnpm-lock.yaml,packages/api/src/index.ts" \
  --git-base "origin/main" \
  --git-head "HEAD" \
  --output json
```

The packages command provides:

- **Package enumeration**: List all workspace packages with metadata
- **Change-based filtering**: Only include packages affected by specific changes
- **Git integration**: Automatically detect changed files from git commits
- **External dependency tracking**: Detect packages affected by lockfile changes (Cargo.lock, pnpm-lock.yaml, package-lock.json, bun.lock)
- **CI matrix optimization**: Generate one job per package instead of per feature
- **Multi-workspace support**: Works with Cargo, npm, pnpm, and bun workspaces

**Output format:**

```json
[
    {
        "name": "server",
        "path": "packages/server",
        "os": "ubuntu-latest"
    },
    {
        "name": "auth",
        "path": "packages/auth",
        "os": "ubuntu-latest"
    }
]
```

**Use cases:**

- **CI/CD**: Generate job matrices for parallel package testing
- **Change analysis**: Identify which packages need rebuilding
- **Monorepo management**: List subsets of packages for targeted operations
- **Documentation**: Generate package inventories for workspace documentation

### Stateless Cargo SemVer Releases

Clippier reconstructs Cargo release state from the current workspace and crates.io. It does not
create or require a release-plan file, tag, prior workflow artifact, or release database.

```bash
# Explain changed/unpublished packages, exact baselines, required versions, dependency ripple,
# and dependency-first publication order.
clippier release status
clippier release status --package my_crate,another_crate --output json

# Preview and apply only the required package/dependency versions.
clippier release prepare --dry-run
clippier release prepare --package my_crate

# Reconstruct and fail unless every required change is fully materialized and packageable.
clippier release verify

# Publish all pending packages, or selected roots plus mandatory pending dependencies.
clippier release publish --dry-run
clippier release publish --package my_crate --verify
```

Release preparation is explicitly invoked and idempotent. Clippier compares normalized
`cargo package` archives with the latest stable non-yanked crates.io releases, ignores generated
`.cargo_vcs_info.json`, and normalizes package version fields. Existing local versions that are
already sufficient are retained instead of incremented again.

For packages with a library target, Clippier privately uses `cargo-semver-checks` against the exact
registry baseline. Its deterministic upstream default feature policy is used: default and
stable-looking features are enabled while names such as `unstable`, `nightly`, `bench`, `no_std`,
`_...`, `unstable-...`, and `unstable_...` are excluded. Output records the engine version and
feature policy. Override it when needed with `--semver-feature-policy all`,
`--semver-feature-policy default-only`, or `--semver-feature-policy explicit-only`, plus
`--semver-features`, `--semver-current-features`, and `--semver-baseline-features`. Persistent
settings use `[release.semver]` in the workspace `clippier.toml` with `feature-policy`, `features`,
`current-features`, and `baseline-features`. Packages that require narrower coverage can override
those fields under `[release.semver.packages.<cargo-package-name>]`; explicit CLI flags take
precedence over the corresponding package override. `cargo-semver-checks` does not detect every
theoretical Rust API incompatibility; analysis failures fail the release rather than silently
guessing. Changed packages without a
checkable library target use the smallest patch-compatible Cargo release.

Cargo pre-1.0 compatibility follows the left-most-non-zero convention:

| Baseline | Compatible change                                          | Incompatible change |
| -------- | ---------------------------------------------------------- | ------------------- |
| `1.2.3`  | `1.2.4` or `1.3.0` when an API feature release is required | `2.0.0`             |
| `0.4.3`  | `0.4.4`                                                    | `0.5.0`             |
| `0.0.3`  | `0.0.4`                                                    | `0.0.4`             |

When a dependency's target version no longer satisfies a normal/build requirement, Clippier
updates the requirement owner, includes the consumer, semver-checks it, and repeats through reverse
dependencies until stable. Compatible requirements and dev-dependencies do not cause unnecessary
consumer releases.

#### Migrating shared workspace versions

Workspaces whose publishable packages inherit `[workspace.package].version` can make those
versions explicit without numerically changing them:

```bash
clippier release independentize --dry-run
clippier release independentize
```

The command preserves unpublished package inheritance and centralized `[workspace.dependencies]`,
validates effective Cargo metadata equivalence, rolls back failed edits, and is idempotent.

#### GitHub Actions

The composite Action supports `release-status`, `release-prepare`, `release-verify`, and
`release-publish` commands. Minimal preparation usage is:

```yaml
- uses: MoosicBox/MoosicBox/.github/actions/clippier@master
  id: release
  with:
      command: release-prepare
      release-packages: optional_crate_a,optional_crate_b
      clippier-features: release
```

It exposes `release-status`, `release-has-changes`, `release-packages`, and
`release-publish-order`. These are ephemeral job outputs, not authoritative persistent state.
Reusable `.github/workflows/cargo-release-prepare.yml` and
`.github/workflows/cargo-release-publish.yml` provide manual push-button PR preparation and
protected default-branch publishing. The preparation workflow has no registry credentials and lets
existing affected-package workflows test its PR. Publication uses repository concurrency and the
`release` GitHub environment. Configure crates.io trusted publishing for the workflow when
available; `CARGO_REGISTRY_TOKEN` remains the fallback.

Local publication uses the identical implementation:

```bash
CARGO_REGISTRY_TOKEN=... clippier release publish --verify
```

Every publish invocation re-verifies repository and registry state. Versions already on crates.io
are skipped, so rerunning after partial publication resumes the remaining dependency-ordered
packages. If registry state changes between preparation and publication, fresh reconstruction
rejects stale or insufficient manifests instead of trusting prior output.

### Publish Cargo Workspace Crates

Publish all crates in a Cargo workspace, skipping versions that already exist on crates.io and ordering unpublished crates by normal/build workspace dependencies:

```bash
# Publish from the current directory
clippier publish

# Validate packaging and fresh dependency resolution without uploading
clippier publish --dry-run

# Publish one package plus its normal/build workspace dependencies
clippier publish --package moosicbox_audio_output

# Use an explicit workspace path
clippier publish /path/to/workspace
```

`clippier publish` ignores dev-dependencies when computing publish order so dev-dependency cycles do not block publication. It publishes from a temporary sanitized workspace copy that preserves package-relative paths, removes workspace dev-dependencies, resolves workspace dependency inheritance, and uses a temp-local Cargo target dir.

Real publishes **skip queue-wide Cargo preflight by default**. Each package's exact version is checked immediately before its upload; already-published versions are skipped without scanning the whole queue first. Manifest, category, dependency-availability, and purity checks run for the current pending upload. Cargo still packages each upload and honors `--verify`.

Real uploads show queue progress before each package and after completion, with
completed/total, published, already-published/skipped, dry-run, and remaining counts.
The same progress is repeated before rate-limit/network retry sleeps; retries do
not advance the queue. The denominator is the upload queue after any enabled
preflight filtering, and excludes `publish = false` packages.

Clippier's own registry GET requests retry connection/request failures, timeouts,
and transient HTTP 408/500/502/503/504 responses up to three times (1s, 2s, 4s),
separately from the 429 budget. Failed lookups never count as unpublished versions.
Exhaustion reports the URL and final cause; permanent HTTP errors are not retried.

Transient registry `config.json` connection failures and dependency-download transport
failures explicitly reported by Cargo as failing to prepare the package for upload
retry up to three times (1s, 2s, 4s). Ambiguous transport failures during an upload are not blindly
replayed; rerunning publication checks for the already-published version first.

Use `clippier publish --preflight` (or `clippier release publish --preflight`) to opt in to queue-wide safety checks. Set `[publish] preflight = true` in workspace `clippier.toml` or `$XDG_CONFIG_HOME/clippier/clippier.toml` (fallback: `~/.config/clippier/clippier.toml`) to opt in persistently:

```toml
[publish]
preflight = true # false by default
```

Precedence: CLI (`--preflight` / `--no-preflight`), `CLIPPIER_PUBLISH_PREFLIGHT=true|false`, workspace config, user config, built-in default. `clippier config show` reports the effective value and its origin. `--no-preflight` overrides configured opt-in for real uploads; **dry runs always preflight**, regardless of that setting.

Inherited workspace `readme` and `license-file` assets are copied into each staged
package with corrected paths; explicit member-local paths keep their original meaning.
Parallel dependency probes use atomically claimed, independent staging directories.

Dry runs and opted-in real publishes package the entire pending queue with Cargo and resolve dependencies without inherited lockfiles. Unpublished workspace dependencies are staged together using Cargo's native multi-package packaging; Cargo removes the versioned staging path links from packaged manifests. This catches missing or yanked transitive dependencies even when the source workspace lockfile still permits them. Source manifests and lockfiles are unchanged.

When enabled, preflight continues across **every pending package**, collecting manifest, category,
registry-availability, staging, and Cargo packaging failures before returning a nonzero exit status.

On interactive terminals, Cargo output is shown in a bounded live region using BMUX.
Successful compilation/packaging chatter is cleared; failed checks retain their complete
stdout and stderr above the final summary. Redirected output and `TERM=dumb` keep
ordinary live streaming without cursor manipulation. Resizing may retain the old live
region rather than risk erasing earlier failures. No raw mode or alternate screen is used.
Recognized transient Cargo transport failures are retried up to three times with
1s, 2s, and 4s backoff. Exhausted network checks are reported separately as
**not validated—network error**, not package failures. They still block uploads;
supplemental dependency probes are skipped because validation never completed.
Each package is checked in a separate temporary workspace with its pending dependency closure, so
one broken package does not prevent independent packages from being checked. No uploads start if
any preflight check fails. Use `--fail-fast` to stop after the first failure; this switch also works
with `clippier release publish` and with opted-in (non-dry-run) publication preflight. Uploads
still stop on the first upload failure.

```bash
clippier publish --dry-run             # Collect failures across the pending queue
clippier publish --dry-run --fail-fast # Stop after the first preflight failure
```

The final failure summary includes package names, Cargo diagnostics, validated/failed/unchecked
counts, and potentially blocked dependency checks. The concise completion summary is printed **after**
all diagnostics, ending with an explicit failed/no-uploads result. Repeated identical supplemental
probe errors are shown once with numbered references from other affected dependencies. Probes model
published registry requirements (not Git branches or source paths), retaining staging links only for
pending workspace packages; full-package Cargo checks remain authoritative.
This checks every package, but cannot promise
all errors inside one package: Cargo's resolver stops at its first error in each dependency graph.
Fixing a failed dependency can therefore expose further issues in dependent packages. Workspace
metadata or invalid/cyclic publish plans that prevent constructing the queue remain fatal.
Publication retries HTTP 429 responses up to `--rate-limit-retries` times (default: 3),
including Cargo's header-only `got 429` response format. Retry deadlines in crates.io's message
and `Retry-After` date/seconds headers are honored with a five-second safety margin. If no valid
retry instruction is available, Clippier waits one minute before retrying. Other failures are not
silently retried; exhausting the budget still reports a publication failure.

Clippier's own registry reads use a separate, paced transport (at most one request per second).
Version existence checks use the sparse registry index rather than the crates.io web API, and
purity downloads use `static.crates.io` directly. Positive version lookups and category results
are cached for the run; missing versions are not cached so post-upload polling stays fresh.
HTTP 429 responses on these reads honor actual `Retry-After` headers or server-message deadlines,
with the same safety margin and one-minute fallback. `--rate-limit-retries` also bounds these
retries. Exhaustion closes the request gate for the run instead of issuing another burst of
requests for the remaining packages.

Preflight first attempts one native `cargo package --workspace --no-verify` operation over the
pending queue. This stages the queue once and packages shared pending dependencies once, rather
than repeating every dependency closure. Cargo generates a separate lockfile for each archive;
this is not a feature-unified workspace build. Every archive lockfile is checked before crediting
batch success. If a lockfile is missing/unsupported or references a pending package outside the
original root's pending dependency closure, the batch is not credited and Clippier falls back to
fresh independent closure checks. Failed batches likewise fall back, so independent failures are
still collected without treating partially produced archives as successful checks.

With `--verify`, packaging/resolution must pass before independent compilation checks begin.
This gives resolver failures earlier, but deliberately retains the original per-root verification
contexts: batch success is not proof of identical compiler dependency selection. Verification can
therefore still repeat closure staging/packaging. `--fail-fast` and single-root queues retain the
original direct path; fail-fast preserves the first packaging or compilation failure. Purity
comparison remains separate because its lockfile/version-normalization policy differs.

After a package fails an independent check, Clippier runs **supplemental dependency diagnostics**
(unless `--fail-fast` is set). It resolves each normal/build dependency in isolation, including
optional and target-specific entries, and preserves aliases, source settings, explicit features,
and relevant default-feature forwarding. Pending workspace dependencies use the same native
staging mechanism. Identical probes are cached across packages for the current invocation;
repeated findings are reported once at their first occurrence. Uncached probes are deduplicated
before dispatch and run on at most four workers with independent temporary workspaces. Workers
share Cargo's existing cache (no duplicated Cargo homes or downloads), so registry locks can still
limit speedup. Registry-index fetches are also bounded to four workers, use a shared HTTP client,
and are cached by crate name. Queued-probe messages and findings retain manifest order regardless
of completion order. A per-package summary reports probe/cache/index counts and elapsed time.
Full-package checks remain sequential and `--fail-fast` still skips supplemental diagnostics.

Failed crates.io dependency probes are supplemented by registry-index checks for requirements
with no published matches or only yanked matches. Network/index failures are labeled unresolved,
not treated as proof of a missing version. Alternate registries and git/path sources still use
Cargo probes, but are not audited against crates.io. The index audit checks the direct requirement;
Cargo probe diagnostics can expose transitive failures. We do not enumerate every possible
transitive candidate version, which could incorrectly flag unused versions as blockers.

Reports distinguish full-package checks, additional dependency-probe failures, registry-index
findings, and unresolved checks. An isolated probe is diagnostic evidence only: it does not change
the source manifest, authorize publication, compile dependencies, or prove that dependencies work
together. Full-package Cargo checks remain authoritative. Multiple independent failures in one
package can now be exposed in a single run, but conflicts within a single dependency's graph may
still require another run after fixing its first failure.

Per-package validation still checks each dependency closure separately. With `--verify`,
preflight shares a fresh, run-scoped Cargo build directory (`CARGO_BUILD_BUILD_DIR`) so Cargo can
reuse compatible compiled dependencies across checks. Package staging, dependency resolution,
lockfiles and temporary registry selection remain independent; each archive is verified by Cargo.
The cache is removed when preflight finishes, including on errors, and never uses the checkout's
build artifacts. This optimization requires Cargo support for `build.build-dir`; older Cargo
versions may ignore it and retain the slower isolated builds. Upload-time verification is unchanged.

This retains normal Cargo cache semantics, not a clean rebuild of every dependency for every
package: build scripts must correctly declare their inputs. Each new preflight starts with an
empty build cache. Cargo may still rebuild when features, paths, toolchains or other inputs differ.

Compilation verification is opt-in: pass `--verify` (also with `--dry-run`) to compile packaged contents. Without it, preflight (when enabled) still runs packaging/resolution, but compilation is explicitly reported as not requested. JSON package reports include `packaging_validated` and `compilation_verified`. `clippier release publish --dry-run` uses the same preflight.

Cargo source replacements, path source overrides, and crates.io index overrides are rejected rather than allowing a mirror or patch to conceal a broken publish graph. Registry state can still change after validation; preflight is not a reservation of versions or an atomic multi-crate upload.

### Publish Purity and Shared Preferences

An already-published package can become **impure** when its local packageable contents change without a version bump. During a resumed publish, pending consumers would receive the original registry artifact rather than those local changes. Clippier checks the exact published versions needed by pending packages in the selected normal/build dependency closure and warns by default; it does not assume a content difference necessarily breaks a consumer. Already-published packages with no pending direct or transitive dependents are skipped without purity checks or warnings, even with `require-pure`.

```bash
# Warn about differences, but continue (the default)
clippier publish --purity warn

# Require matching published artifacts before uploading any pending packages
clippier publish --require-pure
clippier publish --dry-run --purity require-pure

# The same preference applies to release publication
clippier release publish --purity require-pure
```

Strict purity rejects both confirmed differences and checks whose result is unavailable. In warning mode, unavailable checks are reported as unknown rather than pure. Existing packaging, dependency, and release-preparation errors remain fatal regardless of purity policy. `--allow-dirty` controls Git cleanliness, and `--verify` controls compilation; neither disables purity assessment. Publication is not an atomic registry transaction, and completed uploads cannot be rolled back if a later race or error is discovered.

Configure preferences in the workspace-root `clippier.toml`, or use `$XDG_CONFIG_HOME/clippier/clippier.toml` for personal defaults. When `XDG_CONFIG_HOME` is unset or not absolute, the user file falls back to `$HOME/.config/clippier/clippier.toml`.

```toml
[publish]
purity = "require-pure" # "warn" by default
```

Precedence, highest first: explicit CLI/API options, `CLIPPIER_PUBLISH_PURITY`, workspace preferences, user preferences, built-in defaults. Settings merge individually. These are overridable preferences, not an administrative enforcement mechanism; pass an explicit policy in CI when required. Package-local files do not override workspace-wide publication policy. The user preference file does not inject CI steps, commands, or environment variables.

```bash
CLIPPIER_PUBLISH_PURITY=require-pure clippier publish
clippier config show --workspace .
clippier config show --workspace /path/to/workspace --output json
```

`config show` reports effective preference values and their sources, not unrelated configuration or credentials. Missing optional files are allowed; malformed files or invalid policy values are errors. `--purity warn` explicitly overrides an inherited strict preference; `--purity` and `--require-pure` cannot be combined.

Purity compares normalized Cargo package contents, not Git revisions or compressed archive bytes. Packaging metadata such as archive timestamps, `.cargo_vcs_info.json`, and `Cargo.toml.orig` does not establish impurity; effective manifests, source files, documentation, and build scripts do. Root `Cargo.lock` differences (including presence/absence) are reported separately through `lockfile_changed` and an informational note, and do not make dependency source purity impure or fail `--require-pure`. Dependency consumers resolve with their own lockfiles; the published lockfile can still matter for `cargo install --locked`. Nested lockfiles remain ordinary package content. Changes to excluded files are irrelevant. A matching artifact does not guarantee every downstream semver resolution or feature combination will work.

To resolve an impure release, publish a new version of the changed dependency and update consumers' requirements, or restore its local contents to the published version. Publishing the same version again cannot replace its registry artifact.

### Publish lockfile preferences

Publishing and purity comparison seed temporary staging from the workspace's local
`Cargo.lock` by default when it exists. Cargo may prune/rewrite it for the packaged
manifest; this is resolution input, **not** `--locked` and not a pin for downstream
library consumers. The source lockfile is never modified. Queue-wide preflight still
uses fresh resolution to detect missing/yanked requirements independently of locks.

```bash
clippier publish --use-lockfile false
clippier publish --require-lockfile-match true
clippier release publish --use-lockfile true --require-lockfile-match false
```

Both options accept explicit `true` or `false`, allowing inherited policies to be
overridden in either direction. Precedence is CLI/API > environment > workspace
`clippier.toml` > `$XDG_CONFIG_HOME/clippier/clippier.toml` (or
`~/.config/clippier/clippier.toml`) > defaults. Environment variables:
`CLIPPIER_PUBLISH_USE_LOCKFILE` and `CLIPPIER_PUBLISH_REQUIRE_LOCKFILE_MATCH`.
`clippier config show` reports effective values and their origins.

```toml
[publish]
use_lockfile = true
require_lockfile_match = false
```

Lockfile comparison ignores comments, formatting, package/dependency entry ordering,
and lockfile encoding version. Versions, sources, checksums, dependency edges, and
other fields remain significant. Missing versus present lockfiles differ; malformed
content falls back to exact comparison. `require_lockfile_match = true` independently
blocks differences or unknown comparisons, including skipped published packages,
without treating them as source impurity. Default behavior remains informational.

### Bump Cargo Workspace Versions

Bump or set workspace package versions and internal path dependency requirements together:

```bash
# Preview a patch bump from the current directory
clippier version bump patch --dry-run

# Bump all workspace packages from 0.2.0 to 0.3.0
clippier version bump minor

# Set an exact version
clippier version set 0.3.0

# Create or increment a prerelease suffix
clippier version bump prerelease --pre alpha
```

For workspaces that use `[workspace.package].version`, whole-workspace bumps update the workspace version and matching internal `[workspace.dependencies]` path dependency versions. Partial package bumps are rejected when selected packages inherit the shared workspace version, preventing accidental split-version workspaces.

### Workspace Dependencies

Find all workspace dependencies for a package:

```bash
clippier workspace-deps /path/to/workspace package-name --format json
```

Include specific features:

```bash
clippier workspace-deps /path/to/workspace package-name \
  --features "feature1,feature2" \
  --format text
```

#### All Potential Dependencies Mode

Include all potential workspace dependencies (useful for Docker builds):

```bash
clippier workspace-deps /path/to/workspace package-name \
  --all-potential-deps \
  --format json
```

This mode includes all workspace dependencies regardless of feature activation, ensuring Docker builds have access to all required packages for build compatibility.

### Generate Dockerfile

Automatically generate optimized multi-stage Dockerfiles:

```bash
clippier generate-dockerfile /path/to/workspace target-package \
  --features "feature1,feature2" \
  --output ./Dockerfile \
  --base-image rust:1-bookworm \
  --final-image debian:bookworm-slim \
  --build-args "--release" \
  --generate-dockerignore true
```

The generated Dockerfiles include:

- Multi-stage builds for optimized layer caching
- Automatic system dependency detection from `clippier.toml` files
- Workspace member optimization
- Build artifact caching
- Runtime dependency installation

### Affected Packages Analysis

Determine which packages are affected by file changes:

```bash
clippier affected-packages /path/to/workspace \
  --changed-files "src/lib.rs,Cargo.toml,packages/server/src/main.rs" \
  --target-package server \
  --output json
```

#### Enhanced Git-Based Analysis (Requires git-diff feature)

Analyze impact including external dependency changes from Cargo.lock:

```bash
clippier affected-packages /path/to/workspace \
  --changed-files "Cargo.lock,src/lib.rs,packages/server/src/main.rs" \
  --git-base "origin/main" \
  --git-head "HEAD" \
  --output json
```

This enhanced mode:

- Detects changes in external dependencies by analyzing lockfile diff (Cargo.lock, pnpm-lock.yaml, package-lock.json, bun.lock)
- Maps external dependency changes to affected workspace packages
- Provides comprehensive impact analysis for both internal and external changes
- Works with both Cargo and Node.js workspaces

#### Node.js Workspaces

```bash
# Analyze affected packages in a Node.js monorepo
clippier affected-packages /path/to/workspace \
  --workspace-type node \
  --changed-files "pnpm-lock.yaml,packages/api/src/index.ts" \
  --git-base "origin/main" \
  --git-head "HEAD" \
  --output json
```

### Feature Propagation Validation

Validate that features are correctly propagated across workspace dependencies to ensure consistent builds and prevent feature-related compilation failures:

```bash
# Quick validation of fail-on-warnings feature
clippier validate-feature-propagation . --features "fail-on-warnings"

# Auto-detect and validate all matching features
clippier validate-feature-propagation . --output json

# Validate specific packages only
clippier validate-feature-propagation . --workspace-only --features "fail-on-warnings"
```

The feature validator ensures that when a package depends on another workspace package that has a specific feature, that feature is correctly propagated. This prevents build failures where features are inconsistently enabled across the dependency graph.

#### Common Use Cases

**Validate fail-on-warnings propagation:**

```bash
clippier validate-feature-propagation . --features "fail-on-warnings"
```

**Auto-detect features that need propagation:**

```bash
# Automatically finds features that exist in multiple packages
clippier validate-feature-propagation . --workspace-only
```

**CI/CD Integration:**

```bash
clippier validate-feature-propagation . \
  --features "fail-on-warnings" \
  --output json
```

**Get detailed JSON report:**

```bash
clippier validate-feature-propagation . \
  --features "fail-on-warnings,std,async" \
  --workspace-only \
  --output json > validation-report.json
```

#### Understanding Validation Results

The validator provides clear feedback about feature propagation issues:

**Successful validation:**

```
✅ All packages correctly propagate features!
Total packages checked: 147
Valid packages: 147
```

**Validation with errors:**

```
❌ Found 2 packages with incorrect feature propagation:

📦 Package: moosicbox_server
  Feature: fail-on-warnings
    Missing propagations:
      - moosicbox_tcp/fail-on-warnings (Dependency 'moosicbox_tcp' has feature but it's not propagated)
```

#### Error Types and Meanings

The validator detects two types of issues:

**Missing Propagations:**

- A dependency has a feature but it's not propagated
- Example: `pkg_a` depends on `pkg_b` which has `fail-on-warnings`, but `pkg_a` doesn't propagate it
- Fix: Add `"pkg_b/fail-on-warnings"` to the feature definition in `pkg_a`

**Incorrect Propagations:**

- A feature is propagated to a non-existent dependency or feature
- Example: `pkg_a` propagates `pkg_b/feature` but `pkg_b` doesn't have `feature`
- Fix: Remove the incorrect propagation or add the missing feature to the dependency

**Optional Dependencies:**
The validator correctly handles optional dependencies using the `?` syntax:

- `dep?/feature` - Propagates feature only when the optional dependency is activated
- Required for dependencies marked with `optional = true` in Cargo.toml

#### Overriding Validation Errors

Sometimes you need to suppress specific validation errors on a case-by-case basis. Clippier supports three methods for overriding validation failures, with clear precedence rules:

**Override Precedence (Highest to Lowest):**

1. CLI arguments (temporary overrides for testing)
2. Package-level `clippier.toml` (package-specific configuration)
3. Package-level `Cargo.toml` metadata (inline configuration)
4. Workspace-level `clippier.toml` (workspace-wide defaults)

**CLI Overrides (Quick Testing):**

```bash
# Allow a specific missing propagation
clippier validate-feature-propagation . \
  --features "fail-on-warnings" \
  --allow-missing "server:fail-on-warnings:legacy_dep"

# Allow missing propagation for all packages
clippier validate-feature-propagation . \
  --allow-missing "fail-on-warnings:legacy_dep"

# Ignore specific packages entirely
clippier validate-feature-propagation . \
  --ignore-package "experimental_*" \
  --ignore-package "wip_module"

# Ignore specific features globally
clippier validate-feature-propagation . \
  --ignore-feature "unstable-*"
```

**Package-Level clippier.toml (Recommended for Persistent Overrides):**

```toml
# packages/server/clippier.toml
[feature-validation]
[[feature-validation.override]]
feature = "fail-on-warnings"
dependency = "legacy_tcp"
type = "allow-missing"
reason = "Legacy dependency doesn't support fail-on-warnings - tracked in #123"
expires = "2025-12-31"

[[feature-validation.override]]
feature = "async-*"
dependency = "sync_util"
type = "allow-missing"
reason = "Utility crate is intentionally synchronous"
```

**Workspace-Level clippier.toml (Workspace-Wide Policies):**

```toml
# {workspace_root}/clippier.toml
[feature-validation]
[[feature-validation.override]]
feature = "*"
dependency = "external_vendor_*"
type = "allow-missing"
reason = "Vendor dependencies don't follow our feature conventions"
```

**Package Cargo.toml Metadata (Inline Configuration):**

```toml
# packages/server/Cargo.toml
[package.metadata.clippier.feature-validation]
[[package.metadata.clippier.feature-validation.override]]
feature = "fail-on-warnings"
dependency = "some_dep"
type = "allow-missing"
reason = "Dependency issue tracked in #456"
```

**Override Types:**

- `allow-missing` - Allow a specific missing propagation
- `allow-incorrect` - Allow a specific incorrect propagation
- `suppress` - Suppress all validation for matching cases

**Wildcard Support:**

Overrides support wildcard patterns for flexible matching:

```toml
[[feature-validation.override]]
feature = "async-*"        # Matches async-io, async-runtime, etc.
dependency = "*_sync"      # Matches util_sync, core_sync, etc.
type = "allow-missing"
reason = "Sync dependencies don't support async features"
```

**Expiration Dates:**

Add expiration dates to temporary overrides to ensure they're revisited:

```toml
[[feature-validation.override]]
feature = "fail-on-warnings"
dependency = "legacy_dep"
type = "allow-missing"
reason = "Migration in progress"
expires = "2025-12-31"  # RFC 3339 or YYYY-MM-DD format
```

**Output with Overrides:**

When overrides are applied, the validation output includes a summary:

```
🔍 Feature Propagation Validation Results
=========================================
Total packages checked: 147
Valid packages: 147

📋 Override Summary:
  Applied: 3 overrides
    - cli: 1
    - package-clippier-toml: 2

🔕 Overridden Errors (3):
  📦 server:fail-on-warnings:legacy_tcp
    Reason: Legacy dependency migration in progress
    Source: PackageClippierToml
    Expires: 2025-12-31

✅ All packages correctly propagate features (with 3 overrides)!
```

**Advanced Override Options:**

```bash
# Fail if any overrides have expired
clippier validate-feature-propagation . \
  --fail-on-expired

# Show detailed override information
clippier validate-feature-propagation . \
  --verbose-overrides
```

#### Parent Package Validation

Parent packages are packages that aggregate and re-export features from their workspace dependencies. The validator can ensure that parent packages correctly expose all features from their dependencies with appropriate naming conventions.

**What is a Parent Package?**

A parent package typically:

- Depends on multiple workspace packages
- Re-exports features from those dependencies using a prefix pattern
- Acts as a facade for a subsystem of the workspace

For example, if `moosicbox_app` depends on `moosicbox_audio` which has features `mp3`, `flac`, and `aac`, the parent should expose them as `audio-mp3`, `audio-flac`, and `audio-aac`.

**CLI Usage:**

```bash
# Validate specific packages as parent packages
clippier validate-feature-propagation . \
  --parent-packages "moosicbox_app,moosicbox_server"

# Limit depth of dependency chain checking
clippier validate-feature-propagation . \
  --parent-packages "moosicbox_app" \
  --parent-depth 2

# Skip additional features during parent validation
clippier validate-feature-propagation . \
  --parent-packages "moosicbox_app" \
  --parent-skip-features "unstable,experimental"

# Override prefix for specific dependencies
clippier validate-feature-propagation . \
  --parent-packages "moosicbox_app" \
  --parent-prefix "moosicbox_audio:audio" \
  --parent-prefix "moosicbox_video:vid"

# Disable loading parent config from clippier.toml
clippier validate-feature-propagation . \
  --parent-packages "moosicbox_app" \
  --no-parent-config
```

**Package-Level Configuration (clippier.toml):**

```toml
# packages/moosicbox_app/clippier.toml
[feature-validation]

# Declare this package as a parent package
[feature-validation.parent]
enabled = true
depth = 2  # Only check direct deps and their deps (optional)
skip-features = ["internal-*", "test-*"]  # Additional features to skip

# Override prefixes for specific dependencies
[[feature-validation.parent.prefix]]
dependency = "moosicbox_audio"
prefix = "audio"

[[feature-validation.parent.prefix]]
dependency = "moosicbox_video"
prefix = "video"
```

**Workspace-Level Configuration (clippier.toml):**

```toml
# {workspace_root}/clippier.toml
[feature-validation]

# Declare parent packages at workspace level
[[feature-validation.parent-packages]]
package = "moosicbox_app"
depth = 2

[[feature-validation.parent-packages]]
package = "moosicbox_server"

# Global prefix overrides
[[feature-validation.parent-prefix]]
dependency = "moosicbox_audio"
prefix = "audio"
```

**Understanding Prefix Inference:**

By default, the validator infers the prefix from the dependency name:

- `moosicbox_audio` → `audio`
- `switchy_database` → `database`
- `my_lib` → `lib`

The prefix is derived by taking the last segment after underscores. You can override this with explicit prefix configuration.

**Validation Output:**

```
🔍 Feature Propagation Validation Results
=========================================
Total packages checked: 147
Valid packages: 147

📦 Parent Package Validation
=============================

📦 Package: moosicbox_app
  Dependencies checked: 5
  Features checked: 42
  Features correctly exposed: 40

  ❌ Missing Feature Exposures:
    Dependency: moosicbox_audio
      Feature: experimental-codec
      Expected parent feature: audio-experimental-codec
      Expected propagation: moosicbox_audio?/experimental-codec
      Depth: 1

    Dependency: moosicbox_video (via moosicbox_media)
      Feature: av1
      Expected parent feature: video-av1
      Expected propagation: moosicbox_video?/av1
      Depth: 2
      Chain: moosicbox_app -> moosicbox_media -> moosicbox_video
```

**Parent Validation Options:**

| Option                   | Description                                           | Default             |
| ------------------------ | ----------------------------------------------------- | ------------------- |
| `--parent-packages`      | Packages to validate as parent packages               | From config         |
| `--parent-depth`         | Max depth for nested dependency checking (None = all) | None (unlimited)    |
| `--parent-skip-features` | Additional features to skip                           | `["default", "_*"]` |
| `--parent-prefix`        | Override prefix for dependencies (`dep:prefix`)       | Auto-inferred       |
| `--no-parent-config`     | Disable loading parent config from clippier.toml      | false               |

### Check Command (Linting)

Run all available linters in your workspace with automatic tool detection:

```bash
# Run all detected linters
clippier check

# Run in a specific directory
clippier check --working-dir /path/to/project

# Run only specific tools
clippier check --tools "clippy,eslint"

# List available tools without running them
clippier check --list

# Include execution metadata in JSON output (`cargo` / `binary` / `runner`)
clippier check --list --output json

# Require specific tools (fail if not installed)
clippier check --required "clippy,prettier"

# Skip specific tools
clippier check --skip "shellcheck"

# JSON output for CI integration
clippier check --output json
```

`check`/`fmt` also load default tool settings from a `clippier.toml` in the working directory:

```toml
[runner]
skip = ["gofmt"]
required = ["rustfmt", "taplo"]
# Automatic execution is installed-only. These acquisition-capable fallbacks
# must be explicitly enabled when desired.
runner-fallback = false
nix-fallback = false
biome-use-editorconfig = true
biome-use-vcs-ignore = true

[runner.scope]
# Evidence-backed dependency/cache/build profiles are enabled by default.
automatic-excludes = true
# disable-profiles = ["node"]
exclude = [
    "/vendor/checkouts/**",
]

[runner.tools.prettier]
mode = "auto" # "auto" (default), "enabled", or "disabled"
capabilities = ["format"]
include = ["docs/**"]
exclude = ["docs/generated/**"]
format-extensions = ["md", "mdx"]
format-order = 20
# executable = "./node_modules/.bin/prettier"

[runner.tools.dprint]
mode = "enabled"
capabilities = ["format"]
format-extensions = ["md", "mdx"]
format-order = 10

[[runner.overlap-warning-suppress]]
capability = "format"
tools = ["biome", "prettier"]
extensions = ["md", "mdx"]
```

CLI values are additive: `--skip` and `--required` are merged with config values.
Automatic planning considers native configuration, manifests, and relevant files,
but executes only explicitly configured, project-local, or `PATH`-available
binaries. Missing relevant tools are reported and skipped; Clippier never enables
package-manager or Nix acquisition implicitly. Existing repositories that relied
on the old fallback behavior must explicitly set `runner-fallback = true` or
`nix-fallback = true`.

`runner.scope.exclude` defines paths that no file-oriented runner tool may
process. Patterns are based on the directory containing `clippier.toml`; a
leading `/` anchors a pattern to that directory. Evidence-backed ecosystem
profiles also exclude dependency, cache, generated, and build trees by default.
Set `automatic-excludes = false` to disable every profile, or list individual
profile names in `disable-profiles`. Tool-specific configuration lives under
`[runner.tools.<tool-id>]` and can add narrower includes and exclusions.

### Native file selection

`fmt` and file-oriented `check` operations intersect native tool includes and
excludes with Clippier's global and per-tool policies before binary probing or
execution. Native rules remain tool- and operation-specific: a Prettier exclusion
does not hide Taplo work, and a formatter exclusion does not automatically apply
to linting. Native inclusions cannot override Clippier's global/VCS boundaries.
Ignoring a file in its automatically selected formatter does not transfer it to
a fallback formatter.

| Integration         | Selection resolved by Clippier                                                                                                                                                  |
| ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Prettier            | Effective ignore files, gitignore patterns and negation; explicit `--ignore-path` replaces the native default ignore-file list.                                                 |
| Taplo               | Invocation-relative top-level `include`/`exclude`; missing includes and `include = []` remain distinct. Rule selectors still belong to Taplo's formatting/schema configuration. |
| Rustfmt             | Ancestor configuration and native `ignore` on a verified supporting nightly formatter. Stable/beta ignores remain inactive, with a diagnostic.                                  |
| Biome               | Supported static `files.includes` and operation-specific includes. Unsupported pattern/configuration constructs are reported rather than approximated.                          |
| Dprint              | Supported static includes/excludes; negated excludes, inheritance, and unsupported CLI selection overrides are explicitly delegated.                                            |
| Ruff                | Static include/exclude/extend rules and distinct lint/format exclusions. Unsupported inheritance or ambiguous nested ownership fails explicitly.                                |
| Black               | Static include/exclude/extend/force regex selection. Unsupported Python regex constructs fail explicitly.                                                                       |
| Other catalog tools | Native selection remains delegated and is identified in scope diagnostics; this is not a claim of complete native selection support.                                            |

For Ruff and Black, Clippier enforces recursive-selection intent even though it
passes explicit files to the subprocess; native explicit-file commands can
otherwise bypass discovery exclusions. Formatting settings remain native.
Repository-wide Cargo/Clippy operations are not confined by these file selectors.

Native configuration is shared across operation views and checked for changes
before execution. JSON results expose support/provenance messages under
`plan.inventory.native_scope`. Unsupported rules do not grant permission to
silently skip files. Clippier retains its existing VCS inventory boundary, so a
native re-inclusion cannot recover content outside that boundary.

Traversal pruning is conservative: explicit tool inventories prune native-ignored
directories only when every relevant consumer proves the subtree unnecessary.
Automatic discovery retains tool/configuration evidence; unknown or nested-rule
behavior prevents pruning. File filtering still avoids unnecessary binary reads
and process arguments when pruning cannot safely be proved.

When multiple automatic formatters support an extension, Clippier assigns one
deterministic owner using evidence strength and catalog priority. Explicit
`format-order` values instead create an ordered formatter pipeline and may
intentionally assign the same extension to multiple tools. Such overlaps warn
unless a verified catalog relationship or an `overlap-warning-suppress` rule
covers them; warnings never prevent configured execution. Linters remain
additive.

The `check` command uses the catalog rather than a fixed language list. The
supported-tools table below is authoritative for capabilities and activation
signals; `clippier check --list --output json` reports the current repository's
relevance, availability, execution mode, evidence, coverage, and exclusions.
Typical automatic selections include:

- **Rust**: `clippy`, plus formatter check modes from `rustfmt` and `taplo`
- **Web**: configured `eslint`, `biome`, `prettier`, or `dprint`
- **Python**: `ruff` and `black` from Python manifests/native config
- **Go and Shell**: `gofmt`, configured `shfmt`, and configured `shellcheck`
- **Markdown/YAML and additional ecosystems**: configured catalog integrations
  whose signals and installed executables are present

Tools without an explicit formatter order run in parallel. Explicit ordered
formatter pipelines run sequentially in configured order.

### Fmt Command (Formatting)

Run all available formatters to fix formatting issues:

```bash
# Format staged, unstaged, renamed, and untracked Git files (default)
clippier fmt

# Check changed files without modifying them
clippier fmt --check

# Format files changed on the current branch since its merge base, plus local changes
clippier fmt --scope branch --git-base origin/main

# Preserve the previous recursive/all-files behavior
clippier fmt --scope all

# Run in a specific directory (Git selections are restricted to this subtree)
clippier fmt --working-dir /path/to/project

# Run only specific formatters
clippier fmt --tools "rustfmt,prettier"

# List available formatters without running them
clippier fmt --list

# Include execution metadata in JSON output (`cargo` / `binary` / `runner`)
clippier fmt --list --output json

# Require specific formatters (fail if not installed)
clippier fmt --required "rustfmt"

# Skip specific formatters
clippier fmt --skip "gofmt"

# JSON output for CI integration
clippier fmt --output json
```

The default `changed` scope gets its candidates from Git and includes staged,
unstaged, renamed, and non-ignored untracked files. Deleted files are skipped,
and rename destinations are formatted. A clean repository is a successful
no-op. Outside a Git repository, the default scope prints a warning and falls
back to `all`.

Configure the default behavior in `clippier.toml`:

```toml
[runner.format]
scope = "all" # "changed" (default), "branch", or "all"
# git-base = "origin/main" # required for branch scope
```

CLI values override `[runner.format]`. Branch scope uses the merge base of the
configured base and `HEAD`, then unions those committed paths with current local
changes. Clippier does not fetch missing refs; an invalid or missing branch base
is an error.

The `fmt` command automatically detects and runs:

- **Rust**: `cargo fmt`
- **TOML**: `taplo fmt`
- **JavaScript/TypeScript**: `biome format --write`
- **Markdown/MDX**: `clippier_md fmt`
- **YAML**: `dprint fmt`
- **Python**: `ruff format`, `black`
- **Go**: `gofmt -w`
- **Shell**: `shfmt -w`

By default, `fmt` auto-selects tools based on manifest/config files in the working directory:

- `Cargo.toml` -> `rustfmt`, `taplo`
- `package.json` -> `biome`
- `pyproject.toml`, `requirements.txt`, or `setup.py` -> `ruff`, `black`
- `go.mod` -> `gofmt`
- `taplo.toml` -> `taplo`
- `.shfmt.conf` -> `shfmt`
- `dprint.json`/`dprint.jsonc` -> `dprint`
- workspace includes `packages/clippier/md/Cargo.toml` -> `clippier_md`

Clippier only selects and runs tools that are already installed; it never installs tools or modifies your system environment.

Tool resolution precedence (for `prettier`, `biome`, `eslint`, `dprint`, `remark`, and `clippier_md`) is:

1. CLI `--tool-path key=value` override
2. Configured path in `runner.executables.<tool>`
3. `node_modules/.bin/<tool>` in the working directory or ancestors
4. Standalone `<tool>` in PATH
5. Explicitly enabled package-manager/Nix fallback: `bunx`, then `pnpm dlx`, then `npx --yes`, or configured Nix packages

Runner and Nix fallbacks are disabled by default. Enable `runner-fallback = true`
or `nix-fallback = true` in `[runner]` only when ephemeral acquisition is
intentional. `--no-runner-fallback` can disable a configured runner fallback for
a command.
Prettier is invoked with `--ignore-unknown` for unsupported file types. Use `.prettierignore` for parser-supported files you want excluded from formatting.
`clippier_md` provides native strict check behavior for markdown in `fmt --check`
and is the default markdown formatter in this workspace. Both entry points use
the same formatter library:

- `clippier-md fmt ...`: lightweight standalone Markdown-only executable.
- `clippier md fmt ...`: Markdown functionality bundled into full Clippier.

The general `clippier fmt` runner prefers an explicit executable override, then
`clippier-md` in `PATH`, then falls back to the bundled library in-process.
No Cargo workspace, subprocess recursion, or separate formatter installation is
required for the bundled fallback. Its inventory execution mode is `builtin`.
The tool ID remains `clippier_md`; executable overrides use that ID (for example,
`--tool-path clippier_md=/path/to/clippier-md`). Build just the standalone binary
with `cargo build -p clippier_md --release`, or full Clippier with
`cargo build -p clippier --release`.

Bundled Markdown support is controlled by Clippier's default-enabled `md` feature.
To omit the library, `clippier md` command, and in-process fallback, build with
`--no-default-features` and opt into the other features you need (for example,
`cargo build -p clippier --no-default-features --features format,check`).
External `clippier-md` executable support remains available in the tool runner
without `md`. Enable just the bundled Markdown command with
`cargo build -p clippier --no-default-features --features md`.

When both `biome` and `prettier` are explicitly selected, clippier emits overlap warnings when they can target the same extensions.
Overlap warnings are computed dynamically from files currently present in the working directory plus relevant tool config filters (`biome.json` `files.includes` and `.prettierignore`).

Suppress overlap warnings with pair-specific config rules (case-insensitive tool/extension matching):

```toml
[runner]

[[runner.overlap-warning-suppress]]
capability = "format"
tools = ["biome", "prettier"]
extensions = ["md", "mdx"]
```

Use `extensions = []` (or omit `extensions`) to suppress all overlap warnings for a pair/capability.

Biome uses `.editorconfig` by default (`--use-editorconfig=true`). You can opt out via config (`tools.biome-use-editorconfig = false`) or CLI (`--no-biome-use-editorconfig`).

Biome also uses VCS ignore semantics by default (`--vcs-enabled=true --vcs-use-ignore-file=true --vcs-root <working-dir>`). You can opt out via config (`tools.biome-use-vcs-ignore = false`) or CLI (`--no-biome-use-vcs-ignore`).

Precedence for tool selection is:

1. `--tools` (explicit tool list)
2. Auto-detected manifest/config defaults
3. CLI/config `required`
4. `skip`

When a tool appears in both `required` and `skip`, `skip` wins. When a tool appears in both `--tools` and `skip`, `--tools` wins.

Color behavior for tool output:

- `--color auto` follows terminal detection
- `--color always` forces colors in child tool output
- `--color never` disables colors in child tool output
- For `--output json` with `--color auto`, clippier disables colors to keep JSON payloads clean

TUI behavior for tool output:

- In interactive terminals, `check` and `fmt` auto-enable a live pane TUI while tools are running
- Live output defaults to a compact inline view: each tool keeps a status/name header and its latest output line, including after completion. Full output remains available in failure diagnostics. On short terminals, use Tab to switch pages.
- Binary/encrypted files are excluded from file-oriented `fmt` and `check` execution by default. After tool scopes and Git selection, each unique candidate is probed once in 512-byte chunks, stopping early for binary content and reading at most 8,193 bytes. The probe checks NUL bytes, invalid UTF-8, and known encrypted-file headers; BOM-marked UTF-16/32 is validated as text. Unreadable candidates report an error. Discovery itself does not probe contents, so manifest/configuration facts remain available. JSON inventory diagnostics include probe count, bytes read, exclusions, and elapsed microseconds. This is a bounded heuristic, not full-file validation, and does not control independent traversal by repository-wide native tools.
  Use `--include-binary` for a single invocation, or set `exclude-binary = false` under `[runner.scope]` in `clippier.toml` to opt out.
- Use `--tui-fullscreen` to select the existing alternate-screen pane view.
- Use `--no-tui` to disable live rendering and keep non-interactive streaming behavior
- Pane output renders ANSI SGR colors/styles from tool output directly in the TUI
- Carriage-return updates (progress/spinner style output) are rendered as in-place line updates in focused panes
- Pane titles show `updating` while recent carriage-return updates are active
- Press `q` or `Ctrl-C` while TUI is visible to close only the TUI view
- Use `Tab`/`Shift+Tab` (or left/right arrows) to switch focused pane; use `j`/`k`, up/down, page up/down, home/end to scroll focused output
- After the TUI view closes, pressing `Ctrl-C` cancels running tools and exits clippier
- After tools complete, clippier exits the TUI and prints full sectioned raw output as usual

#### Supported Tools

| Tool           | Language/Format         | Capabilities | Detection                                                                                 |
| -------------- | ----------------------- | ------------ | ----------------------------------------------------------------------------------------- |
| `rustfmt`      | Rust                    | Format       | `cargo` in PATH                                                                           |
| `clippy`       | Rust                    | Lint         | `cargo` in PATH                                                                           |
| `taplo`        | TOML                    | Format, Lint | `taplo` binary                                                                            |
| `prettier`     | JS/TS/JSON/MD/YAML/etc. | Format       | Native Prettier config or `package.json#prettier`; installed explicit/local/PATH binary   |
| `biome`        | JS/TS/JSON/CSS/etc.     | Format       | `biome.json`/`biome.jsonc` or `package.json`; installed explicit/local/PATH binary        |
| `eslint`       | JS/TS                   | Lint         | ESLint flat/legacy config; installed explicit/local/PATH binary                           |
| `dprint`       | Multi-language          | Format, Lint | `dprint.json`/`dprint.jsonc`; installed explicit/local/PATH binary                        |
| `clippier_md`  | Markdown/MDX            | Format       | Explicit/PATH `clippier-md` binary, otherwise bundled library                             |
| `remark`       | Markdown/MDX            | Format       | Native remark config; installed explicit/local/PATH binary                                |
| `mdformat`     | Markdown                | Format       | `.mdformat.toml`, `pyproject.toml#tool.mdformat`, or Markdown content; installed binary   |
| `yamlfmt`      | YAML                    | Format       | `.yamlfmt`/`yamlfmt.yml`/`yamlfmt.yaml`; installed binary                                 |
| `ruff`         | Python                  | Format, Lint | Python manifest or Ruff config; installed explicit/PATH binary                            |
| `black`        | Python                  | Format       | Python manifest, `.black`, or `pyproject.toml#tool.black`; installed explicit/PATH binary |
| `gofmt`        | Go                      | Format       | `go.mod`; installed explicit/PATH binary                                                  |
| `shfmt`        | Shell                   | Format       | `.shfmt.conf`; installed explicit/PATH binary                                             |
| `shellcheck`   | Shell                   | Lint         | `.shellcheckrc`; installed explicit/PATH binary                                           |
| `clang-format` | C/C++/Objective-C       | Format       | `.clang-format`/`_clang-format`; installed explicit/PATH binary                           |
| `clang-tidy`   | C/C++                   | Lint         | `compile_commands.json` or `.clang-tidy`; installed explicit/PATH binary                  |
| `stylua`       | Lua/Luau                | Format       | `stylua.toml`/`.stylua.toml`; installed explicit/PATH binary                              |
| `luacheck`     | Lua                     | Lint         | `.luacheckrc`; installed explicit/PATH binary                                             |
| `alejandra`    | Nix                     | Format       | `flake.nix`; installed explicit/PATH binary                                               |
| `statix`       | Nix                     | Lint         | `flake.nix` or `statix.toml`; installed explicit/PATH binary                              |
| `terraform`    | Terraform               | Format, Lint | `.terraform.lock.hcl`; installed explicit/PATH binary                                     |
| `tofu`         | OpenTofu                | Format, Lint | `.terraform.lock.hcl`; installed explicit/PATH binary                                     |
| `nixfmt`       | Nix                     | Format       | `.nix` files or `flake.nix`; preferred Nix formatter                                      |
| `deadnix`      | Nix                     | Lint         | `flake.nix`; checks unused bindings without editing                                       |
| `deno`         | JS/TS/JSON/Markdown     | Format, Lint | `deno.json`/`deno.jsonc`; lint coverage is JS/TS                                          |
| `yamllint`     | YAML                    | Lint         | `.yamllint`, `.yamllint.yaml`, `.yamllint.yml`                                            |
| `stylelint`    | CSS/SCSS/Less           | Lint         | Native Stylelint config or `package.json#stylelint`; local Node binary supported          |
| `markdownlint` | Markdown                | Lint         | Native markdownlint config; `markdownlint-cli` Node package                               |
| `mypy`         | Python                  | Lint         | `mypy.ini`, `.mypy.ini`, or `pyproject.toml#tool.mypy`                                    |
| `pylint`       | Python                  | Lint         | `.pylintrc`, `pylintrc`, or `pyproject.toml#tool.pylint`                                  |

Every automatic integration uses cataloged signals, capabilities, default
coverage, and ownership priority. File coverage is the catalog extension set
shown by `check --list --output json` or `fmt --list --output json`, with native
configuration probes narrowing it where supported. Executable resolution is an
explicit per-tool override, then a project-local executable where the ecosystem
supports one, then `PATH`. Cargo-backed tools use their cataloged Cargo adapter.
Tools with no safe ecosystem-wide convention require native configuration
evidence. Missing relevant tools are reported but never acquired. Package-runner
and Nix acquisition modes appear only when explicitly enabled in `[runner]`;
the list output reports the resulting execution mode.

#### Output Format (JSON)

```json
{
    "success": false,
    "total": 4,
    "passed": 3,
    "failed": 1,
    "duration_ms": 2345,
    "results": [
        {
            "name": "rustfmt",
            "display_name": "Rust Formatter",
            "success": true,
            "exit_code": 0,
            "duration_ms": 1234
        },
        {
            "name": "clippy",
            "display_name": "Rust Linter",
            "success": false,
            "exit_code": 1,
            "duration_ms": 567,
            "stderr": "error: unused variable..."
        }
    ]
}
```

#### CI Integration Example

```yaml
name: Lint & Format Check
on: [push, pull_request]

jobs:
    check:
        runs-on: ubuntu-latest
        steps:
            - uses: actions/checkout@v4

            - name: Install tools
              run: |
                  cargo install clippier taplo-cli
                  npm install -g prettier

            - name: Check formatting
              run: clippier fmt --check --scope all

            - name: Run linters
              run: clippier check
```

### Docker Deployment

Generate production-ready Dockerfiles with comprehensive dependency analysis:

```bash
# Generate Dockerfile for server package with all potential dependencies
clippier generate-dockerfile . server \
  --features "production,postgres" \
  --output docker/Dockerfile.server \
  --build-args "--release --locked"
```

### Change Impact Analysis

Determine test scope based on changed files and external dependencies:

```bash
# Find affected packages from git changes including external deps
CHANGED=$(git diff --name-only HEAD~1)
clippier affected-packages . \
  --changed-files "$CHANGED" \
  --git-base "HEAD~1" \
  --git-head "HEAD" \
  --output json
```

### Smart Workspace Dependency Management

Analyze workspace dependencies with different levels of detail:

```bash
# Get minimal dependencies for current features
clippier workspace-deps . my-package --features "default,feature1"

# Get all potential dependencies for Docker builds
clippier workspace-deps . my-package --all-potential-deps --format json
```

### Workspace Toolchains

Aggregate toolchains and dependencies from all workspace packages for CI setup:

```bash
# Get aggregated toolchain information for CI setup
clippier workspace-toolchains . --os ubuntu --output json
```

This command scans all packages in the workspace and collects their toolchains, dependencies, CI steps, and environment variables for the specified OS. Useful for workspace-level CI setup.

**Output format:**

```json
{
    "dependencies": ["sudo apt-get install -y libssl-dev"],
    "toolchains": ["cargo-deny", "taplo"],
    "ci_steps": ["cargo fmt --check"],
    "env": { "RUST_BACKTRACE": "1" },
    "nightly_packages": ["experimental_package"],
    "git_submodules": false
}
```

## Command Line Options

### Common Command Options

These options are shared across multiple subcommands (they are not top-level global flags).

| Option             | Description                                                           |
| ------------------ | --------------------------------------------------------------------- |
| `--output`         | Output format: `json`, `raw`                                          |
| `--workspace-type` | Workspace type to use: `cargo`, `node` (auto-detect if not specified) |

### Features Command Options

`features --max-parallel` merges only entries whose package, path, OS, environment,
required features, toolchains, and other non-feature metadata match. Merging never
truncates feature coverage and respects `--chunked`; empty-feature runs remain
separate. If those constraints make the requested limit impossible, Clippier
returns an error. Increase the job/chunk limit or select fewer packages instead
of relying on cross-package merging.

#### Lossless CI scheduling

For CI runner limits, use case stacking instead of feature-union compaction:

```bash
clippier features . --chunked 15 --spread --seed 179293089629404 --output json > cases.json
clippier schedule-matrix cases.json --max-jobs 256 > jobs.json
clippier verify-matrix jobs.json receipts.json
```

Apply project filters/transforms before scheduling. Each job contains shared setup
metadata and `cases: [{id, package}]`; `package` retains the full original case.
Flattening the scheduled cases preserves the original multiset, including duplicate
and empty-feature configurations. Jobs are allocated deterministically by case
count, then cases are spread evenly within each identical setup group. Scheduling
never unions feature lists or changes the configured test strategies.

The composite action opts in with `stack-cases: true` on both `features` and
`run-matrix`. In that mode `max-parallel` limits runner jobs after transforms,
not feature configurations; it is not GitHub's concurrent-job setting. Every case
uses the existing full multi-step executor in a separate process. Stacked cases
use disposable clean Git worktrees at the checked-out commit; arbitrary setup
scripts (`ciSteps`, `dependencies`) and submodule cases remain singleton jobs.
Jobs with different non-feature metadata are never combined. Projects needing
fresh-runner isolation can explicitly opt out in `clippier.toml`:

```toml
[parallelization]
chunked = 15
fresh-runner = true
```

Setup happens once per compatible job. Toolchains and installed dependencies may
be shared, but source changes, build outputs, shell environment changes, summary
state, reproduction scripts, and coverage files are isolated between stacked
cases. Custom test steps that mutate external/global state require `fresh-runner`.
If incompatible/singleton setups alone exceed the limit, planning fails rather
than weakening isolation or dropping coverage.

For artifact-backed sharded execution, opt in explicitly to isolation overflow:

```bash
clippier schedule-matrix cases.json --max-jobs 256 --allow-isolation-overflow \
    --summary-file schedule-summary.json > jobs.json
```

This raises the budget only to the minimum compatible-group count when that
count exceeds the requested budget. It does not allocate one job per case.
Shard the resulting unchanged jobs for GitHub transport; do not raise the
scheduler budget merely because more matrices are available. The default CLI
remains strict. Allocation statistics explain singleton isolation and stacking.

The scheduled-run audit (seed `17931059867572`) contains 265 cases and requires
263 jobs under the current policy: 261 singleton jobs and two two-case stacks.
145 cases have dependency scripts, nine have custom CI steps, and six require
submodules (these reason counts overlap). Package/OS/toolchain/environment and
other non-feature metadata also distinguish setups. No installers were declared
safe merely because their command strings match: package installation and custom
scripts can mutate runner-global state that a clean Git checkout cannot reset.
Reducing this minimum further requires an explicit, tested setup-sharing lifecycle,
not a scheduler exception. The sharded transport preserves these restrictions.

Upload `case-receipts-path` even when execution fails. `verify-matrix` requires
exactly one successful receipt containing each unchanged planned case; missing,
changed, duplicate, unexpected, and failed receipts are errors. Cancellation or
setup failures cannot count as completed coverage. The Build and Test workflow
saves the immutable plan, reconciles receipts in its reporting job, and collects
LCOV per case before target cleanup. Analysis errors, empty stdout, and malformed
or invalid transformed output fail instead of being treated as no changes.

| Option                | Description                                                             | Default      |
| --------------------- | ----------------------------------------------------------------------- | ------------ |
| `--os`                | Target operating system                                                 | -            |
| `--workspace-type`    | Workspace type: `cargo`, `node` (auto-detect if not specified)          | Auto-detect  |
| `--offset`            | Skip first N features                                                   | 0            |
| `--max`               | Maximum number of features                                              | All          |
| `--max-parallel`      | Maximum parallel jobs                                                   | -            |
| `--chunked`           | Group features into chunks                                              | -            |
| `--spread`            | Spread features across jobs                                             | false        |
| `--randomize`         | Randomize features before chunking/spreading                            | false        |
| `--seed`              | Seed for deterministic randomization                                    | -            |
| `--features`          | Features to include (supports wildcards `*`, `?` and negation `!`)      | -            |
| `--skip-features`     | Features to exclude (supports wildcards `*`, `?` and negation `!`)      | -            |
| `--required-features` | Always-required features (supports wildcards `*`, `?` and negation `!`) | -            |
| `--packages`          | Packages to process (supports wildcards `*`, `?` and negation `!`)      | All packages |
| `--changed-files`     | Filter by changed files                                                 | -            |
| `--git-base`          | Git base commit for external dep analysis                               | -            |
| `--git-head`          | Git head commit for external dep analysis                               | -            |
| `--skip-if`           | Skip packages matching manifest filter                                  | -            |
| `--include-if`        | Include only packages matching filter                                   | -            |
| `--ignore`            | Glob patterns to ignore when detecting affected packages                | -            |

### Packages Command Options

| Option                | Description                                                        | Default      |
| --------------------- | ------------------------------------------------------------------ | ------------ |
| `--os`                | Target operating system                                            | `ubuntu`     |
| `--workspace-type`    | Workspace type: `cargo`, `node` (auto-detect if not specified)     | Auto-detect  |
| `--packages`          | Packages to include (supports wildcards `*`, `?` and negation `!`) | All packages |
| `--changed-files`     | Filter by changed files                                            | -            |
| `--git-base`          | Git base commit for change detection                               | -            |
| `--git-head`          | Git head commit for change detection                               | -            |
| `--include-reasoning` | Include reasoning for affected packages                            | false        |
| `--max-parallel`      | Maximum number of packages to return                               | -            |
| `--skip-if`           | Skip packages matching manifest filter                             | -            |
| `--include-if`        | Include only packages matching filter                              | -            |
| `--ignore`            | Glob patterns to ignore when detecting affected packages           | -            |
| `--output`            | Output format: `json`, `raw`                                       | `json`       |

### Workspace Dependencies Options

| Option                 | Description                        | Default |
| ---------------------- | ---------------------------------- | ------- |
| `--features`           | Features to enable                 | -       |
| `--format`             | Output format: `json`, `text`      | `text`  |
| `--all-potential-deps` | Include all potential dependencies | false   |

### Docker Generation Options

| Option                    | Description                           | Default                |
| ------------------------- | ------------------------------------- | ---------------------- |
| `--git-ref`               | Git ref when workspace is a git URL   | `master`               |
| `--features`              | Features to enable for target package | -                      |
| `--no-default-features`   | Do not activate default features      | false                  |
| `--base-image`            | Docker builder image                  | `rust:1-bookworm`      |
| `--final-image`           | Docker runtime image                  | `debian:bookworm-slim` |
| `--build-args`            | Cargo build arguments                 | -                      |
| `--generate-dockerignore` | Generate .dockerignore                | true                   |
| `--env`                   | Runtime environment variables         | -                      |
| `--build-env`             | Build-time environment variables      | -                      |
| `--arg`                   | Arguments to pass to binary           | -                      |
| `--bin`                   | Specify binary name                   | Auto-detect            |

### Affected Packages Options

| Option             | Description                                                    | Default     |
| ------------------ | -------------------------------------------------------------- | ----------- |
| `--workspace-type` | Workspace type: `cargo`, `node` (auto-detect if not specified) | Auto-detect |
| `--changed-files`  | List of changed files                                          | Required    |
| `--target-package` | Specific package to check                                      | -           |
| `--git-base`       | Git base commit for external dep analysis                      | -           |
| `--git-head`       | Git head commit for external dep analysis                      | -           |
| `--ignore`         | Glob patterns to ignore when detecting changes                 | -           |
| `--output`         | Output format: `json`, `raw`                                   | `json`      |

### Feature Validation Options

| Option                           | Description                                             | Default             |
| -------------------------------- | ------------------------------------------------------- | ------------------- |
| `--features`                     | Comma-separated list of features to validate            | Auto-detect         |
| `--skip-features`                | Features to skip during validation (supports wildcards) | `["default", "_*"]` |
| `--workspace-only`               | Only validate workspace packages                        | true                |
| `--output`                       | Output format: `json`, `raw`                            | `raw`               |
| `--path`                         | Workspace root path                                     | Current directory   |
| `--fail-on-error`                | Exit with error code if validation fails                | true                |
| `--strict-optional`              | Require `dep?/feature` syntax for optional deps         | false               |
| `--allow-missing`                | Allow specific missing propagations                     | -                   |
| `--allow-incorrect`              | Allow specific incorrect propagations                   | -                   |
| `--ignore-package`               | Suppress validation for specific packages               | -                   |
| `--ignore-feature`               | Suppress validation for specific features               | -                   |
| `--use-config-overrides`         | Load overrides from clippier.toml files                 | true                |
| `--use-cargo-metadata-overrides` | Load overrides from Cargo.toml metadata                 | true                |
| `--warn-expired`                 | Warn about expired overrides                            | true                |
| `--fail-on-expired`              | Fail validation if expired overrides exist              | false               |
| `--verbose-overrides`            | Show detailed override information                      | false               |
| `--parent-packages`              | Packages to validate as parent packages                 | From config         |
| `--parent-depth`                 | Max depth for nested dependency checking                | None (unlimited)    |
| `--parent-skip-features`         | Additional features to skip for parent validation       | -                   |
| `--parent-prefix`                | Override prefix for dependencies (`dep:prefix`)         | Auto-inferred       |
| `--no-parent-config`             | Disable loading parent config from clippier.toml        | false               |

### Workspace Toolchains Options

| Option     | Description                        | Default |
| ---------- | ---------------------------------- | ------- |
| `--os`     | Target operating system (required) | -       |
| `--output` | Output format: `json`, `raw`       | `json`  |

### Check Command Options

| Option                        | Description                                     | Default           |
| ----------------------------- | ----------------------------------------------- | ----------------- |
| `--working-dir`               | Working directory to run in                     | Current directory |
| `--tools`                     | Specific tools to run (comma-separated)         | All detected      |
| `--list`                      | List available tools instead of running them    | false             |
| `--required`                  | Tools that MUST be installed (error if missing) | -                 |
| `--skip`                      | Tools to skip even if detected                  | -                 |
| `--color`                     | Color mode: `auto`, `always`, `never`           | `auto`            |
| `--no-tui`                    | Disable real-time pane TUI output               | `false`           |
| `--no-runner-fallback`        | Disable bunx/pnpm/npx fallback for tools        | `false`           |
| `--tool-path`                 | Override tool path (`key=value`, repeatable)    | -                 |
| `--biome-use-editorconfig`    | Force Biome `.editorconfig` support             | `false`           |
| `--no-biome-use-editorconfig` | Disable Biome `.editorconfig` support           | `false`           |
| `--biome-use-vcs-ignore`      | Force Biome VCS ignore semantics                | `false`           |
| `--no-biome-use-vcs-ignore`   | Disable Biome VCS ignore semantics              | `false`           |
| `--output`                    | Output format: `json`, `raw`                    | `raw`             |

### Fmt Command Options

| Option                        | Description                                     | Default           |
| ----------------------------- | ----------------------------------------------- | ----------------- |
| `--working-dir`               | Working directory to run in                     | Current directory |
| `--check`                     | Only check formatting without modifying files   | false             |
| `--tools`                     | Specific tools to run (comma-separated)         | All detected      |
| `--list`                      | List available tools instead of running them    | false             |
| `--required`                  | Tools that MUST be installed (error if missing) | -                 |
| `--skip`                      | Tools to skip even if detected                  | -                 |
| `--color`                     | Color mode: `auto`, `always`, `never`           | `auto`            |
| `--no-tui`                    | Disable real-time pane TUI output               | `false`           |
| `--no-runner-fallback`        | Disable bunx/pnpm/npx fallback for tools        | `false`           |
| `--tool-path`                 | Override tool path (`key=value`, repeatable)    | -                 |
| `--biome-use-editorconfig`    | Force Biome `.editorconfig` support             | `false`           |
| `--no-biome-use-editorconfig` | Disable Biome `.editorconfig` support           | `false`           |
| `--biome-use-vcs-ignore`      | Force Biome VCS ignore semantics                | `false`           |
| `--no-biome-use-vcs-ignore`   | Disable Biome VCS ignore semantics              | `false`           |
| `--output`                    | Output format: `json`, `raw`                    | `raw`             |

## Configuration

Clippier can be configured using `clippier.toml` files at two levels:

### Workspace-Level Configuration

Place a `clippier.toml` at the workspace root to define defaults for all packages:

```toml
# {workspace_root}/clippier.toml
# Workspace-level defaults apply to all packages unless overridden

[runner]
skip = ["gofmt"]
required = ["rustfmt", "taplo"]

# Rust-specific configuration (workspace-wide defaults)
[rust]
nightly = false
cargo = ["--locked"]

[env]
RUST_BACKTRACE = "1"
CARGO_TERM_COLOR = "always"

# Default OS matrix for packages that do not define local [[config]] entries
[[config]]
os = "ubuntu"

[[config]]
os = "macos"

[[config]]
os = "windows"

[[ci-steps]]
command = "cargo fmt --check"

[[dependencies]]
command = "sudo apt-get update"

[[dependencies]]
command = "sudo apt-get install -y pkg-config libssl-dev"
```

### Package-Level Configuration

Place a `clippier.toml` in individual package directories to override or extend workspace defaults:

```toml
# packages/{package}/clippier.toml
# Package-level config merges with workspace defaults.
# Local [[config]] entries replace the workspace default OS matrix for this package.

[env]
PACKAGE_SPECIFIC_VAR = "custom_value"

# Root-level Rust config (applies to all OS configs unless overridden)
[rust]
nightly = true

[[config]]
os = "ubuntu-latest"
# Per-OS Rust config using inline table
rust = { skip-features = ["simd"], cargo = ["build", "test", "clippy"] }

[config.env]
RUST_BACKTRACE = "1"
CARGO_TERM_COLOR = "always"

# System dependencies for Docker generation
[[config.dependencies]]
command = "sudo apt-get update"

[[config.dependencies]]
command = "sudo apt-get install -y pkg-config libssl-dev libasound2-dev"

# Feature-specific dependencies
[[config.dependencies]]
command = "sudo apt-get install -y libsqlite3-dev"
features = ["database"]

[[config]]
os = "windows"
# Skip certain features on Windows
rust = { skip-features = ["asio"] }

[parallelization]
chunked = 4
```

### Rust-Specific Configuration

Rust/Cargo-specific options are now namespaced under `[rust]` (workspace/package level) or `rust = {...}` (OS config level):

| Option              | Description              | Example                              |
| ------------------- | ------------------------ | ------------------------------------ |
| `nightly`           | Use nightly toolchain    | `nightly = true`                     |
| `cargo`             | Cargo command arguments  | `cargo = ["--locked"]`               |
| `skip-features`     | Features to skip in CI   | `skip-features = ["simd", "test-*"]` |
| `required-features` | Features required for CI | `required-features = ["production"]` |

**Examples:**

```toml
# Workspace-level Rust config
[rust]
nightly = false
cargo = ["--locked"]
skip-features = ["dev", "test-*"]

# Per-OS config with Rust overrides
[[config]]
os = "ubuntu"
rust = { nightly = true, skip-features = ["simd"] }

[[config]]
os = "windows"
rust = { skip-features = ["asio"] }

[[config]]
os = "macos"
# Uses workspace defaults (no rust override)
```

### Feature Requirements

Some features only build together with one of several others, such as a client
that needs one of two interchangeable backends and fails to compile without
either. Declare that in the package's `clippier.toml`, and every feature
combination clippier generates gets what it needs:

```toml
[[feature-requirements]]
features = ["native", "server"]       # wildcards allowed
one-of   = ["net-switchy", "net-tokio"]
reason   = "the async client and server need a socket backend"
```

When a generated combination (each entry of a case's `features`, which CI
builds on its own) turns on any of `features`, directly or through the
package's own `[features]` table, and none of `one-of`, clippier adds the first
of `one-of` to that entry: `native` becomes `native,net-switchy`. Combinations that already include one of them, such as
`net-tokio` on its own, are left as they are, so each alternative is still
tested.

### Node.js-Specific Configuration

Node.js-specific options are namespaced under `[node]` (workspace/package level) or `node = {...}` (OS config level):

| Option            | Description                          | Example                                   |
| ----------------- | ------------------------------------ | ----------------------------------------- |
| `package-manager` | Preferred package manager            | `package-manager = "pnpm"`                |
| `node-version`    | Node.js version to use               | `node-version = "20"`                     |
| `skip-packages`   | Packages to skip in CI               | `skip-packages = ["@myorg/deprecated-*"]` |
| `args`            | Additional package manager arguments | `args = ["--frozen-lockfile"]`            |

**Examples:**

```toml
# Workspace-level Node config
[node]
package-manager = "pnpm"
node-version = "20"
skip-packages = ["@myorg/deprecated-*"]

# Per-OS config with Node overrides
[[config]]
os = "ubuntu"
node = { package-manager = "pnpm", args = ["--frozen-lockfile"] }

[[config]]
os = "windows"
node = { package-manager = "npm" }
```

### Configuration Precedence

Configuration values are resolved in the following order (highest to lowest priority):

1. **Config-specific** - `[[config]]` section in package's `clippier.toml`
2. **Package-level** - Top-level values in package's `clippier.toml`
3. **Workspace defaults** - Values in workspace root `clippier.toml`
4. **Built-in defaults** - Hardcoded fallback values

For matrix generation, package-local `[[config]]` entries are an override for workspace `[[config]]` entries. If a package has no local `[[config]]`, Clippier uses the workspace root `[[config]]` entries. If neither exists, Clippier falls back to a single Ubuntu config.

### Configuration Features

- **Workspace-level defaults**: Set organization-wide configuration once
- **Package-level overrides**: Customize specific packages as needed
- **Feature-specific dependencies**: Dependencies can be conditionally included based on enabled features
- **Multiple OS configurations**: Support for different operating systems
- **Environment variable management**: Configurable environment variables at workspace and package levels
- **CI step customization**: Custom CI pipeline steps
- **Toolchain specification**: Custom Rust toolchains per configuration

## Advanced Package Filtering

Clippier supports powerful property-based filtering to include or exclude packages based on their Cargo.toml properties using `--skip-if` and `--include-if` flags.

### Filter Syntax

**Format:** `property[.nested]<operator>value`

Filters can access any property in a package's Cargo.toml, including nested metadata.

### Available Operators

#### Scalar Operators

Match against string, boolean, or integer values:

| Operator | Description        | Example                               |
| -------- | ------------------ | ------------------------------------- |
| `=`      | Exact match        | `package.publish=false`               |
| `!=`     | Not equal          | `package.version!=0.1.0`              |
| `^=`     | Starts with        | `package.name^=moosicbox_`            |
| `$=`     | Ends with          | `package.name$=_example`              |
| `*=`     | Contains substring | `package.description*=audio`          |
| `~=`     | Regex match        | `package.name~=^moosicbox_.*_server$` |

#### Array Operators

Match against array properties (keywords, categories, authors, etc.):

| Operator | Description                           | Example                            |
| -------- | ------------------------------------- | ---------------------------------- |
| `@=`     | Array contains exact element          | `package.categories@=audio`        |
| `@*=`    | Array contains element with substring | `package.keywords@*=music`         |
| `@^=`    | Array contains element starting with  | `package.keywords@^=api-`          |
| `@~=`    | Array contains element matching regex | `package.categories@~=^multimedia` |
| `@!`     | Array is empty                        | `package.keywords@!`               |
| `@#=`    | Array length equals                   | `package.keywords@#=3`             |
| `@#>`    | Array length greater than             | `package.authors@#>1`              |
| `@#<`    | Array length less than                | `package.categories@#<5`           |
| `!@=`    | Array does NOT contain                | `package.keywords!@=deprecated`    |

#### Existence Operators

Check if properties exist:

| Operator | Description             | Example              |
| -------- | ----------------------- | -------------------- |
| `?`      | Property exists         | `package.readme?`    |
| `!?`     | Property does NOT exist | `package.homepage!?` |

### Logical Operators and Expressions

You can combine multiple filter conditions using logical operators to create complex expressions:

| Operator | Description                      | Example                                                                   |
| -------- | -------------------------------- | ------------------------------------------------------------------------- |
| `AND`    | Both conditions must be true     | `package.publish=false AND version^=0.1`                                  |
| `OR`     | At least one condition is true   | `package.publish=false OR name$=_example`                                 |
| `NOT`    | Inverts the condition            | `NOT package.publish=false`                                               |
| `( )`    | Groups conditions for precedence | `(package.publish=false OR package.name$=_test) AND package.version^=0.1` |

**Operator Precedence** (highest to lowest):

1. `NOT`
2. `AND`
3. `OR`

**Case Insensitive**: Keywords can be written as `AND`, `and`, `And`, etc.

**Quoted Values**: Use double quotes for values containing spaces or special characters:

- `package.name="my package"` - Matches packages with spaces in name
- `package.description="This AND that"` - Quotes prevent "AND" from being treated as operator

**Escape Sequences** in quoted strings:

- `\"` - Double quote
- `\\` - Backslash
- `\n` - Newline
- `\t` - Tab

### Usage Examples

#### Skip Unpublished Packages

```bash
# Exclude packages with publish = false
clippier features . --skip-if "package.publish=false" --output json
```

#### Include Only Specific Package Prefixes

```bash
# Only process moosicbox packages
clippier features . --include-if "package.name^=moosicbox_" --output json

# Exclude example packages
clippier packages . --skip-if "package.name$=_example" --output json
```

#### Filter by Categories or Keywords

```bash
# Only packages with audio category
clippier features . --include-if "package.categories@=audio" --output json

# Packages containing "api" in keywords
clippier features . --include-if "package.keywords@*=api" --output json

# Skip packages with empty keywords
clippier features . --skip-if "package.keywords@!" --output json
```

#### Array Length Filtering

```bash
# Only packages with 3+ keywords (well-documented)
clippier features . --include-if "package.keywords@#>2" --output json

# Packages with exactly 2 categories
clippier features . --include-if "package.categories@#=2" --output json
```

#### Nested Metadata Access

```bash
# Only independent workspace packages
clippier features . \
  --include-if "package.metadata.workspaces.independent=true" \
  --output json

# Skip packages with custom CI configuration
clippier packages . --skip-if "package.metadata.ci.skip-tests=true"
```

#### Combining Multiple Filters

**Using separate filter arguments (OR logic for skip, AND logic for include):**

```bash
# Include moosicbox packages, exclude examples and unpublished
clippier features . \
  --include-if "package.name^=moosicbox_" \
  --skip-if "package.name$=_example" \
  --skip-if "package.publish=false" \
  --output json

# Audio packages with sufficient documentation
clippier features . \
  --include-if "package.categories@=audio" \
  --include-if "package.keywords@#>2" \
  --include-if "package.readme?" \
  --output json
```

**Using logical expressions within a single filter:**

```bash
# Exclude examples OR unpublished packages
clippier features . \
  --skip-if "package.name$=_example OR publish=false" \
  --output json

# Include published moosicbox packages that are NOT examples
clippier features . \
  --include-if "package.name^=moosicbox_ AND publish=true AND NOT name$=_example" \
  --output json

# Complex: audio/video packages with good docs
clippier features . \
  --include-if "(package.categories@=audio OR package.categories@=video) AND package.keywords@#>2 AND package.readme?" \
  --output json

# Skip test packages or packages with specific metadata
clippier features . \
  --skip-if "package.name$=_test OR (metadata.ci? AND metadata.ci.skip=true)" \
  --output json
```

### Filter Logic

**Skip Filters (`--skip-if`):**

- Multiple skip filter arguments use **OR** logic
- Each filter argument can be a complex expression with `AND`, `OR`, `NOT`
- If **ANY** skip filter matches, the package is excluded
- Processed after include filters

**Include Filters (`--include-if`):**

- Multiple include filter arguments use **AND** logic
- Each filter argument can be a complex expression with `AND`, `OR`, `NOT`
- **ALL** include filters must match for a package to be included

**Expression Evaluation:**

Within each filter argument:

- `AND` requires both sides to be true
- `OR` requires at least one side to be true
- `NOT` inverts the result
- Parentheses `()` control precedence

**Examples:**

```bash
# Skip: Exclude if name ends with _example OR publish is false
--skip-if "package.name$=_example OR publish=false"
# Equivalent to separate args: --skip-if "package.name$=_example" --skip-if "package.publish=false"

# Include: Must match name prefix AND (one of the categories)
--include-if "package.name^=moosicbox_ AND (categories@=audio OR categories@=video)"

# Complex: Skip unpublished non-library packages
--skip-if "package.publish=false AND NOT package.name$=_lib"

# Multiple arguments with AND logic between them
--include-if "package.name^=moosicbox_" --include-if "package.categories@=audio"
# Both filters must match: name must start with moosicbox_ AND have audio category
```

### Property Paths

Access any Cargo.toml property using dot notation with the full path:

- `package.name`, `package.version`, `package.edition` - Standard package properties
- `package.publish`, `package.categories`, `package.keywords` - Package metadata
- `package.metadata.custom.field` - Custom nested metadata
- `dependencies.serde.version` - Dependency information
- `features.default` - Feature configuration
- `workspace.members` - Workspace configuration

### Practical Use Cases

#### CI/CD Optimization

```bash
# Test only published, non-example packages
clippier features . \
  --skip-if "package.publish=false" \
  --skip-if "package.name$=_example" \
  --max 20 \
  --output json
```

#### Monorepo Component Isolation

```bash
# Test only frontend packages (by naming convention)
clippier features . \
  --include-if "package.name*=_ui" \
  --include-if "package.name*=_web" \
  --output json

# Backend services only
clippier features . \
  --include-if "package.name*=_server" \
  --include-if "package.name*=_service" \
  --output json
```

#### Documentation Quality Checks

```bash
# Find packages missing documentation
clippier packages . --skip-if "package.readme?" --output raw

# Well-documented packages only
clippier features . \
  --include-if "package.readme?" \
  --include-if "package.keywords@#>2" \
  --include-if "package.categories@#>0" \
  --output json
```

#### Dependency Auditing

```bash
# Packages with specific metadata flags
clippier packages . \
  --include-if "metadata.security.audited=true" \
  --output json
```

## Use Cases

### CI/CD Pipeline Generation

Generate feature matrices for GitHub Actions with intelligent change detection:

```bash
# Generate feature combinations for testing only affected packages
clippier features Cargo.toml \
  --changed-files "$CHANGED_FILES" \
  --git-base "origin/main" \
  --git-head "HEAD" \
  --max 20 \
  --max-parallel 6 \
  --chunked 3 \
  --spread \
  --randomize \
  --skip-features "dev,test" \
  --required-features "production" \
  --output json > feature-matrix.json
```

The `--randomize` flag shuffles features before chunking, creating different feature combinations across CI runs. This helps catch issues with various feature groupings that might not be discovered with deterministic chunking.

#### Reproducible CI Builds

For reproducible builds (useful for debugging specific feature combinations), use the `--seed` parameter:

```bash
# Generate reproducible feature combinations using a specific seed
clippier features Cargo.toml \
  --changed-files "$CHANGED_FILES" \
  --max 20 \
  --max-parallel 6 \
  --chunked 3 \
  --spread \
  --randomize \
  --seed 1234567890 \
  --skip-features "dev,test" \
  --required-features "production" \
  --output json > feature-matrix.json
```

This ensures the same feature distribution is generated every time, enabling reproduction of specific CI failures.

### Selective Package Processing

Process specific packages in large workspaces:

```bash
# Generate feature matrix for specific packages only
clippier features . \
  --packages server,auth,database \
  --max 10 \
  --chunked 3 \
  --output json

# Useful for:
# - Development: Focus on packages you're actively working on
# - CI/CD: Create targeted test matrices
# - Performance: Reduce processing time for large workspaces
```

#### Combining with Change Detection

```bash
# Process specific packages AND filter by changes
clippier features . \
  --packages server,auth \
  --changed-files "src/lib.rs,Cargo.toml" \
  --max 10 \
  --output json
```

When both `--packages` and `--changed-files` are specified:

- First filters to specified packages
- Then applies change detection within those packages
- Results in highly targeted feature matrices

### Docker Deployment

Generate production-ready Dockerfiles with comprehensive dependency analysis:

```bash
# Generate Dockerfile for server package with all potential dependencies
clippier generate-dockerfile . server \
  --features "production,postgres" \
  --output docker/Dockerfile.server \
  --build-args "--release --locked"
```

### Smart Workspace Dependency Management

Analyze workspace dependencies with different levels of detail:

```bash
# Get minimal dependencies for current features
clippier workspace-deps . my-package --features "default,feature1"

# Get all potential dependencies for Docker builds
clippier workspace-deps . my-package --all-potential-deps --format json
```

## Core Functionality

- **Feature Combination Generation**: Creates combinations of Cargo features for testing
- **Feature Propagation Validation**: Ensures features are correctly propagated across workspace dependencies
- **Workspace Dependency Analysis**: Maps dependencies between workspace packages
- **CI Configuration Generation**: Produces CI/CD pipeline configurations
- **Docker File Generation**: Creates optimized multi-stage Dockerfiles
- **Impact Analysis**: Determines which packages are affected by code changes
- **External Dependency Tracking**: Monitors changes in external dependencies via git analysis
- **Smart Filtering**: Reduces test scope by analyzing only affected packages
- **Selective Package Processing**: Filter operations to specific packages for improved performance

## Advanced Features

### Selective Package Processing

The `--packages` flag enables targeted processing of specific workspace packages:

- **Performance optimization**: Process only relevant packages instead of entire workspace
- **Development workflow**: Focus on packages under active development
- **CI/CD flexibility**: Create custom test matrices for different components
- **Monorepo management**: Handle subsets of large multi-package repositories

Example workflow for package groups:

```bash
# Frontend packages
clippier features . --packages ui,web,app --output json

# Backend services
clippier features . --packages server,auth,database --output json

# Core libraries
clippier features . --packages core,utils,common --output json
```

Package names should match exactly as defined in Cargo.toml files. For packages with prefixes (e.g., `moosicbox_server`), use the full name.

### External Dependency Analysis

When the `git-diff` feature is enabled (default), Clippier can:

- **Parse Cargo.lock changes**: Detect version updates in external dependencies
- **Map external to internal dependencies**: Understand which workspace packages use which external dependencies
- **Provide comprehensive impact analysis**: Include both file-based and dependency-based changes
- **Optimize CI/CD pipelines**: Test only packages actually affected by changes

### Intelligent Docker Generation

The Docker generation feature provides:

- **System dependency detection**: Automatically includes required system packages
- **Multi-stage optimization**: Separates build and runtime environments
- **Layer caching optimization**: Structures Dockerfiles for maximum cache efficiency
- **Feature-aware builds**: Includes only dependencies needed for specified features
- **Comprehensive dependency inclusion**: Uses `--all-potential-deps` mode for build compatibility

### Workspace Relationship Mapping

- **Dependency graph generation**: Complete workspace dependency mapping
- **Circular dependency detection**: identify problematic dependency cycles
- **Build order optimization**: Determine optimal build sequences
- **Feature dependency resolution**: Handle complex feature interactions

## Output Formats

### JSON Output

Structured data suitable for programmatic processing:

```json
{
    "packages": [
        {
            "name": "package-name",
            "features": ["feature1", "feature2"],
            "dependencies": ["dep1", "dep2"],
            "os": "ubuntu-latest",
            "path": "packages/package-name"
        }
    ]
}
```

For affected packages analysis:

```json
{
    "affected_packages": ["server", "auth", "database"],
    "package": "server",
    "affected": true,
    "all_affected": ["server", "auth", "database"]
}
```

For feature validation results:

```json
{
    "total_packages": 147,
    "valid_packages": 145,
    "errors": [
        {
            "package": "moosicbox_server",
            "errors": [
                {
                    "feature": "fail-on-warnings",
                    "missing_propagations": [
                        {
                            "dependency": "moosicbox_tcp",
                            "expected": "moosicbox_tcp/fail-on-warnings",
                            "reason": "Dependency 'moosicbox_tcp' has feature 'fail-on-warnings' but it's not propagated"
                        }
                    ],
                    "incorrect_propagations": []
                }
            ]
        }
    ],
    "warnings": []
}
```

### Raw/Text Output

Human-readable text format for direct use in scripts:

```
server
auth
database
```

## Package Selection Examples

### Development Workflow

Focus on packages you're actively developing:

```bash
# Working on authentication system
clippier features . \
  --packages auth,auth_middleware,auth_api \
  --max 5 \
  --output json

# Testing database layer changes
clippier features . \
  --packages database,migrations,models \
  --features "postgres,sqlite" \
  --output json
```

### CI/CD Pipeline with Package Groups

```yaml
name: Component Testing
on:
    workflow_dispatch:
        inputs:
            component:
                description: 'Component to test'
                required: true
                type: choice
                options:
                    - frontend
                    - backend
                    - core

jobs:
    test-component:
        runs-on: ubuntu-latest
        steps:
            - uses: actions/checkout@v4

            - name: Set package list
              id: packages
              run: |
                  case "${{ github.event.inputs.component }}" in
                    frontend)
                      echo "list=ui,web,app" >> $GITHUB_OUTPUT
                      ;;
                    backend)
                      echo "list=server,api,auth" >> $GITHUB_OUTPUT
                      ;;
                    core)
                      echo "list=core,utils,common" >> $GITHUB_OUTPUT
                      ;;
                  esac

            - name: Generate test matrix
              run: |
                  clippier features . \
                    --packages "${{ steps.packages.outputs.list }}" \
                    --max 10 \
                    --output json
```

### Performance Comparison

```bash
# Full workspace analysis (slow for large workspaces)
time clippier features . --output json > all.json

# Targeted package analysis (much faster)
time clippier features . \
  --packages critical_service \
  --output json > critical.json

# Measure the improvement
echo "Full workspace: $(wc -l < all.json) configurations"
echo "Single package: $(wc -l < critical.json) configurations"
```

## Integration Examples

### GitHub Actions Workflow with Smart Change Detection

```yaml
name: CI
on: [push, pull_request]

jobs:
  analyze-changes:
    runs-on: ubuntu-latest
    outputs:
      matrix: ${{ steps.matrix.outputs.matrix }}
      analysis-method: ${{ steps.analysis.outputs.method }}
    steps:
      - uses: actions/checkout@v4
        with:
          fetch-depth: 0

       - name: Build clippier
         run: cargo build --release --package clippier

       - name: Validate feature propagation
         run: |
           ./target/release/clippier validate-feature-propagation . \
             --features "fail-on-warnings"

       - name: Analyze changes and generate matrix
        id: analysis
        run: |
          # Get changed files
          CHANGED_FILES=$(git diff --name-only ${{ github.event.before }}..${{ github.sha }} | tr '\n' ',' | sed 's/,$//')

          # Use enhanced analysis if Cargo.lock changed
          if echo "$CHANGED_FILES" | grep -q "Cargo.lock"; then
            echo "method=hybrid" >> $GITHUB_OUTPUT
            matrix=$(./target/release/clippier features Cargo.toml \
              --changed-files "$CHANGED_FILES" \
              --git-base "${{ github.event.before }}" \
              --git-head "${{ github.sha }}" \
              --max 15 --output json)
          else
            echo "method=file-based" >> $GITHUB_OUTPUT
            matrix=$(./target/release/clippier features Cargo.toml \
              --changed-files "$CHANGED_FILES" \
              --max 15 --output json)
          fi

          echo "matrix=$matrix" >> $GITHUB_OUTPUT

  test:
    needs: analyze-changes
    if: needs.analyze-changes.outputs.matrix != '[]'
    strategy:
      matrix: ${{ fromJson(needs.analyze-changes.outputs.matrix) }}
    runs-on: ${{ matrix.os }}
    steps:
      - uses: actions/checkout@v4
      - name: Test with features (${{ needs.analyze-changes.outputs.analysis-method }})
        run: cargo test --package ${{ matrix.name }} --features "${{ matrix.features }}"
```

### Docker Build Pipeline with Dependency Optimization

```bash
#!/bin/bash
# Generate optimized Dockerfiles for all binary packages

PACKAGES=("server" "tunnel-server" "load-balancer")

for package in "${PACKAGES[@]}"; do
  echo "Generating Dockerfile for $package..."

  # Show dependency analysis
  echo "Dependencies analysis:"
  echo "  Normal: $(./clippier workspace-deps . "moosicbox_$package" | wc -l) packages"
  echo "  All potential: $(./clippier workspace-deps . "moosicbox_$package" --all-potential-deps | wc -l) packages"

  # Generate Dockerfile
  ./clippier generate-dockerfile . "moosicbox_$package" \
    --output "docker/Dockerfile.$package" \
    --generate-dockerignore

  echo "Generated docker/Dockerfile.$package"
done
```

### Advanced Change Analysis Script

```bash
#!/bin/bash
# Comprehensive change impact analysis

BASE_COMMIT=${1:-"origin/main"}
HEAD_COMMIT=${2:-"HEAD"}

echo "🔍 Analyzing changes from $BASE_COMMIT to $HEAD_COMMIT"

# Get changed files
CHANGED_FILES=$(git diff --name-only "$BASE_COMMIT".."$HEAD_COMMIT" | tr '\n' ',' | sed 's/,$//')
echo "📝 Changed files: $CHANGED_FILES"

# Analyze affected packages
if echo "$CHANGED_FILES" | grep -q "Cargo.lock"; then
  echo "🧠 Using hybrid analysis (external deps + file changes)"
  AFFECTED=$(./clippier affected-packages . \
    --changed-files "$CHANGED_FILES" \
    --git-base "$BASE_COMMIT" \
    --git-head "$HEAD_COMMIT" \
    --output json)
else
  echo "📁 Using file-based analysis"
  AFFECTED=$(./clippier affected-packages . \
    --changed-files "$CHANGED_FILES" \
    --output json)
fi

echo "📦 Affected packages: $AFFECTED"

# Validate feature propagation before testing
echo "🔧 Validating feature propagation for affected packages..."
if ! ./clippier validate-feature-propagation . --features "fail-on-warnings" --workspace-only; then
    echo "❌ Feature propagation validation failed - fix before continuing"
    exit 1
fi

# Generate test matrix for affected packages only
echo "🎯 Generating targeted test matrix..."
MATRIX=$(./clippier features Cargo.toml \
  --changed-files "$CHANGED_FILES" \
  --git-base "$BASE_COMMIT" \
  --git-head "$HEAD_COMMIT" \
  --max 20 \
  --output json)

echo "🧪 Test matrix: $MATRIX"
```

### Feature Validation in CI Pipeline

```bash
#!/bin/bash
# Comprehensive feature validation script for CI/CD

echo "🔧 Validating feature propagation..."

# First, validate that fail-on-warnings is properly propagated
echo "  Checking fail-on-warnings propagation..."
if ! ./clippier validate-feature-propagation . --features "fail-on-warnings"; then
    echo "❌ fail-on-warnings validation failed"
    exit 1
fi

# Auto-detect and validate all features that might need propagation
echo "  Auto-detecting features for validation..."
VALIDATION_RESULT=$(./clippier validate-feature-propagation . --workspace-only --output json)
ERRORS=$(echo "$VALIDATION_RESULT" | jq '.errors | length')

if [ "$ERRORS" -gt 0 ]; then
    echo "❌ Found $ERRORS feature propagation errors"
    echo "$VALIDATION_RESULT" | jq -r '.errors[] | "Package: \(.package) - \(.errors | length) error(s)"'
    exit 1
else
    VALID_PACKAGES=$(echo "$VALIDATION_RESULT" | jq '.valid_packages')
    echo "✅ All $VALID_PACKAGES packages have correct feature propagation"
fi

echo "🎯 Feature validation completed successfully!"
```

## Best Practices

### Feature Propagation Validation

1. **Run in CI/CD pipelines**: Catch propagation issues early before they cause build failures

    ```bash
    # In your CI pipeline
    clippier validate-feature-propagation . --features "fail-on-warnings"
    ```

2. **Use auto-detection mode**: Finds all features that might need propagation across your workspace

    ```bash
    # Discovers features that exist in multiple packages
    clippier validate-feature-propagation . --workspace-only
    ```

3. **Validate after adding dependencies**: Ensure new workspace dependencies don't break feature propagation

    ```bash
    # Quick check after adding a new workspace dependency
    clippier validate-feature-propagation . --features "fail-on-warnings,your-feature"
    ```

4. **Use workspace-only mode**: Focus validation on packages you control, excluding external dependencies

    ```bash
    # Avoids false positives from external dependencies
    clippier validate-feature-propagation . --workspace-only
    ```

5. **Document required features**: Make feature propagation requirements explicit in your workspace
    ```toml
    # In Cargo.toml, document why features are propagated
    [features]
    fail-on-warnings = [
        "dep_a/fail-on-warnings",  # Required for consistent builds
        "dep_b?/fail-on-warnings", # Optional dep - only when enabled
    ]
    ```

### Package Selection Best Practices

1. **Use exact package names**: Specify packages exactly as they appear in Cargo.toml

    ```bash
    # Correct
    clippier features . --packages moosicbox_server,moosicbox_auth

    # Incorrect (unless packages are actually named this way)
    clippier features . --packages server,auth
    ```

2. **Combine with other filters for precision**: Layer multiple filters for targeted analysis

    ```bash
    clippier features . \
      --packages server,database \
      --os ubuntu \
      --features "production" \
      --skip-features "dev,test" \
      --required-features "production"
    ```

3. **Use in CI/CD for component testing**: Create separate workflows for different components

    ```bash
    # Test only affected services
    clippier features . \
      --packages $AFFECTED_SERVICES \
      --changed-files "$CHANGED_FILES"
    ```

4. **Performance optimization for large workspaces**: Process packages in groups

    ```bash
    # Process in batches for very large workspaces
    BATCH1="pkg1,pkg2,pkg3,pkg4,pkg5"
    BATCH2="pkg6,pkg7,pkg8,pkg9,pkg10"

    clippier features . --packages $BATCH1 --output json > batch1.json
    clippier features . --packages $BATCH2 --output json > batch2.json
    ```

### General Workspace Management

1. **Regular dependency analysis**: Run `workspace-deps` to understand your dependency graph
2. **Impact-driven testing**: Use `affected-packages` to optimize CI runs
3. **Feature matrix optimization**: Use `--changed-files` to test only what matters
4. **Docker build optimization**: Use `--all-potential-deps` for complete build contexts

## Troubleshooting

### Feature Validation Issues

**"Feature not found" errors:**

- Ensure the feature exists in at least one workspace package
- Check spelling and case sensitivity in feature names
- Use auto-detection mode to see which features are available

**Too many false positives:**

- Use `--workspace-only` to exclude external dependencies
- Specify exact features with `--features` instead of auto-detection
- Check that external dependencies actually need the features

**Missing optional dependency syntax:**

- Use `dep?/feature` syntax for optional dependencies
- Ensure the dependency is marked as `optional = true` in Cargo.toml
- Verify the optional dependency actually has the feature you're propagating

**CI/CD integration issues:**

- Use `--output json` for programmatic output parsing
- Use `--fail-on-error` to control exit codes in CI pipelines
- Verify the clippier binary is built and available in the workflow

**Performance issues with large workspaces:**

- Use `--features` to validate specific features instead of auto-detection
- Consider `--workspace-only` to reduce scope
- Run validation in parallel with other CI steps

### Package Selection Issues

**"Package not found" warnings:**

- Verify package names match exactly as in Cargo.toml
- Check for typos or incorrect prefixes
- Use `cargo metadata` to list all workspace packages
- Remember packages are case-sensitive

**Empty results with --packages:**

- Ensure packages exist in the workspace
- Check that packages have Cargo.toml files
- Verify workspace members list includes the packages
- Try without --packages flag to see all available packages

**Combining --packages with --changed-files:**

- Both filters are applied (packages AND changes)
- May result in empty set if no changes affect selected packages
- Use one or the other for broader results
- Check package paths match changed file paths

### General Troubleshooting

**Command not found errors:**

- Ensure clippier is built: `cargo build --release --package clippier`
- Check the binary path: `./target/release/clippier`
- Verify you're in the workspace root directory

**Git-related errors (external dependency analysis):**

- Ensure git history is available (use `fetch-depth: 0` in GitHub Actions)
- Check that base and head commits exist
- Verify you have the `git-diff` feature enabled (default)

**JSON parsing errors:**

- Verify JSON output with `jq` or similar tools
- Check for proper shell escaping in CI environments
- Ensure output is captured correctly in scripts

## Quick Reference

### Feature Skip Patterns (Wildcards & Negation)

```bash
# Wildcard patterns
--skip-features "*-default"                    # Skip all *-default features
--skip-features "test-*"                       # Skip all test-* features
--skip-features "v?"                           # Skip v1, v2, v3 (not v10)
--skip-features "*internal*"                   # Skip features containing "internal"

# Negation patterns (skip all except)
--skip-features "*,!enable-bob"                # Skip all except enable-bob
--skip-features "*,!enable-*"                  # Skip all except enable-*
--skip-features "*,!production,!default"       # Skip all except production and default

# Complex combinations
--skip-features "*-default,test-*,!test-utils" # Skip defaults and tests, keep test-utils
--skip-features "v?,!v2"                       # Skip v1, v3 but keep v2
--skip-features "*,!enable-*,!production"      # Only keep enable-* and production features

# In configuration files
[[config]]
os = "ubuntu"
skip-features = ["*-default", "test-*", "!test-utils"]
```

**Pattern Syntax:**

- `*` - Matches zero or more characters
- `?` - Matches exactly one character
- `!pattern` - Negation (excludes matching items from the result set)
- Supported in: `--features`, `--skip-features`, `--required-features`, `--packages`
- Patterns evaluated left-to-right

### Feature Inclusion Patterns (`--features`)

```bash
# Include all features starting with enable-
--features "enable-*"

# Include multiple wildcard patterns
--features "enable-*,test-*"

# Mix wildcards with exact names
--features "enable-*,production,default"

# Use negation to include all except specific features
--features "*,!test-*"

# Include enable-* except enable-experimental
--features "enable-*,!enable-experimental"

# Combine with skip-features for precise control
--features "enable-*,test-*" --skip-features "test-integration"
```

**Note:** `--features` expands wildcards to **include** matching features. Supports negation with `!` prefix to exclude specific patterns.

### Required Features Patterns (`--required-features`)

```bash
# Require all features starting with enable-
--required-features "enable-*"

# Require multiple wildcard patterns
--required-features "enable-*,test-*"

# Mix wildcards with exact names
--required-features "enable-*,production,default"

# Use negation to require enable-* except enable-experimental
--required-features "enable-*,!enable-experimental"
```

**Note:** Wildcards and negations are **expanded to concrete feature names** in the JSON output. This is metadata that gets included for downstream consumers.

**Output example:**

```json
{
    "requiredFeatures": ["enable-bob", "enable-sally", "enable-feature", "production"]
}
```

### Package Selection Patterns (`--packages`)

```bash
# Include all packages starting with moosicbox_
--packages "moosicbox_*"

# Include all server packages
--packages "*_server"

# Mix wildcards with exact names
--packages "moosicbox_server,moosicbox_*_api,core"

# Use negation to include all except test packages
--packages "*,!*_test"

# Include all server packages except test servers
--packages "*_server,!*_test_server"

# Select specific API packages
--packages "moosicbox_*_api"
```

**Note:** `--packages` supports negation with `!` prefix to exclude specific packages from the selection.

### Property-Based Filter Syntax

```bash
# Scalar operators
--skip-if "package.publish=false"              # Exact match
--include-if "package.name^=moosicbox_"        # Starts with
--skip-if "package.name$=_example"             # Ends with
--include-if "package.description*=audio"      # Contains
--include-if "package.name~=^test_.*"          # Regex match

# Array operators
--include-if "package.categories@=audio"       # Array contains
--include-if "package.keywords@*=api"          # Array element contains substring
--include-if "package.keywords@^=music"        # Array element starts with
--include-if "package.categories@~=^multi"     # Array element matches regex
--skip-if "package.keywords@!"                 # Array is empty
--include-if "package.keywords@#=3"            # Array length equals
--include-if "package.authors@#>1"             # Array length greater than
--include-if "package.categories@#<5"          # Array length less than
--skip-if "package.keywords!@=deprecated"      # Array does NOT contain

# Existence operators
--include-if "package.readme?"                 # Property exists
--skip-if "package.homepage!?"                 # Property does NOT exist

# Nested properties
--include-if "package.metadata.workspaces.independent=true"
--skip-if "package.metadata.ci.skip-tests=true"

# Combining filters
clippier features . \
  --include-if "package.name^=moosicbox_" \
  --skip-if "package.name$=_example" \
  --skip-if "package.publish=false"
```

### Packages Command Patterns

```bash
# List all workspace packages
clippier packages . --output json

# List packages for specific OS
clippier packages . --os ubuntu --output json

# Filter to specific packages
clippier packages . --packages server,auth

# Property-based filtering
clippier packages . --skip-if "package.publish=false" --output json
clippier packages . --include-if "package.categories@=audio" --output json

# Only packages affected by changes
clippier packages . --changed-files "src/lib.rs,Cargo.toml"

# Only packages affected by git changes
clippier packages . --git-base origin/main --git-head HEAD

# Combined with max parallel limit
clippier packages . --max-parallel 20 --output json

# Raw output (package names only)
clippier packages . --output raw
```

### Common Package Selection Patterns (Features Command)

```bash
# Single package
clippier features . --packages my_package

# Multiple packages (exact names)
clippier features . --packages pkg1,pkg2,pkg3

# Wildcard patterns - all packages with prefix
clippier features . --packages "moosicbox_*"

# Wildcard patterns - all server packages
clippier features . --packages "*_server"

# Wildcard patterns - all API packages
clippier features . --packages "moosicbox_*_api"

# Mix wildcards with exact names
clippier features . --packages "moosicbox_server,moosicbox_*_api,core"

# Combined with OS filter
clippier features . --packages "moosicbox_*_server" --os ubuntu

# Combined with feature wildcards
clippier features . --packages "*_server" --features "enable-*,production"

# Combined with all wildcard features (comprehensive example)
clippier features . \
  --packages "moosicbox_*_server" \
  --features "enable-*,production" \
  --skip-features "test-*,!test-utils" \
  --required-features "enable-*"

# Combined with change detection
clippier features . --packages "moosicbox_*" --changed-files "src/main.rs"

# With chunking for CI
clippier features . --packages "*_server,*_api" --chunked 5 --max-parallel 10

# For Docker generation
clippier workspace-deps . my_package --all-potential-deps

# For affected packages
clippier affected-packages . --changed-files "*.rs" --target-package server
```

## See Also

- [MoosicBox Server](../server/README.md) - Example of complex workspace package
- [Cargo Workspaces](https://doc.rust-lang.org/book/ch14-03-cargo-workspaces.html) - Rust workspace documentation
- [GitHub Actions](https://docs.github.com/en/actions) - CI/CD platform integration
- [Docker Multi-stage Builds](https://docs.docker.com/develop/dev-best-practices/dockerfile_best-practices/#use-multi-stage-builds) - Docker optimization techniques

Root `[patch]` entries are classified before registry discovery. Dependencies
resolved through Git/path patches keep their requirements and sources, even with
`--source include-path`. If an applicable patch's effective source is ambiguous
(including a missing lockfile or multiple matching identities), that occurrence
is reported as unavailable and preserved; unrelated dependencies still upgrade.
Patch tables are never rewritten. Lock reconciliation is registry-qualified and
rejects changes to protected identities and existing Git revisions before writing.

Transitive refresh first attempts eligible upgrades together. If resolution would
violate a selected version, protected source, or no-downgrade policy, Clippier
restores the last valid isolated lockfile and retries deterministic smaller
batches. Conflicting optional updates are held back with warnings in both JSON
and terminal reports; requested direct selections remain mandatory. Previously
accepted versions cannot be downgraded by a later batch. This conservative
fallback makes safe progress but does not promise a globally maximal upgrade
set. Cargo/network failures during optional refresh are also reported as
held-back refresh warnings, not successful upgrades.

Lockfile reconciliation constrains selected declarations to their exact planned
versions only inside the disposable resolver snapshot. Cargo may retain older
versions for unselected aliases or transitive consumers. These temporary exact
requirements remain in effect during optional refresh but are never published;
the intended manifest requirements and resolved lockfile are published instead.
This supports incompatible upgrades without globally replacing a shared old
package identity.
