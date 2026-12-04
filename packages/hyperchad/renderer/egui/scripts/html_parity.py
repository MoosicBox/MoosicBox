#!/usr/bin/env python3
"""Compare egui element rectangles with the HTML renderer's (report only).

Run in the hyperchad-web shell after a visual suite run:

    nix develop .#hyperchad-web --command python3 -B \\
        packages/hyperchad/renderer/egui/scripts/html_parity.py \\
        --egui-run target/egui-visual/<run>

It builds the app with the vanilla-js HTML renderer (into its own target
directory), serves it against a copy of that run's seeded moosicbox_server,
measures every page in `parity.json` in headless Chromium (html_parity.mjs)
and compares rectangles by element id, and by anchor href where the href is
unique on the page, with the egui `state.json` captured by the matching
scenario. Results go to <run>/parity/parity.{json,md} with Chromium
screenshots. The exit status is zero unless the tooling itself fails: this is
a report, not a gate.
"""

import argparse
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time
import urllib.error
import urllib.request

SCRIPTS = Path(__file__).resolve().parent
REPOSITORY = SCRIPTS.parents[4]
WEB = REPOSITORY / "packages/hyperchad/renderer/vanilla_js/web"
TARGET_DIR = REPOSITORY / "target/egui-visual-html"
APP = TARGET_DIR / "debug/moosicbox_app_native"
# The actix HTML server reads PORT at compile time (default_env_u16!), not at
# run time, so the parity build bakes in its own port.
HTML_PORT = 47913
BUILD = [
    "cargo", "build", "-p", "moosicbox_app_native", "--no-default-features",
    "--features", "dev,vanilla-js,actix", "--bin", "moosicbox_app_native",
    "--target-dir", str(TARGET_DIR),
]  # fmt: skip

sys.path.insert(0, str(SCRIPTS))
import seeded_server  # noqa: E402
import visual_suite  # noqa: E402

SPEC = importlib.util.spec_from_file_location(
    "launcher", SCRIPTS / "native-screenshot.py"
)
LAUNCHER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(LAUNCHER)


def egui_state(run, reference):
    """The exact captured state for `scenario/capture`, or None."""
    scenario_name, capture = reference.split("/")
    scenario = visual_suite.load_scenarios()[scenario_name]
    names = visual_suite.capture_names(scenario)
    if capture not in names:
        raise ValueError(f"{reference}: no such capture")
    reply = (
        run
        / scenario_name
        / "native/interaction"
        / f"reply-{names.index(capture) + 1:04d}.json"
    )
    if not reply.is_file():
        return None
    return json.loads(reply.read_text())["state"]


def egui_elements(state, scale):
    """Visible egui rectangles by id, and by href for hrefs unique on the page."""
    by_id, anchors = {}, {}
    for node in state["nodes"].values():
        if not node["visible"]:
            continue
        rect = [value / scale for value in node["rect_pixels"]]
        if node["id"]:
            by_id[node["id"]] = dict(rect=rect, tag=node["tag"], text=node["text"])
        if node["tag"] == "anchor" and node["href"]:
            anchors.setdefault(node["href"], []).append(rect)
    return by_id, {href: rects[0] for href, rects in anchors.items() if len(rects) == 1}


def html_elements(page):
    by_id = {
        element["id"]: element
        for element in page["ids"]
        if element["visible"] and element["id"]
    }
    anchors = {}
    for element in page["anchors"]:
        if element["visible"]:
            anchors.setdefault(element["href"], []).append(element["rect"])
    return by_id, {href: rects[0] for href, rects in anchors.items() if len(rects) == 1}


def delta(a, b):
    return max(abs(x - y) for x, y in zip(a, b))


