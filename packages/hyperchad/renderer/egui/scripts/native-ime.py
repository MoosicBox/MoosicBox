#!/usr/bin/env python3
"""Run `native-screenshot.py` with a real input method on its private Xvfb.

winit's X11 input method support goes through XIM, so before the app starts
this launcher brings up, on the launcher's own private display:

* a private D-Bus session bus (`dbus-daemon --nofork` with a generated config
  that listens only in a short private directory);
* `ibus-daemon --xim` on that bus, with no panel, config or emoji processes,
  its own bus address in the same directory, and in-memory GSettings;
* the requested engine (`--ime-engine`, e.g. `m17n:t:latn-post`), selected
  with `ibus engine` and read back.

It waits until ibus's XIM bridge has registered itself in the display's
`XIM_SERVERS` root property, then launches the app with `XMODIFIERS=@im=ibus`.
Everything else is the X11 launcher: the plan's `text` phases type physical
keys through XTEST, ibus composes them, and assertions read the committed (or
preedit) value from the app's published state. All IME processes run in owned
process groups and stop with the display; `ime.log` and `dbus.log` are kept in
the artifacts and `metadata.json` records the engine under `ime`.

The shell exports `HYPERCHAD_EGUI_IBUS_COMPONENT_PATH` (ibus's and the
engine's component directories) and `HYPERCHAD_EGUI_IBUS_SCHEMAS` (ibus's
GSettings schemas); there is no other discovery.
"""

import ctypes
import importlib.util
import os
from pathlib import Path
import re
import select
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

ENGINE = re.compile(r"[A-Za-z0-9][A-Za-z0-9:_.-]{0,63}")
# ibus handles keys asynchronously over XIM: at XTEST speed (every key of a
# `text` phase in one burst) commits arrive late, out of order or not at all,
# so the IME launcher types one key at a time, and after each waits this long
# and then until the app is at rest: a key that arrives while a slow app is still
# busy with the one before is lost to the composition.
KEY_INTERVAL_SECONDS = 0.2
TOOLS = ("dbus-daemon", "ibus-daemon", "ibus")
# How long the IME stack may take to come up, within the overall deadline.
STARTUP_SECONDS = 15

BUS_CONFIG = """<!DOCTYPE busconfig PUBLIC
 "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:dir={directory}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"""


def split_arguments(argv):
    """`--ime-engine NAME` is this launcher's; everything else is passed to
    `native-screenshot.py` unchanged."""
    engine = None
    rest = []
    iterator = iter(argv)
    for argument in iterator:
        if argument == "--":
            rest.append(argument)
            rest.extend(iterator)
            break
        if argument == "--ime-engine":
            engine = next(iterator, None)
        elif argument.startswith("--ime-engine="):
            engine = argument.split("=", 1)[1]
        else:
            rest.append(argument)
    if engine is None or not ENGINE.fullmatch(engine):
        raise ValueError("--ime-engine NAME is required (for example m17n:t:latn-post)")
    if "--interaction-plan" not in rest and not any(
        a.startswith("--interaction-plan=") for a in rest
    ):
        raise ValueError("the IME launcher needs an --interaction-plan")
    return engine, rest


def ime_environment(base, runtime):
    """The IME processes' environment: the launcher's isolated app
    environment (HOME, XDG, DISPLAY, XAUTHORITY) plus the private buses."""
    component_path = os.environ.get("HYPERCHAD_EGUI_IBUS_COMPONENT_PATH")
    schemas = os.environ.get("HYPERCHAD_EGUI_IBUS_SCHEMAS")
    if not component_path or not schemas:
        raise ValueError(
            "missing HYPERCHAD_EGUI_IBUS_COMPONENT_PATH/HYPERCHAD_EGUI_IBUS_SCHEMAS; "
            "enter nix develop .#egui-visual-test"
        )
    env = dict(base)
    env.update(
        IBUS_COMPONENT_PATH=component_path,
        GSETTINGS_SCHEMA_DIR=schemas,
        GSETTINGS_BACKEND="memory",
        IBUS_ADDRESS=f"unix:path={runtime / 'ibus'}",
        NO_AT_BRIDGE="1",
    )
    return env


