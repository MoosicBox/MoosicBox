#!/usr/bin/env python3
"""Contract checks for the suite runner, comparator, registry and seeded fixture.

Run inside egui-visual-test: python3 -B -m unittest discover -s
packages/hyperchad/renderer/egui/scripts -p 'test_*.py'
"""

import importlib.util
from pathlib import Path
import struct
import sys
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS))

import seeded_server  # noqa: E402
import visual_compare  # noqa: E402
import visual_suite  # noqa: E402

SPEC = importlib.util.spec_from_file_location(
    "native_capture", SCRIPTS / "native-screenshot.py"
)
CAPTURE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CAPTURE)


def node(tag, parent=None, rect=(0, 0, 10, 10), visible=True, **fields):
    value = dict(
        parent=parent,
        id=None,
        tag=tag,
        name=None,
        href=None,
        text="",
        value=None,
        visible=visible,
        enabled=True,
        rect_pixels=list(rect) if visible else None,
        scroll_pixels=[0, 0],
        scroll_max_pixels=[0, 0],
    )
    value.update(fields)
    return value


class Registry(unittest.TestCase):
    def test_every_scenario_plan_validates_and_names_its_captures(self):
        scenarios = visual_suite.load_scenarios()
        self.assertIn("production-template", scenarios)
        self.assertIn("seeded-home", scenarios)
        for name, scenario in scenarios.items():
            with self.subTest(name=name):
                if scenario["mode"] == "interaction":
                    CAPTURE.validate_plan(
                        scenario["plan"], seeded=scenario.get("server") == "seeded"
                    )
                names = visual_suite.capture_names(scenario)
                self.assertTrue(names)
                self.assertEqual(len(names), len(set(names)))
                if scenario["expect"] == "fail":
                    self.assertTrue(scenario["reason"])

    def test_seeded_vocabulary_is_rejected_outside_seeded_mode(self):
        drag = dict(op="drag", selector={"id": "x"}, **{"from": [0, 0], "to": [1, 0]})
        with self.assertRaisesRegex(ValueError, "seeded"):
            CAPTURE.validate_plan(dict(version=1, phases=[drag]))
        CAPTURE.validate_plan(dict(version=1, phases=[drag]), seeded=True)
        for phase in (
            dict(op="key", key="Return"),
            dict(op="capture", name="Bad Name"),
            dict(op="click", selector={"id": "x"}, at=[2, 0]),
        ):
            with self.subTest(phase=phase), self.assertRaises(ValueError):
                CAPTURE.validate_plan(dict(version=1, phases=[phase]))
        CAPTURE.validate_plan(
            dict(version=1, phases=[dict(op="key", key="Return")]), seeded=True
        )
        with self.assertRaisesRegex(ValueError, "unique"):
            CAPTURE.validate_plan(
                dict(
                    version=1,
                    phases=[dict(op="capture", name="a"), dict(op="capture", name="a")],
                )
            )

    def test_loopback_connections_only(self):
        self.assertTrue(CAPTURE.loopback_url("http://127.0.0.1:8123"))
        for url in (
            "http://localhost:1",
            "https://127.0.0.1:1",
            "http://127.0.0.1",
            "http://10.0.0.1:1/x",
        ):
            self.assertFalse(CAPTURE.loopback_url(url), url)


class Selectors(unittest.TestCase):
    def state(self):
        nodes = {
            "footer": node("footer", rect=(0, 50, 100, 50)),
            "a": node("button", "footer", rect=(10, 60, 5, 5)),
            "b": node("button", "footer", rect=(30, 60, 5, 5)),
            "c": node("button", "footer", rect=(50, 60, 5, 5)),
            "zone": node("button", "footer", rect=(70, 60, 5, 5)),
            "label": node("div", "zone", rect=(70, 60, 5, 5), id="playing-on"),
            "hidden": node("button", "footer", visible=False),
            "top": node("button", rect=(90, 0, 5, 5)),
        }
        return dict(nodes=nodes)

    def test_inside_containing_and_reading_order(self):
        state = self.state()
        footer = {"tag": "footer"}
        pick = lambda selector: CAPTURE.select_node(state, selector)[0]  # noqa: E731
        self.assertEqual(pick({"tag": "button", "inside": footer, "nth": 0}), "a")
        self.assertEqual(pick({"tag": "button", "inside": footer, "nth": -1}), "zone")
        self.assertEqual(pick({"tag": "button", "nth": 0}), "top")
        self.assertEqual(
            pick({"tag": "button", "containing": {"id": "playing-on"}}), "zone"
        )
        with self.assertRaises(ValueError):
            pick({"tag": "button", "inside": footer})
        with self.assertRaises(ValueError):
            pick({"tag": "button", "inside": footer, "nth": 9})
        for invalid in ({"inside": footer}, {"tag": "x", "nth": "0"}):
            self.assertFalse(CAPTURE.selector_valid(invalid))