def compare_page(name, html_page, state, tolerance, scale):
    result = dict(page=name, html_url=html_page["url"])
    if state is None:
        result["status"] = "no egui capture (the scenario did not reach it)"
        return result
    egui_ids, egui_anchors = egui_elements(state, scale)
    html_ids, html_anchors = html_elements(html_page)
    pairs = [
        (f"#{key}", html_ids[key]["rect"], egui_ids[key]["rect"])
        for key in sorted(set(html_ids) & set(egui_ids))
    ] + [
        (f"a[href={href}]", html_anchors[href], egui_anchors[href])
        for href in sorted(set(html_anchors) & set(egui_anchors))
    ]
    compared = [
        dict(key=key, html=html, egui=egui, delta=round(delta(html, egui), 1))
        for key, html, egui in pairs
    ]
    result.update(
        status="compared",
        matched=sum(entry["delta"] <= tolerance for entry in compared),
        mismatched=sorted(
            (entry for entry in compared if entry["delta"] > tolerance),
            key=lambda entry: -entry["delta"],
        ),
        html_only=sorted(
            [f"#{key}" for key in set(html_ids) - set(egui_ids)]
            + [f"a[href={href}]" for href in set(html_anchors) - set(egui_anchors)]
        ),
        egui_only=sorted(
            [f"#{key}" for key in set(egui_ids) - set(html_ids)]
            + [f"a[href={href}]" for href in set(egui_anchors) - set(html_anchors)]
        ),
    )
    return result


def report(results, tolerance, output):
    lines = [
        "# egui vs HTML element rectangles",
        "",
        "Report only. Rectangles are CSS pixels clipped by the viewport and by "
        f"clipping ancestors; a pair matches when every edge is within {tolerance}px. Keys are element ids, and anchor hrefs "
        "that are unique on the page in both renderers.",
        "",
        "| Page | Matched | Mismatched | HTML only | egui only | Note |",
        "|---|---|---|---|---|---|",
    ]
    worst = []
    for result in results:
        if result["status"] != "compared":
            lines.append(f"| {result['page']} | | | | | {result['status']} |")
            continue
        lines.append(
            f"| {result['page']} | {result['matched']} | {len(result['mismatched'])} "
            f"| {len(result['html_only'])} | {len(result['egui_only'])} | |"
        )
        worst += [dict(page=result["page"], **entry) for entry in result["mismatched"]]
    fmt = lambda rect: " ".join(str(round(v)) for v in rect)  # noqa: E731
    # Shared chrome (sidebar, player bar) mismatches the same way on every
    # page: report each distinct mismatch once, with the pages it occurs on.
    grouped = {}
    for entry in worst:
        key = (entry["key"], fmt(entry["html"]), fmt(entry["egui"]))
        grouped.setdefault(key, dict(entry, pages=[]))["pages"].append(entry["page"])
    lines += [
        "",
        "## Worst mismatches",
        "",
        "| Element | HTML [x y w h] | egui [x y w h] | Max edge delta | Pages |",
        "|---|---|---|---|---|",
    ]
    for (key, html, egui), entry in sorted(
        grouped.items(), key=lambda item: -item[1]["delta"]
    )[:30]:
        pages = entry["pages"]
        where = ", ".join(pages) if len(pages) <= 3 else f"{len(pages)} pages"
        lines.append(f"| `{key}` | {html} | {egui} | {entry['delta']} | {where} |")
    missing = [
        (result["page"], result["html_only"])
        for result in results
        if result.get("html_only")
    ]
    if missing:
        lines += ["", "## Visible in HTML but not in egui", ""]
        lines += [f"* {page}: {', '.join(keys[:20])}" for page, keys in missing]
    (output / "parity.md").write_text("\n".join(lines) + "\n")
    return "\n".join(lines)


def parity_font(config):
    """The font the egui app paints with, for the browser page, or None."""
    font = config.get("font")
    if font is None:
        return None
    faces = [
        dict(weight=int(weight), path=str(REPOSITORY / path))
        for weight, path in font["faces"].items()
    ]
    return dict(family=font["family"], size=font["size"], faces=faces)


