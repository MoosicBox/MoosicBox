#!/usr/bin/env python3
"""Run an explicitly supplied native HyperChad/MoosicBox executable on a private
headless sway (Wayland) and drive the same interaction plans as the X11
launcher, input included.

`native-screenshot.py` injects input with XTEST. Here sway (wlroots, headless
backend, pixman renderer) offers the `zwlr_virtual_pointer_v1` and
`zwp_virtual_keyboard_v1` protocols, and a small pywayland client creates one
virtual pointer and one virtual keyboard (with a real `us` keymap compiled by
libxkbcommon) on its seat. Plans, selectors and the device-neutral input steps
(`input_actions`) are the X11 launcher's own. Sway's IPC stands in for
`_NET_WM_PID`: before every phase the app's one view must be owned by the
launched PID, an xdg-shell (native Wayland) surface, focused, and exactly the
client size the app reports. Captures come from the app's own
`ViewportCommand::Screenshot` through the interaction protocol.

The app must prove it ran on Wayland: its log has to report
`platform window=Ok("Wayland")` (the renderer's `feedback` feature logs it at
startup) and an llvmpipe adapter. `DISPLAY` is never set and sway runs without
Xwayland, so winit cannot fall back to X11.
"""

import argparse
import ctypes
import hashlib
import importlib
import importlib.util
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import signal
import socket as sockets
import struct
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

PLATFORM_LINE = re.compile(
    r"HyperChad native platform window=(?P<window>\S+) display=(?P<display>\S+)"
)
ADAPTER_LINE = re.compile(r"HyperChad native renderer=(?P<renderer>.*)")

