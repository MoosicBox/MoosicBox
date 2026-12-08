#!/usr/bin/env python3
"""Build the native egui targets and run every registered visual scenario.

Normally started through `run-visual-suite`, which enters
`nix develop .#egui-visual-test` first. Each scenario in `scenarios/*.json`
runs through `native-screenshot.py` on its own private Xvfb. Every `capture`
is compared against `baselines/<scenario>/<capture>.png` (Git LFS) and
`--bless` writes or replaces those baselines and the environment manifest.
Scenarios with `"display": "wayland"` run through `native-wayland.py` on a
private headless sway instead, and are skipped when `sway` is missing.
Scenarios with `"ime"` run through `native-ime.py`, which adds a private D-Bus
and ibus (XIM) with the named engine to the X11 launcher; they are skipped when
`ibus-daemon` is missing.

Artifacts go to `target/egui-visual/<run>/`; `summary.json` and `summary.md`
list each scenario's outcome. The exit status is nonzero when a scenario that
is expected to pass fails, or a capture does not match its baseline.
"""

import argparse
import datetime
import fnmatch
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time

SCRIPTS = Path(__file__).resolve().parent
REPOSITORY = SCRIPTS.parents[4]
SCENARIOS = SCRIPTS / "scenarios"
BASELINES = SCRIPTS / "baselines"
MANIFEST = BASELINES / "manifest.json"
LAUNCHER = SCRIPTS / "native-screenshot.py"
WAYLAND_LAUNCHER = SCRIPTS / "native-wayland.py"
# X11 with a real input method (ibus over XIM) for scenarios with `ime`.
IME_LAUNCHER = SCRIPTS / "native-ime.py"

sys.path.insert(0, str(SCRIPTS))
import seeded_server  # noqa: E402
import visual_compare  # noqa: E402

# How each target is built. The interaction protocol lives behind the egui
# renderer's `feedback` feature, which nothing in the app enables by itself,
# so the renderer package is selected alongside to turn it on.
TARGETS = {
    "app": {
        "kind": "moosicbox",
        "path": "target/debug/moosicbox_app_native",
        "args": ["serve"],
        "build": [
            "cargo", "build", "-p", "moosicbox_app_native",
            "-p", "hyperchad_renderer_egui", "--no-default-features",
            "--features",
            "moosicbox_app_native/dev,moosicbox_app_native/egui-wgpu,"
            "moosicbox_app_native/x11,moosicbox_app_native/wayland,"
            "moosicbox_app_native/all-decoders,"
            # The YouTube source and its settings section: the seeded
            # server's YouTube is a stand-in (fake_youtube.py)
            "moosicbox_app_native/youtube,"
            "moosicbox_app_native/cpal,hyperchad_renderer_egui/feedback",
            "--bin", "moosicbox_app_native",
        ],
    },
    "acceptance": {
        "kind": "hyperchad",
        "path": "target/debug/examples/egui_acceptance",
        "args": [],
        "build": [
            "cargo", "build", "-p", "moosicbox_app_native",
            "-p", "hyperchad_renderer_egui", "--no-default-features",
            "--features",
            "moosicbox_app_native/egui-glow,moosicbox_app_native/x11,"
            "hyperchad_renderer_egui/feedback",
            "--example", "egui_acceptance",
        ],
    },
    "feedback": {
        "kind": "hyperchad",
        "path": "target/debug/examples/feedback",
        "args": [],
        "build": [
            "cargo", "build", "-p", "hyperchad_renderer_egui",
            "--features", "feedback", "--example", "feedback",
        ],
    },
    "server": {
        "path": "target/debug/moosicbox_server",
        "build": [
            "cargo", "build", "-p", "moosicbox_server", "--no-default-features",
            # No audio output: the server needs none, and the app plays to a
            # null ALSA device. The encoders, as `cargo server` has them:
            # playing from a position (a chapter) transcodes from there.
            "--features", "all-apis,all-encoders,all-formats,all-sources,sqlite-sqlx",
        ],
    },
}  # fmt: skip