def start_bus(runtime, env, log, deadline):
    config = runtime / "bus.conf"
    config.write_text(BUS_CONFIG.format(directory=runtime))
    read_fd, write_fd = os.pipe()
    try:
        bus = subprocess.Popen(
            [
                "dbus-daemon",
                f"--config-file={config}",
                "--nofork",
                "--nopidfile",
                f"--print-address={write_fd}",
            ],
            env=env,
            stdout=log,
            stderr=subprocess.STDOUT,
            pass_fds=(write_fd,),
            start_new_session=True,
        )
        os.close(write_fd)
        write_fd = None
        wait = max(0.1, min(5, deadline - time.monotonic()))
        if not select.select([read_fd], [], [], wait)[0]:
            CAPTURE.stop(bus)
            raise TimeoutError("private D-Bus did not report its address")
        address = os.read(read_fd, 4096).decode().strip()
    finally:
        if write_fd is not None:
            os.close(write_fd)
        os.close(read_fd)
    if not address.startswith(f"unix:path={runtime}/"):
        CAPTURE.stop(bus)
        raise RuntimeError(f"private D-Bus listens outside its directory: {address}")
    return bus, address


def xim_servers(display, authority):
    """The display's `XIM_SERVERS` root property, as atom names."""
    library = os.environ.get("HYPERCHAD_EGUI_X11_LIBRARY")
    if not library:
        raise ValueError("missing HYPERCHAD_EGUI_X11_LIBRARY")
    c = ctypes
    x = c.CDLL(library)
    D, U, I, P = c.c_void_p, c.c_ulong, c.c_int, c.POINTER
    x.XOpenDisplay.argtypes, x.XOpenDisplay.restype = [c.c_char_p], D
    x.XCloseDisplay.argtypes, x.XCloseDisplay.restype = [D], I
    x.XDefaultRootWindow.argtypes, x.XDefaultRootWindow.restype = [D], U
    x.XInternAtom.argtypes, x.XInternAtom.restype = [D, c.c_char_p, I], U
    x.XGetAtomName.argtypes, x.XGetAtomName.restype = [D, U], c.c_void_p
    x.XFree.argtypes, x.XFree.restype = [c.c_void_p], I
    x.XGetWindowProperty.argtypes = [
        D, U, U, c.c_long, c.c_long, I, U, P(U), P(I), P(U), P(U), P(P(c.c_ubyte)),
    ]  # fmt: skip
    x.XGetWindowProperty.restype = I
    previous = os.environ.get("XAUTHORITY")
    os.environ["XAUTHORITY"] = authority
    try:
        connection = x.XOpenDisplay(display.encode())
    finally:
        if previous is None:
            os.environ.pop("XAUTHORITY", None)
        else:
            os.environ["XAUTHORITY"] = previous
    if not connection:
        raise RuntimeError("cannot open the private display for XIM_SERVERS")
    try:
        atom = x.XInternAtom(connection, b"XIM_SERVERS", 0)
        typ, fmt, count, after = U(), I(), U(), U()
        data = P(c.c_ubyte)()
        if x.XGetWindowProperty(
            connection,
            x.XDefaultRootWindow(connection),
            atom,
            0,
            64,
            0,
            4,  # XA_ATOM
            c.byref(typ),
            c.byref(fmt),
            c.byref(count),
            c.byref(after),
            c.byref(data),
        ):
            return []
        names = []
        try:
            atoms = c.cast(data, P(U))
            for index in range(count.value if data and fmt.value == 32 else 0):
                name = x.XGetAtomName(connection, atoms[index])
                if name:
                    names.append(c.string_at(name).decode())
                    x.XFree(name)
        finally:
            if data:
                x.XFree(data)
        return names
    finally:
        x.XCloseDisplay(connection)