class Tolerance(unittest.TestCase):
    def tearDown(self):
        CAPTURE.TOLERATED_DIAGNOSTICS[:] = []
        CAPTURE.OBSERVED_TOLERATED.clear()

    def state(self, tolerated):
        return dict(
            version=1, nonce="n", pid=1, window_id=2, revision=0, frame=0, route="/",
            ready=True, diagnostics=[], tolerated_diagnostics=tolerated,
            pending=dict(routes=0, resources=0), client_pixels=[10, 10],
            focused_key=None, nodes={},
        )  # fmt: skip

    def test_only_declared_diagnostics_may_be_tolerated(self):
        with self.assertRaisesRegex(ValueError, "undeclared"):
            CAPTURE.validate_state(self.state(["document: MissingTarget"]), "n", 1)
        CAPTURE.TOLERATED_DIAGNOSTICS[:] = ["document: MissingTarget"]
        CAPTURE.validate_state(self.state(["document: MissingTarget"]), "n", 1)
        self.assertEqual(CAPTURE.OBSERVED_TOLERATED, {"document: MissingTarget"})
        broken = self.state([])
        broken["diagnostics"] = ["document: MissingTarget"]
        with self.assertRaisesRegex(ValueError, "host diagnostics"):
            CAPTURE.validate_state(broken, "n", 1)


class Comparator(unittest.TestCase):
    def test_budget_and_tolerance(self):
        from PIL import Image

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            base = Image.new("RGB", (100, 100), (20, 30, 40))
            base.save(root / "base.png")
            near = base.copy()
            near.putpixel((1, 1), (22, 30, 40))  # within the channel tolerance
            near.save(root / "near.png")
            result = visual_compare.compare(
                root / "near.png", root / "base.png", root / "a", 2, 0
            )
            self.assertEqual(
                (result["status"], result["differing_pixels"]), ("match", 0)
            )
            far = base.copy()
            for x in range(6):
                far.putpixel((x, 0), (255, 0, 0))
            far.save(root / "far.png")
            # 6 differing pixels: within a 0.1% (10 pixel) budget, not within 5.
            self.assertEqual(
                visual_compare.compare(
                    root / "far.png", root / "base.png", root / "b", 2, 0.001
                )["status"],
                "match",
            )
            result = visual_compare.compare(
                root / "far.png", root / "base.png", root / "c", 2, 5
            )
            self.assertEqual(
                (result["status"], result["differing_pixels"]), ("mismatch", 6)
            )
            for name in ("diff.png", "expected.png", "actual.png"):
                self.assertTrue((root / "c" / name).is_file())
            with Image.open(root / "c" / "diff.png") as diff:
                self.assertEqual(diff.getpixel((0, 0)), (255, 0, 255))
            Image.new("RGB", (100, 99)).save(root / "short.png")
            self.assertEqual(
                visual_compare.compare(
                    root / "short.png", root / "base.png", root / "d", 255, 1.0
                )["reason"],
                "dimensions differ",
            )
            self.assertEqual(
                visual_compare.compare(
                    root / "base.png", root / "none.png", root / "e", 0, 0
                )["status"],
                "missing-baseline",
            )


class SeededLibrary(unittest.TestCase):
    def test_flac_is_well_formed_and_deterministic(self):
        tags = {"TITLE": "Tone", "ARTIST": "A"}
        first = seeded_server.flac_bytes(440.0, tags)
        self.assertEqual(first, seeded_server.flac_bytes(440.0, tags))
        self.assertEqual(first[:4], b"fLaC")
        info = first[8:42]
        packed = int.from_bytes(info[10:18], "big")
        self.assertEqual(packed >> 44, seeded_server.SAMPLE_RATE)
        self.assertEqual(
            packed & ((1 << 36) - 1), seeded_server.BLOCK_SIZE * seeded_server.BLOCKS
        )
        # First frame: header CRC-8 and frame CRC-16 hold.
        frame = first.index(b"\xff\xf8")
        header = first[frame : frame + 5]
        self.assertEqual(first[frame + 5], seeded_server.crc8(header))
        length = 6 + 1 + 2 * seeded_server.BLOCK_SIZE
        body = first[frame : frame + length]
        (crc,) = struct.unpack(">H", first[frame + length : frame + length + 2])
        self.assertEqual(crc, seeded_server.crc16(body))

    def test_library_layout(self):
        with tempfile.TemporaryDirectory() as directory:
            expected = seeded_server.generate_library(Path(directory))
            self.assertEqual(
                len(expected["albums"]), len(seeded_server.EXPECTED_ALBUM_IDS)
            )
            self.assertEqual(
                set(expected["artists"]), set(seeded_server.EXPECTED_ARTIST_IDS)
            )
            covers = list(Path(directory).rglob("cover.png"))
            self.assertEqual(len(covers), len(expected["albums"]))
            self.assertEqual(
                len(list(Path(directory).rglob("*.flac"))), expected["tracks"]
            )


if __name__ == "__main__":
    unittest.main()
