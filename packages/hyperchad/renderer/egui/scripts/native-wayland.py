#!/usr/bin/env python3
"""Run an explicitly supplied native HyperChad/MoosicBox executable on a private
headless Weston (Wayland) and drive an observation-only interaction plan.

The X11 launcher (`native-screenshot.py`) drives input through XTEST. Weston has
no input-injection protocol (its test plugin is not shipped) and the app's
interaction protocol deliberately exposes no input, so this launcher accepts
only plans that observe: `capture`, `assert`, `scale`, `pixels` and `sticky`.
Captures come from the app's own `ViewportCommand::Screenshot` through the
interaction protocol, which needs no display-server support.

The app must prove it ran on Wayland: its log has to report
`platform window=Ok("Wayland")` (the renderer's `feedback` feature logs it at
startup) and an llvmpipe adapter. `DISPLAY` is never set, so winit cannot fall
back to X11.
"""

import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import signal
import subprocess
import sys
import tempfile
import time

SCRIPTS = Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location(
    "native_capture", SCRIPTS / "native-screenshot.py"
)
CAPTURE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CAPTURE)

# Operations that only read the app's published state or its own captures.
OBSERVATION_OPS = {"capture", "assert", "scale", "pixels", "sticky"}
PLATFORM_LINE = re.compile(
    r"HyperChad native platform window=(?P<window>\S+) display=(?P<display>\S+)"
)
ADAPTER_LINE = re.compile(r"HyperChad native renderer=(?P<renderer>.*)")


