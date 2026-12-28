#!/usr/bin/env python3
"""Contract checks for the Wayland launcher, Wayland suite scenarios, window
resize and rectangle assertions. Not native acceptance.

Run inside egui-visual-test: python3 -B -m unittest discover -s
packages/hyperchad/renderer/egui/scripts -p 'test_*.py'
"""

import importlib.util
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS))

import visual_suite  # noqa: E402


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / file)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


CAPTURE = load("native_capture", "native-screenshot.py")
WAYLAND = load("native_wayland", "native-wayland.py")

APP_LOG = """\
2026-12-04T19:26:30Z  INFO HyperChad native platform window=Ok("Wayland") display=Ok("Wayland")
2026-12-04T19:26:30Z  INFO HyperChad native renderer=Wgpu adapter="llvmpipe (LLVM 21.1.8, 256 bits)" device_type=Cpu backend=Gl driver=""
"""


class WaylandLauncher(unittest.TestCase):
    def test_platform_evidence_requires_wayland_and_llvmpipe(self):
        evidence = WAYLAND.platform_evidence(APP_LOG)
        self.assertEqual(evidence["window"], 'Ok("Wayland")')
        self.assertIn("llvmpipe", evidence["renderer"])
        for log in (
            APP_LOG.replace('window=Ok("Wayland")', 'window=Ok("Xlib")'),
            APP_LOG.replace("llvmpipe", "AMD Radeon"),
            APP_LOG.splitlines()[1],
            "",
        ):
            with self.subTest(log=log), self.assertRaises(RuntimeError):
                WAYLAND.platform_evidence(log)

    def test_sway_runs_one_bare_output_without_xwayland(self):
        config = WAYLAND.sway_config((1000, 600))
        self.assertIn("output * mode 1000x600 position 0 0 scale 1", config)
        for line in (
            "default_border none",
            "xwayland disable",
            "seat * cursor set 999 599",
        ):
            self.assertIn(line, config.splitlines())

    def test_owned_view_must_be_the_apps_one_native_surface(self):
        def tree(*views):
            return dict(type="root", nodes=[dict(type="workspace", nodes=list(views))])

        app = dict(type="con", id=4, pid=42, shell="xdg_shell", app_id="moosicbox")
        self.assertEqual(WAYLAND.owned_view(tree(app), 42)["id"], 4)
        for case, value in (
            ("foreign", tree(dict(app, pid=7))),
            ("two views", tree(app, dict(app, id=5))),
            ("none", tree()),
        ):
            with self.subTest(case=case), self.assertRaisesRegex(
                ValueError, "exactly one view"
            ):
                WAYLAND.owned_view(value, 42)
        with self.assertRaisesRegex(ValueError, "native Wayland"):
            WAYLAND.owned_view(tree(dict(app, shell="xwayland")), 42)

    def test_virtual_devices_receive_the_shared_input_steps(self):
        class Recorder:
            def __init__(self, calls, name):
                self.calls, self.name = calls, name

            def __getattr__(self, request):
                return lambda *args: self.calls.append((self.name, request, args))

        class Keymap:
            def named(self, name):
                return {"Shift_L": 50, "Control_L": 37, "a": 38, "Escape": 9}[name]

            def character(self, char):
                return 38, char.isupper()

            def update(self, code, pressed):
                return [code if pressed else 0, 0, 0, 0]

        calls = []
        device = object.__new__(WAYLAND.WaylandInput)
        device.pointer = Recorder(calls, "pointer")
        device.keyboard = Recorder(calls, "keyboard")
        device.keymap = Keymap()
        device.origin, device.layout = (0, 0), (1000, 600)
        device.now = lambda: 7
        device.sync = lambda: calls.append(("sync",))
        CAPTURE.perform(
            device,
            [
                ("move", 10.6, 20.2),
                ("button", "right", True),
                ("button", "right", False),
                ("wheel", -1),
                ("key", "Escape", True),
                ("key", "Escape", False),
                ("char", "A"),
            ],
        )
        self.assertEqual(
            calls,
            [
                ("pointer", "motion_absolute", (7, 10, 20, 1000, 600)),
                ("pointer", "frame", ()),
                ("pointer", "button", (7, 0x111, 1)),
                ("pointer", "frame", ()),
                ("pointer", "button", (7, 0x111, 0)),
                ("pointer", "frame", ()),
                ("pointer", "axis_source", (0,)),
                ("pointer", "axis_discrete", (7, 0, -15.0, -1)),
                ("pointer", "frame", ()),
                ("keyboard", "key", (7, 1, 1)),
                ("keyboard", "modifiers", (9, 0, 0, 0)),
                ("keyboard", "key", (7, 1, 0)),
                ("keyboard", "modifiers", (0, 0, 0, 0)),
                ("keyboard", "key", (7, 42, 1)),
                ("keyboard", "modifiers", (50, 0, 0, 0)),
                ("keyboard", "key", (7, 30, 1)),
                ("keyboard", "modifiers", (38, 0, 0, 0)),
                ("keyboard", "key", (7, 30, 0)),
                ("keyboard", "modifiers", (0, 0, 0, 0)),
                ("keyboard", "key", (7, 42, 0)),
                ("keyboard", "modifiers", (0, 0, 0, 0)),
            ],
        )

    @unittest.skipUnless(
        os.environ.get("HYPERCHAD_EGUI_XKBCOMMON_LIBRARY"),
        "needs libxkbcommon (nix develop .#egui-visual-test)",
    )
    def test_keymap_resolves_like_the_x11_keymap(self):
        keymap = WAYLAND.Keymap(Path(os.environ["HYPERCHAD_EGUI_XKBCOMMON_LIBRARY"]))
        self.assertTrue(keymap.text.startswith(b"xkb_keymap"))
        self.assertEqual(keymap.named("Escape"), 9)
        self.assertEqual(keymap.character("a"), (38, False))
        self.assertEqual(keymap.character("A"), (38, True))
        self.assertEqual(keymap.character(" "), (65, False))
        with self.assertRaisesRegex(ValueError, "not in the virtual keymap"):
            keymap.character("é")
        shift = keymap.named("Shift_L")
        depressed, _, _, _ = keymap.update(shift, True)
        self.assertEqual(depressed, 1)  # Shift
        self.assertEqual(keymap.update(shift, False)[0], 0)

    def test_arguments(self):
        with tempfile.TemporaryDirectory() as directory:
            common = [
                "--kind", "moosicbox", "--executable", "/bin/true",
                "--artifacts", f"{directory}/a", "--interaction-plan", "/p",
            ]  # fmt: skip
            self.assertEqual(
                WAYLAND.arguments(common + ["--output-size", "800x480"]).output_size,
                (800, 480),
            )
            for bad in (
                ["--output-size", "big"],
                ["--timeout", "0"],
                ["--connection", "http://localhost:1"],
            ):
                with self.subTest(bad=bad), patch("sys.stderr"), self.assertRaises(
                    SystemExit
                ):
                    WAYLAND.arguments(common + bad)
            self.assertFalse(Path(directory, "a").exists())


