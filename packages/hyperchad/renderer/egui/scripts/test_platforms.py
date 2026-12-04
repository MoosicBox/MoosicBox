#!/usr/bin/env python3
"""Contract checks for the Wayland launcher, Wayland suite scenarios, window
resize and rectangle assertions. Not native acceptance.

Run inside egui-visual-test: python3 -B -m unittest discover -s
packages/hyperchad/renderer/egui/scripts -p 'test_*.py'
"""

import importlib.util
import json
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

    def test_plans_may_only_observe(self):
        observe = dict(
            version=1,
            phases=[
                dict(op="assert", expect={"route": "/"}),
                dict(op="capture", name="home"),
            ],
        )
        WAYLAND.validate_observation_plan(observe)
        for phase in (
            dict(op="click", selector={"id": "x"}),
            dict(op="key", key="Tab"),
            dict(op="resize", logical_client=[800, 600]),
        ):
            plan = dict(version=1, phases=[*observe["phases"], phase])
            with self.subTest(op=phase["op"]), self.assertRaisesRegex(
                ValueError, "Wayland"
            ):
                WAYLAND.validate_observation_plan(plan)

    def test_observer_keeps_one_surface_and_refuses_input(self):
        observer = WAYLAND.WaylandObserver()
        observer.verify(dict(window_id=7))
        observer.verify(dict(window_id=7))
        with self.assertRaisesRegex(ValueError, "identity"):
            observer.verify(dict(window_id=8))
        with self.assertRaisesRegex(ValueError, "no input"):
            observer.input({}, dict(op="click"))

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

    def test_wayland_scenarios_observe_at_scale_one(self):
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

        with self.assertRaisesRegex(ValueError, "observe only"):
            registry(dict(display="wayland", same_as="plain"))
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