def start_app(directory, url, port):
    state = directory / "app-state"
    config = state / "moosicbox"
    for path in (state, config, state / "logs"):
        path.mkdir(parents=True, exist_ok=True)
    LAUNCHER.persist_connection(config, url)
    env = {
        key: os.environ[key] for key in ("PATH", "LD_LIBRARY_PATH") if key in os.environ
    }
    env.update(
        HOME=str(state),
        MOOSICBOX_CONFIG_DIR=str(config),
        MOOSICBOX_STATE_DIR=str(state),
        MOOSICBOX_LOG_DIR=str(state / "logs"),
        PORT=str(port),
        RUST_LOG="warn",
        TZ="UTC",
    )
    log = (directory / "html-app.log").open("wb")
    process = subprocess.Popen(
        [str(APP), "serve"], cwd=state, env=env, stdout=log, stderr=subprocess.STDOUT,
        start_new_session=True,
    )  # fmt: skip
    log.close()
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise RuntimeError(f"HTML app exited; see {directory / 'html-app.log'}")
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{port}/", timeout=2):
                return process
        except (urllib.error.URLError, OSError):
            time.sleep(0.25)
    raise TimeoutError("HTML app did not start")


def stop(process):
    import signal

    try:
        os.killpg(process.pid, signal.SIGTERM)
        process.wait(timeout=5)
    except (ProcessLookupError, subprocess.TimeoutExpired):
        os.killpg(process.pid, signal.SIGKILL)


def latest_run():
    runs = sorted(
        (
            path
            for path in (REPOSITORY / "target/egui-visual").glob("*")
            if (path / "seeded-template").is_dir()
        ),
        key=lambda path: path.stat().st_mtime,
    )
    if not runs:
        raise SystemExit(
            "no suite run with a seeded server; run run-visual-suite first"
        )
    return runs[-1]


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument(
        "--egui-run", type=Path, help="Suite run directory (default: latest)"
    )
    parser.add_argument("--skip-build", action="store_true")
    options = parser.parse_args()
    run = (options.egui_run or latest_run()).resolve()
    config = json.loads((SCRIPTS / "parity.json").read_text())
    tolerance = config["tolerance_pixels"]
    output = run / "parity"
    if output.exists():
        shutil.rmtree(output)
    output.mkdir()
    if not options.skip_build:
        subprocess.run(
            BUILD, cwd=REPOSITORY, check=True, env=dict(os.environ, PORT=str(HTML_PORT))
        )
    if not (WEB / "node_modules/playwright").is_dir():
        subprocess.run(["pnpm", "install", "--frozen-lockfile"], cwd=WEB, check=True)
    root = seeded_server.clone(run / "seeded-template", output / "server")
    server = seeded_server.SeededServer(
        REPOSITORY / visual_suite.TARGETS["server"]["path"], root
    )
    server.start()
    app = None
    try:
        port = HTML_PORT
        app = start_app(output, server.url, port)
        pages = output / "pages.json"
        pages.write_text(
            json.dumps(
                dict(
                    base_url=f"http://127.0.0.1:{port}",
                    viewport=config["viewport"],
                    font=parity_font(config),
                    scrollbar=config.get("scrollbar"),
                    pages=config["pages"],
                )
            )
        )
        # The shell's LD_LIBRARY_PATH (GUI libraries) breaks the Nix Chromium.
        browser_env = {k: v for k, v in os.environ.items() if k != "LD_LIBRARY_PATH"}
        subprocess.run(
            ["node", str(SCRIPTS / "html_parity.mjs"), str(pages), str(output)],
            check=True,
            env=browser_env,
        )
    finally:
        if app is not None:
            stop(app)
        server.stop()
    html = json.loads((output / "html.json").read_text())
    results = []
    for page in config["pages"]:
        scenario = page["egui"].split("/")[0]
        scale = visual_suite.load_scenarios()[scenario]["scale"]
        results.append(
            compare_page(
                page["name"],
                html[page["name"]],
                egui_state(run, page["egui"]),
                tolerance,
                scale,
            )
        )
    (output / "parity.json").write_text(json.dumps(results, indent=1) + "\n")
    print(report(results, tolerance, output))
    print(f"\nreport: {output / 'parity.md'}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