class SharedInput(unittest.TestCase):
    STATE = dict(
        focused_key="input",
        nodes=dict(
            input=dict(tag="input", value=""),
        ),
    )

    def node(self, rect, text="", href=None, scroll=0):
        return dict(
            rect_pixels=rect, text=text, href=href, scroll_max_pixels=[0, scroll]
        )

    def actions(self, phase, nodes, seeded=True):
        with patch.object(
            CAPTURE, "select_node", side_effect=lambda _s, sel, *_: (None, nodes[sel])
        ):
            return CAPTURE.input_actions(self.STATE, phase, seeded)

    def test_every_op_becomes_device_neutral_steps(self):
        a = self.node([100, 200, 40, 20], scroll=50)
        b = self.node([100, 300, 40, 20])
        nodes = {"a": a, "b": b}
        self.assertEqual(
            self.actions(dict(op="click", selector="a", button="right"), nodes),
            [
                ("move", 120.0, 210.0),
                ("button", "right", True),
                ("button", "right", False),
            ],
        )
        self.assertEqual(
            self.actions(dict(op="hover", selector="a", at=[0, 1]), nodes),
            [("move", 100, 220)],
        )
        self.assertEqual(
            self.actions(dict(op="wheel", selector="a", ticks=-2), nodes),
            [("move", 120.0, 210.0), ("wheel", -1), ("wheel", -1)],
        )
        drag = self.actions(
            dict(
                op="drag", selector="a", onto="b", steps=2, **{"from": [0.5, 0.5]},
                to=[0.5, 0.5],
            ),
            nodes,
        )  # fmt: skip
        self.assertEqual(
            drag,
            [
                ("move", 120.0, 210.0),
                ("pause",),
                ("button", "left", True),
                ("pause",),
                ("move", 120.0, 260.0),
                ("pause",),
                ("move", 120.0, 310.0),
                ("pause",),
                ("rest",),
                ("button", "left", False),
            ],
        )
        self.assertEqual(
            self.actions(dict(op="key", key="Ctrl+A"), nodes),
            [
                ("key", "Control_L", True),
                ("key", "a", True),
                ("key", "a", False),
                ("key", "Control_L", False),
            ],
        )
        self.assertEqual(
            self.actions(dict(op="text", text="hi"), nodes),
            [("char", "h"), ("char", "i")],
        )

    def test_disconnected_guards_still_apply(self):
        nodes = {
            "save": self.node([0, 0, 10, 10], text=" Save "),
            "away": self.node([0, 0, 10, 10], href="/albums"),
            "flat": self.node([0, 0, 10, 10]),
        }
        for phase, message in (
            (dict(op="click", selector="save"), "unsafe"),
            (dict(op="click", selector="away"), "navigation"),
            (dict(op="wheel", selector="flat", ticks=1), "no-overflow"),
        ):
            with self.subTest(phase=phase), self.assertRaisesRegex(ValueError, message):
                self.actions(phase, nodes, seeded=False)

    def test_failed_step_releases_what_is_held(self):
        class Device:
            def __init__(self):
                self.calls = []

            def move(self, x, y):
                if self.calls:
                    raise ValueError("motion failed")
                self.calls.append(("move", x, y))

            def flush_pause(self):
                pass

            def pointer_button(self, name, pressed):
                self.calls.append(("button", name, pressed))

            def key(self, name, pressed):
                self.calls.append(("key", name, pressed))

        device = Device()
        with self.assertRaisesRegex(ValueError, "motion failed"):
            CAPTURE.perform(
                device,
                [
                    ("move", 1, 1),
                    ("key", "Shift_L", True),
                    ("button", "left", True),
                    ("move", 2, 2),
                ],
            )
        self.assertEqual(
            device.calls,
            [
                ("move", 1, 1),
                ("key", "Shift_L", True),
                ("button", "left", True),
                ("button", "left", False),
                ("key", "Shift_L", False),
            ],
        )