def select_engine(engine, env, deadline):
    """Set the global engine once ibus answers, and read it back. (`ibus engine
    NAME` exits 1 even when it succeeds, so only the read-back counts.)"""
    last = "ibus did not answer"
    while time.monotonic() < deadline:
        result = subprocess.run(
            ["ibus", "engine", engine],
            env=env,
            capture_output=True,
            text=True,
            timeout=5,
        )
        current = subprocess.run(
            ["ibus", "engine"], env=env, capture_output=True, text=True, timeout=5
        )
        if current.returncode == 0 and current.stdout.strip() == engine:
            return
        last = (result.stderr or current.stderr or current.stdout).strip()
        time.sleep(0.1)
    raise TimeoutError(f"ibus engine {engine} was not selected: {last}")


def paced(input_method):
    """`NativeXTest.input`, typing `text` one key at a time and waiting after
    every key so the input method and the app have handled it before the next
    arrives."""

    def handled(self):
        self.flush_pause(KEY_INTERVAL_SECONDS)
        self.settle()

    def input(self, state, phase):
        if phase["op"] == "text":
            for character in phase["text"]:
                input_method(self, state, {**phase, "text": character})
                handled(self)
            return
        input_method(self, state, phase)
        if phase["op"] == "key":
            handled(self)

    return input


def prepare_ime(engine, runtime):
    """The `prepare` hook for `native-screenshot.py`'s main."""

    def prepare(env, artifacts, deadline, processes, logs):
        until = min(deadline, time.monotonic() + STARTUP_SECONDS)
        ime_env = ime_environment(env, runtime)
        bus_log = (artifacts / "dbus.log").open("wb")
        logs.append(bus_log)
        bus, address = start_bus(runtime, ime_env, bus_log, until)
        processes.append(bus)
        ime_env["DBUS_SESSION_BUS_ADDRESS"] = address
        ime_log = (artifacts / "ime.log").open("wb")
        logs.append(ime_log)
        daemon = subprocess.Popen(
            [
                "ibus-daemon",
                "--xim",
                "--panel=disable",
                "--emoji-extension=disable",
                "--config=disable",
                f"--address={ime_env['IBUS_ADDRESS']}",
                "--verbose",
            ],
            env=ime_env,
            stdout=ime_log,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )
        processes.append(daemon)
        select_engine(engine, ime_env, until)
        while "@server=ibus" not in xim_servers(env["DISPLAY"], env["XAUTHORITY"]):
            if daemon.poll() is not None:
                raise RuntimeError(f"ibus-daemon exited ({daemon.returncode})")
            if time.monotonic() >= until:
                raise TimeoutError("ibus did not register its XIM server")
            time.sleep(0.05)
        # The app reaches the input method through XIM only: no D-Bus.
        env["XMODIFIERS"] = "@im=ibus"
        version = subprocess.run(
            ["ibus", "version"], env=ime_env, capture_output=True, text=True, timeout=5
        ).stdout.strip()
        return {
            "ime": {
                "engine": engine,
                "framework": version or "ibus",
                "protocol": "XIM (ibus-x11) on the private display",
                "xmodifiers": env["XMODIFIERS"],
            }
        }

    return prepare


def main(argv=None):
    engine, rest = split_arguments(sys.argv[1:] if argv is None else argv)
    for tool in TOOLS:
        if not shutil.which(tool):
            raise ValueError(f"missing {tool}; enter nix develop .#egui-visual-test")
    # Unix socket paths are limited to 108 bytes, which the artifact directory
    # can exceed, so both buses live in a short private directory.
    runtime = Path(tempfile.mkdtemp(prefix="hc-ime-"))
    sys.argv = [str(SCRIPTS / "native-screenshot.py"), *rest]
    CAPTURE.NativeXTest.input = paced(CAPTURE.NativeXTest.input)
    try:
        CAPTURE.main(prepare=prepare_ime(engine, runtime))
    finally:
        shutil.rmtree(runtime, ignore_errors=True)


if __name__ == "__main__":

    def interrupted(signum, _frame):
        raise KeyboardInterrupt(f"received signal {signum}")

    signal.signal(signal.SIGTERM, interrupted)
    try:
        main()
    except (Exception, KeyboardInterrupt) as error:
        print(f"native-ime: {error}", file=sys.stderr)
        sys.exit(1)
