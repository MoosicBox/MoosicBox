#!/usr/bin/env python3
"""Contract checks for the input-method launcher (`native-ime.py`) and the
suite's `ime` scenarios. Not native acceptance: the IME scenarios themselves
prove composition against a real ibus.

Run inside egui-visual-test: python3 -B -m unittest discover -s
packages/hyperchad/renderer/egui/scripts -p 'test_*.py'
"""

import importlib.util
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS))

import visual_suite  # noqa: E402

SPEC = importlib.util.spec_from_file_location("native_ime", SCRIPTS / "native-ime.py")
IME = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(IME)


class Arguments(unittest.TestCase):
    PLAN = ["--interaction-plan", "/p"]

    def test_engine_is_taken_out_and_the_rest_passed_through(self):
        engine, rest = IME.split_arguments(
            ["--kind", "hyperchad", "--ime-engine", "m17n:t:latn-post", *self.PLAN]
        )
        self.assertEqual(engine, "m17n:t:latn-post")
        self.assertEqual(rest, ["--kind", "hyperchad", *self.PLAN])
        engine, rest = IME.split_arguments(
            ["--ime-engine=xkb:us::eng", *self.PLAN, "--", "--ime-engine", "x"]
        )
        self.assertEqual(engine, "xkb:us::eng")
        # Everything after `--` belongs to the app.
        self.assertEqual(rest, [*self.PLAN, "--", "--ime-engine", "x"])

    def test_engine_and_plan_are_required(self):
        for argv in (
            self.PLAN,
            ["--ime-engine", *self.PLAN[:0]],
            ["--ime-engine", "bad engine", *self.PLAN],
            ["--ime-engine", "-x", *self.PLAN],
            ["--ime-engine", "m17n:t:latn-post"],
        ):
            with self.subTest(argv=argv), self.assertRaises(ValueError):
                IME.split_arguments(argv)

    def test_environment_needs_the_shell_paths_and_adds_private_buses(self):
        runtime = Path("/tmp/hc-ime-test")
        with patch.dict(os.environ, {}, clear=True), self.assertRaisesRegex(
            ValueError, "egui-visual-test"
        ):
            IME.ime_environment({}, runtime)
        with patch.dict(
            os.environ,
            {
                "HYPERCHAD_EGUI_IBUS_COMPONENT_PATH": "/c",
                "HYPERCHAD_EGUI_IBUS_SCHEMAS": "/s",
            },
        ):
            env = IME.ime_environment({"DISPLAY": ":1234", "HOME": "/h"}, runtime)
        self.assertEqual(env["DISPLAY"], ":1234")
        self.assertEqual(env["IBUS_COMPONENT_PATH"], "/c")
        self.assertEqual(env["GSETTINGS_SCHEMA_DIR"], "/s")
        self.assertEqual(env["GSETTINGS_BACKEND"], "memory")
        self.assertEqual(env["IBUS_ADDRESS"], "unix:path=/tmp/hc-ime-test/ibus")
        self.assertNotIn("DBUS_SESSION_BUS_ADDRESS", env)

    def test_bus_config_listens_only_in_the_private_directory(self):
        config = IME.BUS_CONFIG.format(directory="/tmp/hc-ime-x")
        self.assertIn("<listen>unix:dir=/tmp/hc-ime-x</listen>", config)
        self.assertNotIn("tcp", config)
        self.assertNotIn("<include", config)


class Pacing(unittest.TestCase):
    def test_text_is_typed_one_key_at_a_time_as_the_app_handles_them(self):
        calls = []

        class Native:
            def flush_pause(self, seconds):
                calls.append(("pause", seconds))

            def settle(self):
                calls.append(("settle",))

        def input_method(_native, _state, phase):
            calls.append((phase["op"], phase.get("text", phase.get("key"))))

        paced = IME.paced(input_method)
        paced(Native(), {}, dict(op="text", text="E'q"))
        paced(Native(), {}, dict(op="key", key="BackSpace"))
        paced(Native(), {}, dict(op="click", selector={"id": "x"}))
        handled = [("pause", IME.KEY_INTERVAL_SECONDS), ("settle",)]
        self.assertEqual(
            calls,
            [
                ("text", "E"),
                *handled,
                ("text", "'"),
                *handled,
                ("text", "q"),
                *handled,
                ("key", "BackSpace"),
                *handled,
                ("click", None),
            ],
        )


@unittest.skipUnless(shutil.which("dbus-daemon"), "needs dbus-daemon")
class PrivateBus(unittest.TestCase):
    def test_bus_starts_in_its_directory_and_stops_with_its_group(self):
        with tempfile.TemporaryDirectory(prefix="hc-ime-") as directory:
            runtime = Path(directory)
            with open(os.devnull, "wb") as log:
                bus, address = IME.start_bus(
                    runtime, dict(os.environ), log, time.monotonic() + 5
                )
            try:
                self.assertTrue(address.startswith(f"unix:path={runtime}/"))
                self.assertIsNone(bus.poll())
            finally:
                IME.CAPTURE.stop(bus)
            self.assertIsNotNone(bus.poll())


class Scenarios(unittest.TestCase):
    def registry(self, extra):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "ime.json").write_text(
                json.dumps(
                    dict(
                        target="acceptance",
                        plan=dict(version=1, phases=[dict(op="capture")]),
                        **extra,
                    )
                )
            )
            with patch.object(visual_suite, "SCENARIOS", root):
                return visual_suite.load_scenarios()

    def test_ime_scenarios_name_one_engine_on_x11_interaction(self):
        self.assertEqual(
            self.registry(dict(ime={"engine": "m17n:t:latn-post"}))["ime"]["ime"],
            {"engine": "m17n:t:latn-post"},
        )
        for bad in (
            dict(ime="m17n:t:latn-post"),
            dict(ime={"engine": 1}),
            dict(ime={"engine": "x", "extra": 1}),
            dict(ime={"engine": "x"}, display="wayland"),
        ):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                self.registry(bad)

    def test_command_uses_the_ime_launcher(self):
        scenario = visual_suite.load_scenarios()["acceptance-ime"]
        with tempfile.TemporaryDirectory() as directory, patch.object(
            visual_suite,
            "dejavu_fonts",
            return_value={"regular": ("/r", "0"), "bold": ("/b", "1")},
        ):
            command = visual_suite.launcher_command(
                scenario, Path(directory), None, None
            )
        self.assertEqual(command[2], str(visual_suite.IME_LAUNCHER))
        engine = command.index("--ime-engine")
        self.assertEqual(command[engine + 1], scenario["ime"]["engine"])
        self.assertLess(engine, command.index("--"))
        self.assertEqual(command[command.index("--") + 1 :], ["ime"])

    def test_missing_ibus_skips(self):
        scenario = visual_suite.load_scenarios()["acceptance-ime"]
        with tempfile.TemporaryDirectory() as directory, patch(
            "shutil.which", return_value=None
        ):
            result = visual_suite.run_scenario(
                "acceptance-ime", scenario, Path(directory), None, None
            )
        self.assertEqual(result["status"], "skipped")


if __name__ == "__main__":
    unittest.main()