SCENARIO_FIELDS = {
    "description",
    "target",
    "mode",
    "server",
    "scale",
    "fonts",
    "args",
    "timeout",
    "expect",
    "reason",
    "tolerate_diagnostics",
    "tolerance",
    "plan",
    "required_ids",
    "variant",
    "expect_mismatch",
    "baseline_from",
    "display",
    "same_as",
    "ime",
    "youtube_sign_in",
    "ignore",
}
# What a `same_as` scenario takes from the scenario it repeats.
INHERITED_FIELDS = (
    "target",
    "mode",
    "server",
    "scale",
    "fonts",
    "args",
    "timeout",
    "tolerate_diagnostics",
    "tolerance",
    "plan",
    "youtube_sign_in",
    "ignore",
)


def load_scenarios():
    raw = {path.stem: json.loads(path.read_text()) for path in SCENARIOS.glob("*.json")}
    scenarios = {}
    for name in sorted(raw):
        path = SCENARIOS / f"{name}.json"
        scenario = raw[name]
        unknown = set(scenario) - SCENARIO_FIELDS
        if unknown:
            raise ValueError(f"{path.name}: unknown fields {sorted(unknown)}")
        if "same_as" in scenario:
            # The same plan, server and target as another scenario, compared
            # with that scenario's baselines (on another display server).
            source = raw.get(scenario["same_as"])
            if source is None or "same_as" in source:
                raise ValueError(f"{path.name}: same_as must name a plain scenario")
            scenario = {
                **{k: source[k] for k in INHERITED_FIELDS if k in source},
                **scenario,
            }
        scenario.setdefault("display", "x11")
        scenario.setdefault("mode", "interaction")
        scenario.setdefault("expect", "pass")
        scenario.setdefault("scale", 1.0)
        if scenario["target"] not in ("app", "acceptance", "feedback"):
            raise ValueError(f"{path.name}: unknown target")
        if scenario["expect"] not in ("pass", "fail"):
            raise ValueError(f"{path.name}: expect must be pass or fail")
        if scenario["expect"] == "fail" and not scenario.get("reason"):
            raise ValueError(f"{path.name}: expected failures need a reason")
        if scenario["mode"] == "interaction" and "plan" not in scenario:
            raise ValueError(f"{path.name}: interaction scenarios need a plan")
        if scenario["display"] not in ("x11", "wayland"):
            raise ValueError(f"{path.name}: display must be x11 or wayland")
        if scenario["display"] == "wayland" and (
            scenario["mode"] != "interaction"
            or scenario["scale"] != 1.0
            or "fonts" in scenario
        ):
            raise ValueError(
                f"{path.name}: Wayland scenarios are interaction plans at scale 1 "
                "with the renderer's own fonts"
            )
        if "ime" in scenario and (
            not isinstance(scenario["ime"], dict)
            or set(scenario["ime"]) != {"engine"}
            or not isinstance(scenario["ime"]["engine"], str)
            or scenario["display"] != "x11"
            or scenario["mode"] != "interaction"
        ):
            raise ValueError(
                f'{path.name}: ime is {{"engine": "<ibus engine>"}} on an '
                "X11 interaction scenario"
            )
        for entry in scenario.get("tolerate_diagnostics", []):
            if set(entry) != {"message", "reason"}:
                raise ValueError(f"{path.name}: diagnostics need message and reason")
        for entry in scenario.get("ignore", []):
            if (
                set(entry) != {"id", "reason"}
                or not isinstance(entry["id"], str)
                or not entry["reason"]
                or scenario["mode"] != "interaction"
            ):
                raise ValueError(
                    f'{path.name}: ignore is [{{"id": "<element id>", "reason": "..."}}] '
                    "on an interaction scenario"
                )
        scenarios[path.stem] = scenario
    return scenarios


def capture_names(scenario):
    """Baseline names for each capture, in order."""
    if scenario["mode"] == "screenshot":
        return ["screenshot"]
    names = []
    for phase in scenario["plan"]["phases"]:
        if phase["op"] == "capture":
            names.append(phase.get("name", f"capture-{len(names) + 1:02d}"))
    return names