# The protocol files (from `$HYPERCHAD_EGUI_WLR_PROTOCOLS`) the input client
# is generated from, and the core interfaces they refer to.
INPUT_PROTOCOLS = (
    "wlr-virtual-pointer-unstable-v1.xml",
    "virtual-keyboard-unstable-v1.xml",
)
CORE_INTERFACES = ("wl_seat", "wl_output")
# linux/input-event-codes.h
POINTER_BUTTONS = {"left": 0x110, "right": 0x111}
# What one wheel tick scrolls (libinput's convention); `discrete` makes winit
# report it as one line, like a real wheel. (An XTEST button 4/5 click is two
# lines: winit's X11 backend counts its press and its release.)
WHEEL_TICK = 15.0
# Sway's IPC message types.
IPC_COMMAND, IPC_GET_OUTPUTS, IPC_GET_TREE = 0, 3, 4
IPC_MAGIC = b"i3-ipc"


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
        help="Headless output size WIDTHxHEIGHT; the one tiled, borderless window "
        "gets exactly this size (default: 1000x600, the app's own window size)",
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
        help="Seeded mode: persist this loopback moosicbox-server URL as the app's "
        "only connection",
    )
    parser.add_argument(
        "--xkbcommon-library",
        type=Path,
        default=CAPTURE.env_path("HYPERCHAD_EGUI_XKBCOMMON_LIBRARY"),
        help="libxkbcommon for the virtual keyboard's keymap "
        "(default: $HYPERCHAD_EGUI_XKBCOMMON_LIBRARY)",
    )
    parser.add_argument(
        "--protocols",
        type=Path,
        default=CAPTURE.env_path("HYPERCHAD_EGUI_WLR_PROTOCOLS"),
        help="Directory with the virtual pointer/keyboard protocol XML "
        "(default: $HYPERCHAD_EGUI_WLR_PROTOCOLS)",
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


def sway_ipc(path, kind, payload=""):
    """One request on sway's IPC socket; the JSON reply."""
    body = payload.encode()
    with sockets.socket(sockets.AF_UNIX, sockets.SOCK_STREAM) as connection:
        connection.settimeout(5)
        connection.connect(str(path))
        connection.sendall(IPC_MAGIC + struct.pack("=II", len(body), kind) + body)

        def read(count):
            data = b""
            while len(data) < count:
                chunk = connection.recv(count - len(data))
                if not chunk:
                    raise RuntimeError("sway closed its IPC socket")
                data += chunk
            return data

        header = read(len(IPC_MAGIC) + 8)
        if not header.startswith(IPC_MAGIC):
            raise RuntimeError("unexpected sway IPC reply")
        length, _ = struct.unpack("=II", header[len(IPC_MAGIC) :])
        return json.loads(read(length))


def views(node):
    """Every application view in a sway tree."""
    if node.get("type") in ("con", "floating_con") and node.get("pid"):
        yield node
    for child in node.get("nodes", []) + node.get("floating_nodes", []):
        yield from views(child)


def owned_view(tree, pid):
    """The launched app's one view, which must be a native Wayland surface."""
    found = list(views(tree))
    if len(found) != 1 or found[0]["pid"] != pid:
        raise ValueError(
            "the private compositor must show exactly one view, owned by the app "
            f"(views: {[(view.get('pid'), view.get('app_id')) for view in found]})"
        )
    view = found[0]
    if view.get("shell") != "xdg_shell":
        raise ValueError(
            f"app view is not a native Wayland surface: {view.get('shell')}"
        )
    return view


class Keymap:
    """A `us` keymap compiled by libxkbcommon, and the modifier state the
    virtual keyboard's own key events imply (the compositor does not derive it
    from a virtual keyboard: the client sends it)."""

    def __init__(self, library):
        if not library or not library.is_absolute() or not library.is_file():
            raise ValueError("--xkbcommon-library must be an explicit absolute file")
        c = ctypes
        self.xkb = xkb = c.CDLL(str(library))
        libc = c.CDLL(None)
        U32, P = c.c_uint32, c.c_void_p

        class RuleNames(c.Structure):
            _fields_ = [
                (name, c.c_char_p)
                for name in ("rules", "model", "layout", "variant", "options")
            ]

        for name, args, result in (
            ("xkb_context_new", [c.c_int], P),
            ("xkb_keymap_new_from_names", [P, c.POINTER(RuleNames), c.c_int], P),
            ("xkb_keymap_get_as_string", [P, c.c_int], P),
            ("xkb_keymap_min_keycode", [P], U32),
            ("xkb_keymap_max_keycode", [P], U32),
            ("xkb_keymap_num_levels_for_key", [P, U32, U32], U32),
            (
                "xkb_keymap_key_get_syms_by_level",
                [P, U32, U32, U32, c.POINTER(c.POINTER(U32))],
                c.c_int,
            ),
            ("xkb_keysym_from_name", [c.c_char_p, c.c_int], U32),
            ("xkb_utf32_to_keysym", [U32], U32),
            ("xkb_state_new", [P], P),
            ("xkb_state_update_key", [P, U32, c.c_int], c.c_int),
            ("xkb_state_serialize_mods", [P, c.c_int], U32),
            ("xkb_state_serialize_layout", [P, c.c_int], U32),
        ):
            function = getattr(xkb, name)
            function.argtypes, function.restype = args, result
        libc.free.argtypes = [P]
        context = xkb.xkb_context_new(0)
        names = RuleNames(b"evdev", b"pc105", b"us", b"", b"")
        self.keymap = xkb.xkb_keymap_new_from_names(context, c.byref(names), 0)
        if not context or not self.keymap:
            raise ValueError("libxkbcommon could not compile the us keymap")
        text = xkb.xkb_keymap_get_as_string(self.keymap, 1)
        self.text = c.string_at(text) + b"\0"
        libc.free(text)
        self.state = xkb.xkb_state_new(self.keymap)
        # keysym -> (level, keycode): the lowest level, then the lowest code.
        self.keys = {}
        for code in range(
            xkb.xkb_keymap_min_keycode(self.keymap),
            xkb.xkb_keymap_max_keycode(self.keymap) + 1,
        ):
            for level in range(xkb.xkb_keymap_num_levels_for_key(self.keymap, code, 0)):
                syms = c.POINTER(U32)()
                count = xkb.xkb_keymap_key_get_syms_by_level(
                    self.keymap, code, 0, level, c.byref(syms)
                )
                for index in range(count):
                    key = (level, code)
                    self.keys[syms[index]] = min(self.keys.get(syms[index], key), key)

    def named(self, name):
        """The keycode of an unshifted named key (`Escape`, `Control_L`...)."""
        found = self.keys.get(self.xkb.xkb_keysym_from_name(name.encode(), 0))
        if not found or found[0] != 0:
            raise ValueError(f"key unavailable in the virtual keymap: {name}")
        return found[1]

    def character(self, char):
        """The keycode of a character and whether it needs Shift (level 2)."""
        found = self.keys.get(self.xkb.xkb_utf32_to_keysym(ord(char)))
        if not found:
            raise ValueError("text character not in the virtual keymap")
        if found[0] > 1:
            raise ValueError("text character requires unsupported keymap level")
        return found[1], found[0] == 1

    def update(self, code, pressed):
        """Apply a key event; the serialized modifier state it leaves."""
        self.xkb.xkb_state_update_key(self.state, code, 1 if pressed else 0)
        return [
            self.xkb.xkb_state_serialize_mods(self.state, component)
            for component in (1, 2, 4)
        ] + [self.xkb.xkb_state_serialize_layout(self.state, 0x80)]


def input_bindings(protocols, directory):
    """pywayland bindings for the input protocols, generated into `directory`."""
    from pywayland.scanner import Protocol

    if not protocols or not all(
        (protocols / name).is_file() for name in INPUT_PROTOCOLS
    ):
        raise ValueError(
            "--protocols must hold the virtual pointer/keyboard XML; "
            "enter nix develop .#egui-visual-test"
        )
    package = directory / "hyperchad_wayland_input"
    package.mkdir()
    (package / "__init__.py").write_text("")
    # The generated modules import core interfaces from `..wayland`.
    (package / "wayland").mkdir()
    (package / "wayland" / "__init__.py").write_text(
        "from pywayland.protocol.wayland import WlOutput, WlSeat  # noqa: F401\n"
    )
    parsed = [Protocol.parse_file(str(protocols / name)) for name in INPUT_PROTOCOLS]
    imports = dict.fromkeys(CORE_INTERFACES, "wayland")
    imports.update(
        (interface.name, protocol.name)
        for protocol in parsed
        for interface in protocol.interface
    )
    for protocol in parsed:
        protocol.output(str(package), imports)
    sys.path.insert(0, str(directory))
    try:
        pointer = importlib.import_module(
            f"{package.name}.wlr_virtual_pointer_unstable_v1"
        )
        keyboard = importlib.import_module(
            f"{package.name}.virtual_keyboard_unstable_v1"
        )
    finally:
        sys.path.remove(str(directory))
    return (
        pointer.ZwlrVirtualPointerManagerV1,
        keyboard.ZwpVirtualKeyboardManagerV1,
    )


class WaylandInput:
    """Stands in for `NativeXTest`: a virtual pointer and keyboard on the
    private sway's seat, checked against sway's own view of the app."""

    seeded = False

    def __init__(self, socket, ipc, pid, keymap, bindings, seeded=False):
        from pywayland.client import Display
        from pywayland.protocol.wayland import WlSeat

        self.seeded = seeded
        self.ipc, self.pid, self.keymap = ipc, pid, keymap
        self.window = self.view = None
        self.origin = (0, 0)
        self.display = Display(str(socket))
        self.display.connect()
        pointer_manager, keyboard_manager = bindings
        found = {}
        registry = self.display.get_registry()

        def announced(registry, name, interface, version):
            found[interface] = (name, version)

        registry.dispatcher["global"] = announced
        self.display.roundtrip()
        missing = {
            WlSeat.name,
            pointer_manager.name,
            keyboard_manager.name,
        } - set(found)
        if missing:
            raise ValueError(f"private compositor lacks {sorted(missing)}")

        def bind(interface):
            name, version = found[interface.name]
            return registry.bind(name, interface, min(version, interface.version))

        seat = bind(WlSeat)
        self.pointer = bind(pointer_manager).create_virtual_pointer(seat)
        self.keyboard = bind(keyboard_manager).create_virtual_keyboard(seat)
        keymap_fd = os.memfd_create("hyperchad-keymap")
        try:
            os.write(keymap_fd, keymap.text)
            self.keyboard.keymap(1, keymap_fd, len(keymap.text))  # XKB_V1
            self.display.roundtrip()
        finally:
            os.close(keymap_fd)

    def close(self):
        if self.display is not None:
            self.display.disconnect()
            self.display = None

    @staticmethod
    def now():
        return int(time.monotonic() * 1000) & 0xFFFFFFFF

    def verify(self, state):
        if self.window is not None and state["window_id"] != self.window:
            raise ValueError("native Wayland surface identity changed")
        view = owned_view(sway_ipc(self.ipc, IPC_GET_TREE), self.pid)
        if self.view is not None and view["id"] != self.view:
            raise ValueError("app view identity changed in the compositor")
        rect = view["rect"]
        if [rect["width"], rect["height"]] != state["client_pixels"]:
            raise ValueError("host/native client dimensions disagree")
        if not view["focused"]:
            raise ValueError("private window does not have keyboard focus")
        outputs = [o for o in sway_ipc(self.ipc, IPC_GET_OUTPUTS) if o["active"]]
        if len(outputs) != 1 or outputs[0]["scale"] != 1:
            raise ValueError("private compositor must have one unscaled output")
        self.layout = (outputs[0]["rect"]["width"], outputs[0]["rect"]["height"])
        self.output = outputs[0]["name"]
        self.origin = (rect["x"], rect["y"])
        self.window, self.view = state["window_id"], view["id"]

    def resize(self, width, height):
        """The one tiled window always fills the output, so resizing the
        output is the user resize (there is no other window to make room)."""
        if self.view is None:
            raise ValueError("resize before the native window was verified")
        reply = sway_ipc(
            self.ipc,
            IPC_COMMAND,
            f"output {self.output} mode --custom {width}x{height}",
        )
        if not all(result.get("success") for result in reply):
            raise ValueError(f"sway refused the output resize: {reply}")

    def move(self, x, y):
        width, height = self.layout
        self.pointer.motion_absolute(
            self.now(),
            int(self.origin[0] + x),
            int(self.origin[1] + y),
            width,
            height,
        )
        self.pointer.frame()

    def pointer_button(self, name, pressed):
        self.pointer.button(self.now(), POINTER_BUTTONS[name], int(pressed))
        self.pointer.frame()

    def wheel(self, direction):
        self.pointer.axis_source(0)  # wheel
        self.pointer.axis_discrete(self.now(), 0, WHEEL_TICK * direction, direction)
        self.pointer.frame()

    def press(self, code, pressed):
        self.keyboard.key(self.now(), code - 8, int(pressed))  # evdev code
        self.keyboard.modifiers(*self.keymap.update(code, pressed))

    def key(self, name, pressed):
        self.press(self.keymap.named(name), pressed)

    def char(self, char):
        code, shift = self.keymap.character(char)
        shift_code = self.keymap.named("Shift_L")
        try:
            if shift:
                self.press(shift_code, True)
            self.press(code, True)
            self.press(code, False)
        finally:
            if shift:
                self.press(shift_code, False)

    def sync(self):
        """Every request so far has reached the compositor, and with it the
        events it sent the app (`XSync`'s counterpart)."""
        self.display.roundtrip()

    def flush_pause(self, seconds=0.05):
        self.sync()
        time.sleep(seconds)

    def input(self, state, phase):
        self.verify(state)
        CAPTURE.perform(self, CAPTURE.input_actions(state, phase, self.seeded))
        self.sync()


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


def sway_config(size):
    """One output of exactly `size`, no bar, background client, borders, gaps
    or Xwayland: the app's one window is tiled over the whole output. The
    pointer starts in the bottom right corner, where it hovers nothing: Xvfb's
    starts outside the window, but sway's own start is over the sidebar."""
    return (
        f"output * mode {size[0]}x{size[1]} position 0 0 scale 1\n"
        "swaybg_command -\n"
        "default_border none\n"
        "default_floating_border none\n"
        "focus_follows_mouse no\n"
        "xwayland disable\n"
        f"seat * cursor set {size[0] - 1} {size[1] - 1}\n"
    )


def start_sway(runtime, size, log, env, deadline):
    """A private headless sway; its process, Wayland socket and IPC socket."""
    config = runtime / "sway.conf"
    config.write_text(sway_config(size))
    sway = subprocess.Popen(
        ["sway", "--config", str(config)],
        env={
            **env,
            "WLR_BACKENDS": "headless",
            "WLR_RENDERER": "pixman",
            "WLR_HEADLESS_OUTPUTS": "1",
            "WLR_LIBINPUT_NO_DEVICES": "1",
        },
        stdout=log,
        stderr=subprocess.STDOUT,
        start_new_session=True,
    )
    until = min(deadline, time.monotonic() + 10)
    while time.monotonic() < until:
        if sway.poll() is not None:
            raise RuntimeError(f"sway exited ({sway.returncode}); see sway.log")
        sockets_ = [p for p in runtime.glob("wayland-*") if p.is_socket()]
        ipc = runtime / f"sway-ipc.{os.getuid()}.{sway.pid}.sock"
        if sockets_ and ipc.is_socket():
            try:
                outputs = sway_ipc(ipc, IPC_GET_OUTPUTS)
            except OSError:
                outputs = []
            modes = [
                [o["current_mode"]["width"], o["current_mode"]["height"]]
                for o in outputs
                if o.get("active")
            ]
            if modes == [list(size)]:
                return sway, sockets_[0], ipc
        time.sleep(0.05)
    CAPTURE.stop(sway)
    raise TimeoutError("sway did not come up with its one output")


def main(argv=None):
    options = arguments(argv)
    CAPTURE.TOLERATED_DIAGNOSTICS[:] = options.tolerate_diagnostic
    seeded = options.connection is not None
    plan = CAPTURE.validate_plan(
        CAPTURE.bounded_json(options.interaction_plan), seeded=seeded
    )
    executable = options.executable.absolute()
    executable.resolve(strict=True)
    if not executable.is_file() or not os.access(executable, os.X_OK):
        raise ValueError("--executable must name an executable file")
    if not shutil.which("sway"):
        raise ValueError("missing sway; enter nix develop .#egui-visual-test")
    keymap = Keymap(options.xkbcommon_library)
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
        # Real-time playback that never reaches the host's speakers, as on X11.
        alsa = state / "alsa.conf"
        alsa.write_text(CAPTURE.paced_audio_sink(state / "audio.fifo"))
        env["ALSA_CONFIG_PATH"] = str(alsa)
    CAPTURE.install_opener_stubs(state, env)
    env["MOOSICBOX_STATE_DIR"] = env["XDG_STATE_HOME"]
    log_root = state / "logs"
    log_root.mkdir(mode=0o700)
    env["MOOSICBOX_LOG_DIR"] = str(log_root)
    # A Unix socket path is limited to 108 bytes, which the artifact directory
    # can exceed, so the runtime directory (sockets, sway's config and the
    # generated input bindings) is a short private temporary directory,
    # removed afterwards.
    runtime = Path(tempfile.mkdtemp(prefix="hc-wl-"))
    env["XDG_RUNTIME_DIR"] = str(runtime)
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
        "compositor": "sway headless (wlroots, pixman, no Xwayland)",
        "output_size": list(options.output_size),
        "software_graphics": True,
        "state_root": str(state),
        "argv": options.args,
        "connection": options.connection,
        "input": "zwlr_virtual_pointer_v1 + zwp_virtual_keyboard_v1 (pywayland)",
    }
    processes = []
    logs = []
    native = None
    start = time.monotonic()
    deadline = start + options.timeout
    try:
        bindings = input_bindings(options.protocols, runtime)
        sway_log = (artifacts / "sway.log").open("wb")
        logs.append(sway_log)
        sway, socket, ipc = start_sway(
            runtime, options.output_size, sway_log, env, deadline
        )
        processes.append(sway)
        env["WAYLAND_DISPLAY"] = socket.name
        metadata["wayland_display"] = socket.name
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
        native = WaylandInput(socket, ipc, app.pid, keymap, bindings, seeded=seeded)
        metadata.update(
            CAPTURE.InteractionConsumer(
                interaction_dir,
                nonce,
                app,
                deadline,
                native,
                opened=state / CAPTURE.OPENED_URLS,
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
        if native is not None:
            native.close()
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