class WaylandScenarios(unittest.TestCase):
    def test_same_as_inherits_the_plan_and_borrows_the_baselines(self):
        scenarios = visual_suite.load_scenarios()
        wayland = scenarios["wayland-seeded-home"]
        source = scenarios["seeded-home"]
        self.assertEqual(wayland["display"], "wayland")
        self.assertEqual(source["display"], "x11")
        for field in ("target", "server", "plan"):
            self.assertEqual(wayland[field], source[field])
        self.assertEqual(
            visual_suite.baseline_name("wayland-seeded-home", wayland), "seeded-home"
        )
        self.assertFalse(
            visual_suite.bless("wayland-seeded-home", wayland, {"launcher_exit": 0}, {})
        )

    def test_wayland_input_scenarios_repeat_their_x11_plans(self):
        scenarios = visual_suite.load_scenarios()
        for name, ops in (
            ("seeded-escape-closes-modals", {"click", "key"}),
            ("seeded-queue-reorder", {"click", "drag"}),
            ("seeded-search-as-you-type", {"click", "text"}),
        ):
            with self.subTest(name=name):
                wayland = scenarios[f"wayland-{name}"]
                self.assertEqual(wayland["display"], "wayland")
                self.assertEqual(wayland["plan"], scenarios[name]["plan"])
                self.assertLessEqual(ops, {p["op"] for p in wayland["plan"]["phases"]})
                self.assertEqual(
                    visual_suite.baseline_name(f"wayland-{name}", wayland), name
                )

    def test_wayland_scenarios_interact_at_scale_one(self):
        def registry(extra):
            with tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                (root / "plain.json").write_text(
                    json.dumps(
                        dict(
                            target="app",
                            plan=dict(
                                version=1,
                                phases=[dict(op="click", selector={"id": "x"})],
                            ),
                        )
                    )
                )
                (root / "copy.json").write_text(json.dumps(extra))
                with patch.object(visual_suite, "SCENARIOS", root):
                    return visual_suite.load_scenarios()

        copy = registry(dict(display="wayland", same_as="plain"))["copy"]
        self.assertEqual(copy["plan"]["phases"][0]["op"], "click")
        for extra in (dict(scale=1.25), dict(fonts="dejavu"), dict(mode="screenshot")):
            with self.subTest(extra=extra), self.assertRaisesRegex(
                ValueError, "scale 1"
            ):
                registry(dict(display="wayland", same_as="plain", **extra))
        with self.assertRaisesRegex(ValueError, "same_as"):
            registry(dict(display="wayland", same_as="missing"))
        with self.assertRaisesRegex(ValueError, "display"):
            registry(dict(display="mir", same_as="plain"))
        self.assertEqual(
            registry(dict(same_as="plain"))["copy"]["plan"]["phases"][0]["op"], "click"
        )

    def test_missing_compositor_skips(self):
        scenario = visual_suite.load_scenarios()["wayland-seeded-home"]
        with tempfile.TemporaryDirectory() as directory, patch(
            "shutil.which", return_value=None
        ):
            result = visual_suite.run_scenario(
                "wayland-seeded-home", scenario, Path(directory), None, None
            )
        self.assertEqual(result["status"], "skipped")