def build(targets, log):
    for name in targets:
        command = TARGETS[name]["build"]
        print(f"build {name}: {' '.join(command)}", flush=True)
        with log.open("a") as stream:
            stream.write(f"$ {' '.join(command)}\n")
            stream.flush()
            # Settings shows the app's commit; a fixed one keeps its
            # screenshots the same from commit to commit
            result = subprocess.run(
                command,
                cwd=REPOSITORY,
                stdout=stream,
                stderr=subprocess.STDOUT,
                env={
                    **os.environ,
                    "MOOSICBOX_GIT_HASH": "0000000000000000000000000000000000000000",
                },
            )
        if result.returncode:
            raise RuntimeError(f"building {name} failed; see {log}")


def dejavu_fonts():
    """The pinned shell's DejaVu files, with their hashes for the launcher."""
    config = Path(os.environ["FONTCONFIG_FILE"]).read_text()
    directory = Path(re.search(r"<dir>([^<]+)</dir>", config).group(1))
    fonts = {}
    for weight, file in (
        ("regular", "DejaVuSans.ttf"),
        ("bold", "DejaVuSans-Bold.ttf"),
    ):
        path = next(directory.rglob(file))
        fonts[weight] = (path, visual_compare.sha256(path))
    return fonts


def baseline_name(name, scenario):
    """Whose reference screenshots a scenario is compared with."""
    return scenario.get("same_as", name)


def wayland_launcher_command(scenario, directory, connection):
    target = TARGETS[scenario["target"]]
    plan = directory / "plan.json"
    plan.write_text(json.dumps(scenario["plan"], indent=1) + "\n")
    command = [
        sys.executable,
        "-B",
        str(WAYLAND_LAUNCHER),
        "--kind",
        target["kind"],
        "--executable",
        str(REPOSITORY / target["path"]),
        "--artifacts",
        str(directory / "native"),
        "--timeout",
        str(scenario.get("timeout", 120)),
        "--interaction-plan",
        str(plan),
    ]
    for entry in scenario.get("tolerate_diagnostics", []):
        command += ["--tolerate-diagnostic", entry["message"]]
    if connection:
        command += ["--connection", connection]
    args = scenario.get("args", target["args"])
    if args:
        command += ["--", *args]
    return command


def launcher_command(scenario, directory, connection, baseline):
    target = TARGETS[scenario["target"]]
    command = [
        sys.executable,
        "-B",
        str(IME_LAUNCHER if "ime" in scenario else LAUNCHER),
        "--kind",
        target["kind"],
        "--executable",
        str(REPOSITORY / target["path"]),
        "--artifacts",
        str(directory / "native"),
        "--scale",
        str(scenario["scale"]),
        "--timeout",
        str(scenario.get("timeout", 120)),
    ]
    for entry in scenario.get("tolerate_diagnostics", []):
        command += ["--tolerate-diagnostic", entry["message"]]
    if scenario.get("fonts") == "dejavu":
        for weight, (path, digest) in dejavu_fonts().items():
            command += [
                f"--font-{weight}",
                str(path),
                f"--font-{weight}-sha256",
                digest,
            ]
    if scenario["mode"] == "interaction":
        plan = directory / "plan.json"
        plan.write_text(json.dumps(scenario["plan"], indent=1) + "\n")
        command += ["--interaction-plan", str(plan)]
    else:
        command.append("--feedback-example")
        for required in scenario.get("required_ids", []):
            command += ["--required-id", required]
        if scenario.get("variant"):
            command += ["--variant", scenario["variant"]]
        if baseline is not None:
            command += ["--baseline", str(baseline)]
        if scenario.get("expect_mismatch"):
            command.append("--expect-mismatch")
    if connection:
        command += ["--connection", connection]
    if "ime" in scenario:
        command += ["--ime-engine", scenario["ime"]["engine"]]
    args = scenario.get("args", target["args"])
    if args:
        command += ["--", *args]
    return command