def arguments(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--executable", required=True, type=Path)
    parser.add_argument("--kind", required=True, choices=("hyperchad", "moosicbox"))
    parser.add_argument(
        "--artifacts",
        required=True,
        type=Path,
        help="New directory; logs, isolated state, captures and metadata are retained",
    )
    parser.add_argument("--interaction-plan", required=True, type=Path)
    parser.add_argument(
        "--output-size",
        default="1000x600",
        help="Headless output size WIDTHxHEIGHT; kiosk-shell gives the window "
        "exactly this size (default: 1000x600, the app's own window size)",
    )
    parser.add_argument(
        "--timeout",
        type=float,
        default=45,
        help="Overall deadline in seconds (1..300; default: 45)",
    )
    parser.add_argument(
        "--tolerate-diagnostic",
        action="append",
        default=[],
        metavar="MESSAGE",
        help="A known host diagnostic (exact message) that does not block settling",
    )
    parser.add_argument(
        "--connection",
        help="Seeded mode: persist this loopback moosicbox_server URL as the app's "
        "only connection",
    )
    parser.add_argument(
        "args",
        nargs=argparse.REMAINDER,
        help="Arguments after -- are passed verbatim; do not supply real state paths",
    )
    options = parser.parse_args(argv)
    if not 1 <= options.timeout <= 300:
        parser.error("--timeout must be in 1..300")
    size = re.fullmatch(r"(\d{2,4})x(\d{2,4})", options.output_size)
    if not size:
        parser.error("--output-size must be WIDTHxHEIGHT")
    options.output_size = (int(size.group(1)), int(size.group(2)))
    if any("\n" in message or not message for message in options.tolerate_diagnostic):
        parser.error("--tolerate-diagnostic messages must be single nonempty lines")
    if options.connection is not None:
        if options.kind != "moosicbox":
            parser.error("--connection requires --kind moosicbox")
        if not CAPTURE.loopback_url(options.connection):
            parser.error("--connection must be an http://127.0.0.1:<port> URL")
    return options


def validate_observation_plan(plan, seeded=False):
    """The X11 plan rules, restricted to operations that need no input."""
    plan = CAPTURE.validate_plan(plan, seeded=seeded)
    for phase in plan["phases"]:
        if phase["op"] not in OBSERVATION_OPS:
            raise ValueError(
                f"Wayland plans cannot use {phase['op']!r}: Weston has no input "
                "injection, so only capture/assert/scale/pixels/sticky are supported"
            )
    return plan


class WaylandObserver:
    """Stands in for `NativeXTest`: Wayland has no global window IDs or input
    injection here, so it checks that the host keeps one window and refuses
    input."""

    def __init__(self):
        self.window = None

    def verify(self, state):
        if self.window is not None and state["window_id"] != self.window:
            raise ValueError("native Wayland surface identity changed")
        self.window = state["window_id"]

    def input(self, _state, phase):
        raise ValueError(f"Wayland launcher has no input path for {phase['op']!r}")


def platform_evidence(log_text):
    """What the app reported about its window system and renderer."""
    platform = PLATFORM_LINE.search(log_text)
    adapter = ADAPTER_LINE.search(log_text)
    evidence = {
        "window": platform.group("window") if platform else None,
        "display": platform.group("display") if platform else None,
        "renderer": adapter.group("renderer").strip() if adapter else None,
    }
    if evidence["window"] != 'Ok("Wayland")' or evidence["display"] != 'Ok("Wayland")':
        raise RuntimeError(f"app did not report a Wayland window: {evidence}")
    if not evidence["renderer"] or "llvmpipe" not in evidence["renderer"].lower():
        raise RuntimeError(f"app did not report the llvmpipe adapter: {evidence}")
    return evidence


def start_weston(runtime, socket, size, log, env, deadline):
    weston = subprocess.Popen(
        [
            "weston",
            "--backend=headless",
            "--renderer=pixman",
            # Kiosk gives the one window the whole output, so its size is fixed,
            # and starts no shell clients of its own.
            "--shell=kiosk",
            f"--socket={socket}",
            f"--width={size[0]}",
            f"--height={size[1]}",
            "--idle-time=0",
            "--no-config",
        ],
        env=env,
        stdout=log,
        stderr=subprocess.STDOUT,
        start_new_session=True,
    )
    path = runtime / socket
    until = min(deadline, time.monotonic() + 10)
    while time.monotonic() < until:
        if weston.poll() is not None:
            raise RuntimeError(f"weston exited ({weston.returncode}); see weston.log")
        if path.is_socket():
            return weston
        time.sleep(0.05)
    CAPTURE.stop(weston)
    raise TimeoutError("weston did not create its socket")


def main(argv=None):
    options = arguments(argv)
    CAPTURE.TOLERATED_DIAGNOSTICS[:] = options.tolerate_diagnostic
    seeded = options.connection is not None
    plan = validate_observation_plan(
        CAPTURE.bounded_json(options.interaction_plan), seeded=seeded
    )
    executable = options.executable.absolute()
    executable.resolve(strict=True)
    if not executable.is_file() or not os.access(executable, os.X_OK):
        raise ValueError("--executable must name an executable file")
    if not shutil.which("weston"):
        raise ValueError("missing weston; enter nix develop .#egui-visual-test")
    artifacts = options.artifacts.resolve()
    artifacts.mkdir(mode=0o700)
    state = artifacts / "state"
    state.mkdir(mode=0o700)
    env = {
        key: os.environ[key]
        for key in (
            "PATH",
            "LD_LIBRARY_PATH",
            "LIBGL_DRIVERS_PATH",
            "FONTCONFIG_FILE",
            "VK_ICD_FILENAMES",
            "__EGL_VENDOR_LIBRARY_FILENAMES",
        )
        if key in os.environ
    }
    env.update(
        HOME=str(state),
        LANG="C.UTF-8",
        LC_ALL="C.UTF-8",
        TZ="UTC",
        LIBGL_ALWAYS_SOFTWARE="1",
        GALLIUM_DRIVER="llvmpipe",
        WGPU_BACKEND="gl",
        EGL_PLATFORM="wayland",
        RUST_LOG="info",
    )
    for name, directory in (
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_STATE_HOME", "local-state"),
        ("XDG_CACHE_HOME", "cache"),
        ("TMPDIR", "tmp"),
    ):
        path = state / directory
        path.mkdir(mode=0o700)
        env[name] = str(path)
    config_root = state / "moosicbox"
    config_root.mkdir(mode=0o700)
    env["MOOSICBOX_CONFIG_DIR"] = str(config_root)
    if seeded:
        CAPTURE.persist_connection(config_root, options.connection)
        alsa = state / "alsa.conf"
        alsa.write_text("pcm.!default { type null }\nctl.!default { type hw card 0 }\n")
        env["ALSA_CONFIG_PATH"] = str(alsa)
    env["MOOSICBOX_STATE_DIR"] = env["XDG_STATE_HOME"]
    log_root = state / "logs"
    log_root.mkdir(mode=0o700)
    env["MOOSICBOX_LOG_DIR"] = str(log_root)
    # A Unix socket path is limited to 108 bytes, which the artifact directory
    # can exceed, so the runtime directory (and socket) lives in a short private
    # temporary directory, removed afterwards.
    runtime = Path(tempfile.mkdtemp(prefix="hc-wl-"))
    env["XDG_RUNTIME_DIR"] = str(runtime)
    socket = f"wayland-hc-{secrets.token_hex(4)}"
    interaction_dir = artifacts / "interaction"
    interaction_dir.mkdir(mode=0o700)
    nonce = secrets.token_hex(32)
    env["HYPERCHAD_EGUI_INTERACTION_DIR"] = str(interaction_dir)
    env["HYPERCHAD_EGUI_INTERACTION_NONCE"] = nonce
    if options.tolerate_diagnostic:
        env["HYPERCHAD_EGUI_INTERACTION_TOLERATE"] = "\n".join(
            options.tolerate_diagnostic
        )
    with executable.open("rb") as executable_file:
        executable_hash = hashlib.file_digest(executable_file, "sha256").hexdigest()
    metadata = {
        "status": "starting",
        "kind": options.kind,
        "executable": str(executable),
        "executable_sha256": executable_hash,
        "protocol": "wayland",
        "compositor": "weston headless (pixman, kiosk-shell)",
        "output_size": list(options.output_size),
        "software_graphics": True,
        "state_root": str(state),
        "argv": options.args,
        "connection": options.connection,
        "input": "none: Weston has no input injection; observation-only plan",
    }
    processes = []
    logs = []
    start = time.monotonic()
    deadline = start + options.timeout
    try:
        weston_log = (artifacts / "weston.log").open("wb")
        logs.append(weston_log)
        weston_env = {**env, "XDG_RUNTIME_DIR": str(runtime)}
        processes.append(
            start_weston(
                runtime, socket, options.output_size, weston_log, weston_env, deadline
            )
        )
        env["WAYLAND_DISPLAY"] = socket
        metadata["wayland_display"] = socket
        if shutil.which("eglinfo"):
            try:
                graphics = CAPTURE.run(["eglinfo", "-B", "-p", "wayland"], env)
                (artifacts / "graphics.txt").write_text(graphics)
            except (subprocess.SubprocessError, OSError) as error:
                (artifacts / "graphics.txt").write_text(f"eglinfo failed: {error}\n")
        app_log = (artifacts / "app.log").open("wb")
        logs.append(app_log)
        app_args = options.args[1:] if options.args[:1] == ["--"] else options.args
        if "DISPLAY" in env:
            raise RuntimeError("X11 must be unreachable from the Wayland app")
        app = subprocess.Popen(
            [str(executable), *app_args],
            cwd=state,
            env=env,
            stdout=app_log,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )
        processes.append(app)
        metadata["app_pid"] = app.pid
        metadata.update(
            CAPTURE.InteractionConsumer(
                interaction_dir, nonce, app, deadline, WaylandObserver()
            ).execute(plan)
        )
        app_log.flush()
        metadata["platform"] = platform_evidence(
            (artifacts / "app.log").read_text(errors="replace")
        )
        print(
            f"Wayland interaction evidence retained in {interaction_dir}: "
            f"{metadata['platform']}"
        )
    except BaseException as error:
        metadata.update(status="failed", error=str(error))
        raise
    finally:
        for process in reversed(processes):
            CAPTURE.stop(process)
        for log in logs:
            log.close()
        shutil.rmtree(runtime, ignore_errors=True)
        metadata["tolerated_diagnostics"] = sorted(CAPTURE.OBSERVED_TOLERATED)
        metadata["elapsed_seconds"] = round(time.monotonic() - start, 3)
        (artifacts / "metadata.json").write_text(json.dumps(metadata, indent=2) + "\n")


if __name__ == "__main__":

    def interrupted(signum, _frame):
        raise KeyboardInterrupt(f"received signal {signum}")

    signal.signal(signal.SIGTERM, interrupted)
    try:
        main()
    except (Exception, KeyboardInterrupt) as error:
        print(f"native-wayland: {error}", file=sys.stderr)
        sys.exit(1)