class ResizeAndRect(unittest.TestCase):
    def test_resize_validation(self):
        def plan(size):
            return dict(version=1, phases=[dict(op="resize", logical_client=size)])

        CAPTURE.validate_plan(plan([700, 400]))
        for size in ([99, 400], [700, 1201], [700.5, 400], [700], "700x400"):
            with self.subTest(size=size), self.assertRaises(ValueError):
                CAPTURE.validate_plan(plan(size))

    def test_rect_assertion(self):
        def plan(rect):
            return dict(
                version=1,
                phases=[
                    dict(op="assert", expect={"selector": {"id": "x"}, "rect": rect})
                ],
            )

        CAPTURE.validate_plan(plan({"x": [24, 24], "width": [600, 700.5]}))
        for rect in ({}, {"z": [0, 1]}, {"x": [2, 1]}, {"x": 3}, {"x": [0, "1"]}):
            with self.subTest(rect=rect), self.assertRaises(ValueError):
                CAPTURE.validate_plan(plan(rect))
        node = dict(rect_pixels=[24, 100, 642, 32])
        self.assertTrue(CAPTURE.rect_within(node, {"x": [24, 24], "width": [640, 645]}))
        self.assertFalse(CAPTURE.rect_within(node, {"width": [646, 700]}))
        self.assertFalse(CAPTURE.rect_within(dict(rect_pixels=None), {"x": [0, 9]}))

    def test_consumer_resize_waits_for_the_new_client_size(self):
        class Native:
            def __init__(self):
                self.calls = []

            def resize(self, width, height):
                self.calls.append(("resize", width, height))

            def verify(self, state):
                self.calls.append(("verify", state["client_pixels"]))

        consumer = CAPTURE.InteractionConsumer(
            Path("/nonexistent"), "n", None, 0, Native(), requested_scale=1.25
        )
        states = iter(
            [
                dict(frame=5, client_pixels=[1250, 875]),
                dict(frame=6, client_pixels=[875, 500]),
            ]
        )

        def wait(predicate, settled_only=True):
            for state in states:
                if predicate(state):
                    return state
            raise TimeoutError

        consumer.wait = wait
        state, evidence = consumer.resize(
            dict(frame=4, client_pixels=[1250, 875]), [700, 400]
        )
        self.assertEqual(state["frame"], 6)
        self.assertEqual(evidence["requested_physical"], [875, 500])
        self.assertEqual(
            consumer.native.calls, [("resize", 875, 500), ("verify", [875, 500])]
        )


if __name__ == "__main__":
    unittest.main()