def ignored_rects(scenario, capture_path):
    """The rectangles of a capture its comparison ignores: those of the
    elements the scenario's `ignore` names, as the capture's own reply
    recorded them (`reply-NNNN.json` beside `capture-NNNN.png`), for what
    differs from machine to machine (a server's absolute paths). An element
    that isn't in the capture, or isn't visible, ignores nothing."""
    ids = {entry["id"] for entry in scenario.get("ignore", [])}
    reply = capture_path.with_name(
        capture_path.name.replace("capture-", "reply-").replace(".png", ".json")
    )
    if not ids or not reply.is_file():
        return []
    state = json.loads(reply.read_text()).get("state") or {}
    rects = []
    for node in (state.get("nodes") or {}).values():
        rect = node.get("rect_pixels")
        if node.get("id") in ids and node.get("visible") and rect:
            rects.append(rect)
    return rects


def capture_paths(scenario, directory):
    native = directory / "native"
    if scenario["mode"] == "screenshot":
        return [native / "screenshot.png"]
    return [
        native / "interaction" / f"capture-{index:04d}.png"
        for index in range(1, len(capture_names(scenario)) + 1)
    ]


def last_error(stderr):
    lines = [line for line in stderr.splitlines() if line.strip()]
    return lines[-1] if lines else None


def recorded_states(value):
    """Every app state in a recorded interaction file: `state.json` itself,
    a phase's `before`/`after`, a reply's `state`."""
    if isinstance(value, dict):
        if isinstance(value.get("nodes"), dict):
            yield value
        for child in value.values():
            yield from recorded_states(child)
    elif isinstance(value, list):
        for child in value:
            yield from recorded_states(child)


def direct_image_sources(directory, forbidden):
    """The image sources in a scenario's recorded states that start with
    `forbidden` (the stand-in YouTube's URL). The app must get every image
    through the server (`/files/...`), never from where a source keeps it."""
    found = set()
    interaction = directory / "native" / "interaction"
    for path in sorted(interaction.glob("*.json")):
        try:
            data = json.loads(path.read_text())
        except (OSError, json.JSONDecodeError):
            continue
        for state in recorded_states(data):
            for node in state["nodes"].values():
                source = node.get("src") or ""
                if source.startswith(forbidden):
                    found.add(source)
    return sorted(found)


def run_scenario(name, scenario, run_directory, template, options):
    directory = run_directory / name
    directory.mkdir()
    result = {
        "name": name,
        "description": scenario.get("description"),
        "expect": scenario["expect"],
        "reason": scenario.get("reason"),
        "artifacts": str(directory),
        "captures": [],
    }
    server = None
    baseline = None
    if scenario["display"] == "wayland" and not shutil.which("sway"):
        result.update(status="skipped", error="sway is not available")
        return result
    if "ime" in scenario and not shutil.which("ibus-daemon"):
        result.update(status="skipped", error="ibus-daemon is not available")
        return result
    if scenario.get("baseline_from"):
        source, capture = scenario["baseline_from"].split("/")
        baseline = BASELINES / source / f"{capture}.png"
        if not baseline.is_file():
            result.update(status="skipped", error=f"needs baseline {baseline.name}")
            return result
    youtube_url = None
    try:
        connection = None
        if scenario.get("server") == "seeded":
            root = seeded_server.clone(template, directory / "server")
            server = seeded_server.SeededServer(
                REPOSITORY / TARGETS["server"]["path"],
                root,
                youtube_sign_in=scenario.get("youtube_sign_in"),
            ).start()
            connection = server.url
            youtube_url = server.youtube.url
        if scenario["display"] == "wayland":
            command = wayland_launcher_command(scenario, directory, connection)
        else:
            command = launcher_command(scenario, directory, connection, baseline)
        (directory / "command.json").write_text(json.dumps(command, indent=1) + "\n")
        started = time.monotonic()
        process = subprocess.run(
            command, cwd=REPOSITORY, capture_output=True, text=True
        )
        result["seconds"] = round(time.monotonic() - started, 1)
        (directory / "launcher.log").write_text(process.stdout + process.stderr)
        result["launcher_exit"] = process.returncode
        if process.returncode:
            result["error"] = last_error(process.stderr)
    finally:
        if server is not None:
            result["youtube_images"] = sum(
                request.startswith("img:") for request in server.youtube.requests
            )
            server.stop()
    direct = direct_image_sources(directory, youtube_url) if youtube_url else []
    if direct:
        result["direct_images"] = direct
        result["error"] = (
            f"the app loaded {len(direct)} image(s) from the stand-in YouTube "
            f"instead of through the server, like {direct[0]}"
        )
    metadata = directory / "native" / "metadata.json"
    if metadata.is_file():
        data = json.loads(metadata.read_text())
        result["tolerated_diagnostics"] = data.get("tolerated_diagnostics", [])
    ran = result["launcher_exit"] == 0 and not direct
    tolerance = scenario.get("tolerance", {})
    mismatched = False
    for capture, path in zip(
        capture_names(scenario), capture_paths(scenario, directory)
    ):
        entry = {"name": capture, "path": str(path)}
        if not path.is_file():
            entry["status"] = "not-captured"
        else:
            entry.update(
                visual_compare.compare(
                    path,
                    BASELINES / baseline_name(name, scenario) / f"{capture}.png",
                    directory / "compare" / capture,
                    tolerance.get("channel", visual_compare.DEFAULT_CHANNEL_TOLERANCE),
                    tolerance.get("pixels", visual_compare.DEFAULT_PIXEL_BUDGET),
                    ignore=ignored_rects(scenario, path),
                )
            )
            if entry["status"] == "mismatch" or (
                entry["status"] == "missing-baseline" and not options.bless
            ):
                mismatched = True
        result["captures"].append(entry)
    passed = ran and (options.bless or not mismatched)
    if scenario["expect"] == "pass":
        result["status"] = "pass" if passed else "fail"
        if ran and mismatched and not result.get("error"):
            result["error"] = "captures differ from baselines (or have none)"
    else:
        # Running to completion is what the marker is about; baselines for a
        # newly passing scenario come from --bless once the marker is removed.
        result["status"] = "xpass" if ran else "xfail"
    return result


def bless(name, scenario, result, environment):
    """Replace this scenario's baselines with the run's captures."""
    if (
        result.get("launcher_exit") != 0
        or result.get("direct_images")
        or "same_as" in scenario
    ):
        # A `same_as` scenario is checked against another's baselines.
        return False
    target = BASELINES / name
    if target.exists():
        shutil.rmtree(target)
    target.mkdir(parents=True)
    captures = {}
    from PIL import Image

    for entry in result["captures"]:
        destination = target / f"{entry['name']}.png"
        shutil.copyfile(entry["path"], destination)
        with Image.open(destination) as image:
            size = list(image.size)
        captures[entry["name"]] = {
            "sha256": visual_compare.sha256(destination),
            "size": size,
        }
    manifest = visual_compare.load_manifest(MANIFEST)
    manifest["environment"] = environment
    manifest["scenarios"][name] = {"scale": scenario["scale"], "captures": captures}
    visual_compare.write_manifest(MANIFEST, manifest)
    return True


def markdown(results, run_directory, environment, drift):
    lines = [
        f"# egui visual suite: {run_directory.name}",
        "",
        f"Environment: `{json.dumps(environment, sort_keys=True)}`",
        "",
    ]
    if drift:
        lines += [
            f"Environment differs from the baseline manifest in: {', '.join(drift)}.",
            "",
        ]
    lines += ["| Scenario | Status | Captures | Notes |", "|---|---|---|---|"]
    for result in results:
        captures = ", ".join(
            f"{c['name']}={c['status']}"
            + (f" ({c['differing_pixels']}px)" if c.get("differing_pixels") else "")
            for c in result["captures"]
        )
        notes = result.get("error") or ""
        if result["status"] in ("xfail", "xpass"):
            notes = f"expected to fail: {result['reason']}" + (
                f" — got: {result.get('error')}" if result.get("error") else ""
            )
        if result.get("tolerated_diagnostics"):
            notes += f" Tolerated diagnostics: {result['tolerated_diagnostics']}"
        lines.append(
            f"| {result['name']} | {result['status']} | {captures} | {notes.replace('|', '/')} |"
        )
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument(
        "scenario", nargs="*", help="Run only these scenarios (shell-style patterns)"
    )
    parser.add_argument("--list", action="store_true", help="List scenarios and exit")
    parser.add_argument(
        "--bless",
        action="store_true",
        help="Write the captures of every scenario that ran to completion as its baselines",
    )
    parser.add_argument("--skip-build", action="store_true")
    parser.add_argument("--run", help="Run directory name (default: a timestamp)")
    parser.add_argument(
        "--skip-expected-failures",
        action="store_true",
        help="Do not run scenarios marked expected to fail",
    )
    options = parser.parse_args()
    scenarios = load_scenarios()
    if options.list:
        for name, scenario in scenarios.items():
            marker = (
                ""
                if scenario["expect"] == "pass"
                else f"  [expected fail: {scenario['reason']}]"
            )
            if scenario["display"] == "wayland":
                marker += "  [wayland]"
            print(f"{name}: {scenario.get('description', '')}{marker}")
        return 0
    unknown = [
        pattern
        for pattern in options.scenario
        if not fnmatch.filter(scenarios, pattern)
    ]
    if unknown:
        parser.error(f"no scenarios match: {unknown}")
    # Scenarios that compare against another scenario's baseline run last.
    selected = {
        name: scenario
        for name, scenario in sorted(
            scenarios.items(), key=lambda item: ("baseline_from" in item[1], item[0])
        )
        if (
            not options.scenario
            or any(fnmatch.fnmatch(name, pattern) for pattern in options.scenario)
        )
        and not (options.skip_expected_failures and scenario["expect"] == "fail")
    }
    if (
        "FONTCONFIG_FILE" not in os.environ
        or "HYPERCHAD_EGUI_XTST_LIBRARY" not in os.environ
    ):
        parser.error("run inside nix develop .#egui-visual-test (use run-visual-suite)")
    run_name = options.run or datetime.datetime.now().strftime("%Y%m%d-%H%M%S")
    run_directory = REPOSITORY / "target" / "egui-visual" / run_name
    run_directory.mkdir(parents=True)
    print(f"artifacts: {run_directory}", flush=True)
    targets = sorted({scenario["target"] for scenario in selected.values()})
    if any(scenario.get("server") == "seeded" for scenario in selected.values()):
        targets.append("server")
    if not options.skip_build:
        build(targets, run_directory / "build.log")
    template = None
    if "server" in targets:
        template = run_directory / "seeded-template"
        library = seeded_server.seeded_template(
            REPOSITORY / TARGETS["server"]["path"], template
        )
        print(
            f"seeded library: {len(library['albums'])} albums, "
            f"{len(library['artists'])} artists, {library['tracks']} tracks",
            flush=True,
        )
    results = []
    environment = None
    for name, scenario in selected.items():
        print(f"scenario {name} ...", end=" ", flush=True)
        result = run_scenario(name, scenario, run_directory, template, options)
        graphics = run_directory / name / "native" / "graphics.txt"
        if environment is None and graphics.is_file():
            environment = visual_compare.environment(REPOSITORY, graphics)
        if options.bless and result["status"] in ("pass", "xpass"):
            result["blessed"] = bless(name, scenario, result, environment)
        print(
            result["status"] + (f" ({result['error']})" if result.get("error") else "")
        )
        results.append(result)
    environment = environment or visual_compare.environment(REPOSITORY)
    recorded = visual_compare.load_manifest(MANIFEST)["environment"]
    drift = (
        visual_compare.environment_differences(recorded, environment)
        if recorded
        else []
    )
    summary = {
        "run": run_name,
        "environment": environment,
        "environment_drift": drift,
        "results": results,
    }
    (run_directory / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    report = markdown(results, run_directory, environment, drift)
    (run_directory / "summary.md").write_text(report)
    print(report)
    failed = [r["name"] for r in results if r["status"] == "fail"]
    surprising = [r["name"] for r in results if r["status"] == "xpass"]
    if surprising:
        print(f"Now passing (remove their expected-failure marker): {surprising}")
    if failed:
        print(f"FAILED: {failed}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
