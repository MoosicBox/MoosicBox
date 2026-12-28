#!/usr/bin/env python3
"""Contract checks for the suite runner, comparator, registry and seeded fixture.

Run inside egui-visual-test: python3 -B -m unittest discover -s
packages/hyperchad/renderer/egui/scripts -p 'test_*.py'
"""

import importlib.util
import json
from pathlib import Path
import struct
import sys
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS))

import fake_youtube  # noqa: E402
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
            version=1, nonce="n", pid=1, window_id=2, revision=0, canvas_revision=0,
            frame=0, route="/",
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


class IgnoredRegions(unittest.TestCase):
    def test_pixels_inside_ignored_rectangles_never_differ(self):
        from PIL import Image

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            base = Image.new("RGB", (100, 100), (20, 30, 40))
            base.save(root / "base.png")
            changed = base.copy()
            for x in range(10, 30):
                changed.putpixel((x, 50), (255, 255, 255))
            changed.save(root / "changed.png")
            compare = lambda output, ignore: visual_compare.compare(  # noqa: E731
                root / "changed.png", root / "base.png", root / output, 2, 0, ignore
            )
            self.assertEqual(compare("a", [])["differing_pixels"], 20)
            # Fractional rectangles cover every pixel they touch
            result = compare("b", [[9.5, 49.2, 20.1, 1.5]])
            self.assertEqual(
                (result["status"], result["differing_pixels"]), ("match", 0)
            )
            self.assertEqual(result["ignored"], [[9.5, 49.2, 20.1, 1.5]])
            # Outside the rectangle still counts
            self.assertEqual(compare("c", [[10, 50, 10, 1]])["differing_pixels"], 10)

    def test_a_captures_ignored_rectangles_come_from_its_own_reply(self):
        with tempfile.TemporaryDirectory() as directory:
            interaction = Path(directory)
            capture = interaction / "capture-0002.png"
            nodes = {
                "a": node("div", id="download-task-1-file", rect=(10, 20, 300, 16)),
                "b": node("div", id="download-task-2-file", rect=None, visible=False),
                "c": node("div", id="elsewhere", rect=(0, 0, 5, 5)),
            }
            (interaction / "reply-0002.json").write_text(
                json.dumps({"state": {"nodes": nodes}})
            )
            scenario = {
                "mode": "interaction",
                "ignore": [
                    {"id": "download-task-1-file", "reason": "a path"},
                    {"id": "download-task-2-file", "reason": "a path"},
                ],
            }
            self.assertEqual(
                visual_suite.ignored_rects(scenario, capture), [[10, 20, 300, 16]]
            )
            self.assertEqual(
                visual_suite.ignored_rects({"mode": "interaction"}, capture), []
            )
            # No reply (a screenshot-mode capture): nothing ignored
            self.assertEqual(
                visual_suite.ignored_rects(scenario, interaction / "capture-0009.png"),
                [],
            )

    def test_ignored_regions_are_declared_with_a_reason(self):
        with tempfile.TemporaryDirectory() as directory:
            original = visual_suite.SCENARIOS
            visual_suite.SCENARIOS = Path(directory)
            try:
                plan = {"version": 1, "phases": [{"op": "capture"}]}
                (Path(directory) / "bad.json").write_text(
                    json.dumps({"target": "app", "plan": plan, "ignore": [{"id": "x"}]})
                )
                with self.assertRaisesRegex(ValueError, "ignore"):
                    visual_suite.load_scenarios()
                (Path(directory) / "bad.json").write_text(
                    json.dumps(
                        {
                            "target": "app",
                            "plan": plan,
                            "ignore": [{"id": "x", "reason": "machine-specific"}],
                        }
                    )
                )
                self.assertIn("bad", visual_suite.load_scenarios())
            finally:
                visual_suite.SCENARIOS = original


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


class ImagesThroughTheServer(unittest.TestCase):
    def test_images_from_the_stand_in_youtube_are_found_in_every_state(self):
        fake = "http://127.0.0.1:9"
        server = "http://127.0.0.1:8"

        def state(*sources):
            return {
                "nodes": {
                    str(index): {"tag": "image", "src": source}
                    for index, source in enumerate(sources)
                }
            }

        with tempfile.TemporaryDirectory() as directory:
            interaction = Path(directory) / "native" / "interaction"
            interaction.mkdir(parents=True)
            (interaction / "state.json").write_text(
                json.dumps(state(f"{server}/files/videos/a/80x80?source=Youtube"))
            )
            self.assertEqual(
                visual_suite.direct_image_sources(Path(directory), fake), []
            )
            (interaction / "phase-0001.json").write_text(
                json.dumps(
                    {
                        "before": state("/public/img/album.svg"),
                        "after": state(f"{fake}/img/i.ytimg.com/vi/a/hq.jpg", None),
                    }
                )
            )
            (interaction / "reply-0001.json").write_text(
                json.dumps({"state": state(f"{fake}/img/yt3.ggpht.com/b")})
            )
            (interaction / "request.json").write_text("not json")
            self.assertEqual(
                visual_suite.direct_image_sources(Path(directory), fake),
                [
                    f"{fake}/img/i.ytimg.com/vi/a/hq.jpg",
                    f"{fake}/img/yt3.ggpht.com/b",
                ],
            )


class FakeYoutube(unittest.TestCase):
    def test_requests_route_to_their_fixtures(self):
        continuations = fake_youtube.continuation_fixtures()
        route = lambda endpoint, body: fake_youtube.route(  # noqa: E731
            endpoint, body, continuations
        )
        self.assertEqual(route("search", {"query": "blender"}), "search_all")
        self.assertEqual(route("search", {"query": "Blender movies"}), "search_all")
        self.assertEqual(route("search", {"query": "Equator"}), "search_empty")
        self.assertIn(
            "twoColumnSearchResultsRenderer", fake_youtube.fixture_text("search_empty")
        )
        channel = fake_youtube.CHANNEL
        self.assertEqual(route("browse", {"browseId": channel}), "browse_channel_home")
        self.assertEqual(
            route("browse", {"browseId": channel, "params": fake_youtube.VIDEOS_TAB}),
            "browse_channel_videos",
        )
        self.assertEqual(
            route(
                "browse",
                {"browseId": channel, "params": fake_youtube.PLAYLISTS_TAB},
            ),
            "browse_channel_playlists",
        )
        for params, fixture in [
            (fake_youtube.SHORTS_TAB, "browse_channel_shorts"),
            (fake_youtube.LIVE_TAB, "browse_channel_live"),
            (fake_youtube.PODCASTS_TAB, "browse_channel_podcasts"),
        ]:
            self.assertEqual(
                route("browse", {"browseId": channel, "params": params}), fixture
            )
        self.assertEqual(
            route(
                "browse",
                {
                    "browseId": channel,
                    "params": fake_youtube.SEARCH_PARAMS,
                    "query": "anything",
                },
            ),
            "browse_channel_search",
        )
        self.assertEqual(
            route("browse", {"browseId": f"VL{fake_youtube.PLAYLIST}"}),
            "browse_playlist",
        )
        self.assertEqual(route("player", {"videoId": "x"}), "player")
        self.assertEqual(route("next", {"videoId": "x"}), "next")
        self.assertEqual(
            route("next", {"videoId": fake_youtube.CHAPTERED_VIDEO}), "next_chapters"
        )
        self.assertIn(
            fake_youtube.CHAPTERED_VIDEO, fake_youtube.fixture_text("search_all")
        )
        self.assertEqual(route("guide", {}), "guide_anonymous")
        with self.assertRaises(KeyError):
            route("browse", {"browseId": "FEwhat_to_watch"})
        with self.assertRaises(KeyError):
            route("reel", {})

    def test_every_channel_is_the_captured_one_under_its_own_id(self):
        home = fake_youtube.fixture_text("browse_channel_home")
        other = fake_youtube.as_channel(home, "UCother")
        self.assertNotIn(fake_youtube.CHANNEL, other)
        self.assertEqual(
            json.loads(other)["metadata"]["channelMetadataRenderer"]["externalId"],
            "UCother",
        )
        self.assertEqual(fake_youtube.as_channel(home, fake_youtube.CHANNEL), home)
        # Not a channel: as it is
        self.assertEqual(fake_youtube.as_channel(home, "VLPL1"), home)

    def test_sort_chips_and_the_about_continue_to_their_fixtures(self):
        continuations = fake_youtube.continuation_fixtures()
        chips = fake_youtube.chip_tokens(
            json.loads(fake_youtube.fixture_text("browse_channel_videos"))
        )
        self.assertEqual(set(chips), {"Latest", "Popular", "Oldest"})
        for label, fixture in fake_youtube.SORTED.items():
            self.assertEqual(
                fake_youtube.route(
                    "browse", {"continuation": chips[label]}, continuations
                ),
                fixture,
            )
        home = json.loads(fake_youtube.fixture_text("browse_channel_home"))
        self.assertEqual(
            fake_youtube.route(
                "browse",
                {"continuation": fake_youtube.about_token(home)},
                continuations,
            ),
            "browse_channel_about",
        )

    def test_each_first_page_continues_once_then_ends(self):
        continuations = fake_youtube.continuation_fixtures()
        for first, following in fake_youtube.CONTINUED.items():
            tokens = fake_youtube.list_tokens(
                json.loads(fake_youtube.fixture_text(first))
            )
            self.assertTrue(tokens, first)
            self.assertEqual(
                fake_youtube.route(
                    "browse", {"continuation": tokens[0]}, continuations
                ),
                following,
            )
        # A page past the captured ones is empty, which ends the list
        self.assertIsNone(
            fake_youtube.route("search", {"continuation": "later"}, continuations)
        )

    def test_images_point_at_the_fake(self):
        text = (
            '{"a":"https://i.ytimg.com/vi/x/hq.jpg","b":"//yt3.googleusercontent.com/y",'
            '"c":"https://yt3.ggpht.com/z","d":"https://www.youtube.com/watch"}'
        )
        self.assertEqual(
            json.loads(fake_youtube.rewrite_images(text, "http://127.0.0.1:9")),
            {
                "a": "http://127.0.0.1:9/img/i.ytimg.com/vi/x/hq.jpg",
                "b": "http://127.0.0.1:9/img/yt3.googleusercontent.com/y",
                "c": "http://127.0.0.1:9/img/yt3.ggpht.com/z",
                "d": "https://www.youtube.com/watch",
            },
        )

    def test_images_are_pngs_that_never_change(self):
        first = fake_youtube.image_png("/img/i.ytimg.com/vi/a/hq.jpg")
        self.assertEqual(first[:8], b"\x89PNG\r\n\x1a\n")
        self.assertEqual(first, fake_youtube.image_png("/img/i.ytimg.com/vi/a/hq.jpg"))
        self.assertNotEqual(
            first, fake_youtube.image_png("/img/i.ytimg.com/vi/b/hq.jpg")
        )

    def test_the_fake_yt_dlp_reports_a_version_and_a_runtime(self):
        import subprocess

        with tempfile.TemporaryDirectory() as directory:
            script = fake_youtube.write_fake_ytdlp(Path(directory) / "bin")
            version = subprocess.run(
                [str(script), "--version"], capture_output=True, text=True
            )
            self.assertEqual(version.returncode, 0)
            self.assertEqual(version.stdout.strip(), fake_youtube.FAKE_YTDLP_VERSION)
            probe = subprocess.run(
                [str(script), "--ignore-config", "--verbose"],
                capture_output=True,
                text=True,
            )
            self.assertIn(
                f"[debug] JS runtimes: {fake_youtube.FAKE_JS_RUNTIME}", probe.stderr
            )

    def test_the_fake_yt_dlp_extracts_the_fakes_stream_but_one_gone_video(self):
        import subprocess

        with tempfile.TemporaryDirectory() as directory:
            media = "http://127.0.0.1:1/media"
            script = fake_youtube.write_fake_ytdlp(
                Path(directory) / "bin", media_url=media
            )
            extract = lambda video_id: subprocess.run(  # noqa: E731
                [
                    str(script),
                    "-J",
                    "--no-playlist",
                    "--extractor-args",
                    "youtube:player_client=web",
                    "--",
                    f"https://www.youtube.com/watch?v={video_id}",
                ],
                capture_output=True,
                text=True,
            )
            found = extract("WhWc3b3KhnY")
            self.assertEqual(found.returncode, 0, found.stderr)
            video = json.loads(found.stdout)
            self.assertEqual(video["id"], "WhWc3b3KhnY")
            self.assertEqual(video["duration"], fake_youtube.STREAM_SECONDS)
            (stream,) = video["formats"]
            self.assertEqual(stream["url"], f"{media}/WhWc3b3KhnY.webm")
            self.assertEqual(
                (stream["acodec"], stream["vcodec"], stream["ext"]),
                ("opus", "none", "webm"),
            )
            self.assertEqual(stream["filesize"], fake_youtube.STREAM.stat().st_size)
            gone = extract(fake_youtube.UNAVAILABLE_VIDEO)
            self.assertEqual(gone.returncode, 1)
            self.assertIn("This video is unavailable", gone.stderr)
            # Without a stream, nothing is extracted
            bare = fake_youtube.write_fake_ytdlp(Path(directory) / "bare")
            nothing = subprocess.run(
                [str(bare), "-J", "--", "https://www.youtube.com/watch?v=WhWc3b3KhnY"],
                capture_output=True,
                text=True,
            )
            self.assertEqual(nothing.returncode, 1)
            self.assertIn("extracts nothing", nothing.stderr)

    def test_the_stream_is_two_and_a_half_minutes_of_opus_in_webm(self):
        data = fake_youtube.STREAM.read_bytes()
        # EBML header, then the WebM doctype and Opus
        self.assertEqual(data[:4], bytes.fromhex("1a45dfa3"))
        self.assertIn(b"webm", data[:64])
        self.assertIn(b"A_OPUS", data[:512])
        self.assertEqual(fake_youtube.STREAM_SECONDS, 150)

    def test_byte_ranges(self):
        self.assertIsNone(fake_youtube.byte_range(None, 100))
        self.assertEqual(fake_youtube.byte_range("bytes=0-9", 100), (0, 9))
        self.assertEqual(fake_youtube.byte_range("bytes=90-", 100), (90, 99))
        self.assertEqual(fake_youtube.byte_range("bytes=95-200", 100), (95, 99))
        self.assertEqual(fake_youtube.byte_range("bytes=-10", 100), (90, 99))
        for unsatisfiable in ("bytes=100-", "bytes=5-2", "bytes=-", "items=0-1"):
            with self.assertRaises(ValueError, msg=unsatisfiable):
                fake_youtube.byte_range(unsatisfiable, 100)

    def test_each_video_is_the_captured_player_under_its_own_id_and_title(self):
        player = fake_youtube.fixture_text("player")
        titles = fake_youtube.video_titles()
        self.assertEqual(titles["WhWc3b3KhnY"], "Spring - Blender Open Movie")
        answered = json.loads(
            fake_youtube.as_video(player, "WhWc3b3KhnY", titles["WhWc3b3KhnY"])
        )
        self.assertEqual(answered["videoDetails"]["videoId"], "WhWc3b3KhnY")
        self.assertEqual(
            answered["videoDetails"]["title"], "Spring - Blender Open Movie"
        )
        self.assertNotIn(fake_youtube.PLAYER_VIDEO, json.dumps(answered))
        # Without a known title, only the id changes; the captured video is
        # itself
        self.assertNotIn(
            fake_youtube.PLAYER_VIDEO, fake_youtube.as_video(player, "unknownvid1")
        )
        self.assertEqual(
            fake_youtube.as_video(player, fake_youtube.PLAYER_VIDEO, "x"), player
        )

    def test_the_fake_streams_byte_ranges_and_records_each_request(self):
        import urllib.error
        import urllib.request

        fake = fake_youtube.FakeYoutube().start()
        try:
            whole = fake_youtube.STREAM.read_bytes()
            url = f"{fake.media_url}/WhWc3b3KhnY.webm"
            with urllib.request.urlopen(url, timeout=10) as response:
                self.assertEqual(response.status, 200)
                self.assertEqual(response.headers["content-type"], "audio/webm")
                self.assertEqual(response.read(), whole)
            ranged = urllib.request.Request(url, headers={"range": "bytes=100-199"})
            with urllib.request.urlopen(ranged, timeout=10) as response:
                self.assertEqual(response.status, 206)
                self.assertEqual(
                    response.headers["content-range"], f"bytes 100-199/{len(whole)}"
                )
                self.assertEqual(response.read(), whole[100:200])
            past = urllib.request.Request(
                url, headers={"range": f"bytes={len(whole)}-"}
            )
            with self.assertRaises(urllib.error.HTTPError) as error:
                urllib.request.urlopen(past, timeout=10)
            error.exception.close()
            self.assertEqual(error.exception.code, 416)
            with self.assertRaises(urllib.error.HTTPError) as error:
                urllib.request.urlopen(f"{fake.media_url}/x.mp4", timeout=10)
            error.exception.close()
            self.assertEqual(error.exception.code, 404)
            self.assertEqual(fake.requests, ["media:WhWc3b3KhnY"] * 3)
        finally:
            fake.stop()

    def test_the_fake_serves_over_http(self):
        import urllib.request

        fake = fake_youtube.FakeYoutube().start()
        try:
            request = urllib.request.Request(
                f"{fake.innertube_url}/search?prettyPrint=false",
                data=b'{"query":"blender"}',
                method="POST",
            )
            with urllib.request.urlopen(request, timeout=10) as response:
                body = response.read().decode()
            self.assertIn(f"{fake.url}/img/i.ytimg.com/", body)
            self.assertNotIn('"https://i.ytimg.com/', body)
            self.assertEqual(fake.requests, ["search:"])
        finally:
            fake.stop()

    def test_the_fake_serves_images_and_records_each_fetch(self):
        import urllib.request

        fake = fake_youtube.FakeYoutube().start()
        try:
            self.assertEqual(fake.thumbnail_url, f"{fake.url}/img/i.ytimg.com")
            path = "/img/i.ytimg.com/vi/abcdefghijk/mqdefault.jpg"
            with urllib.request.urlopen(f"{fake.url}{path}", timeout=10) as response:
                self.assertEqual(response.headers["content-type"], "image/png")
                self.assertEqual(response.read(), fake_youtube.image_png(path))
            self.assertEqual(fake.requests, [f"img:{path}"])
        finally:
            fake.stop()

    def test_the_fake_yt_dlp_exports_the_fake_browsers_cookies(self):
        import subprocess

        with tempfile.TemporaryDirectory() as directory:
            script = fake_youtube.write_fake_ytdlp(Path(directory) / "bin")
            home = Path(directory) / "home"
            fake_youtube.write_fake_browsers(home)
            firefox = home / ".mozilla" / "firefox"
            self.assertIn("Name=default", (firefox / "profiles.ini").read_text())
            self.assertTrue((firefox / "fixture.work" / "cookies.sqlite").is_file())
            self.assertTrue(
                (home / "config" / "chromium" / "Default" / "Cookies").is_file()
            )

            def export(browser):
                jar = Path(directory) / f"{browser.replace('/', '_')}.txt"
                run = subprocess.run(
                    [
                        str(script),
                        "--ignore-config",
                        "--no-update",
                        "--cookies-from-browser",
                        browser,
                        "--cookies",
                        str(jar),
                    ],
                    capture_output=True,
                    text=True,
                )
                return run, jar.read_text() if jar.exists() else None

            run, jar = export(f"firefox:{firefox / 'fixture.default'}")
            self.assertEqual(run.returncode, 0, run.stderr)
            self.assertIn(f"SAPISID\t{fake_youtube.SIGNED_IN_SAPISID}", jar)
            self.assertIn("__Secure-3PSID", jar)
            run, jar = export(f"firefox:{firefox / 'fixture.work'}")
            self.assertEqual(run.returncode, 0, run.stderr)
            self.assertNotIn("SAPISID", jar)
            run, jar = export("chromium:Default")
            self.assertIn("(12 could not be decrypted)", run.stdout)
            self.assertIn("no key found", run.stderr)
            self.assertEqual(jar.strip(), "# Netscape HTTP Cookie File")
            run, jar = export("opera")
            self.assertNotEqual(run.returncode, 0)
            self.assertIsNone(jar)

    def test_the_fakes_account_menu_and_phone_sign_in(self):
        import urllib.error
        import urllib.request

        fake = fake_youtube.FakeYoutube().start()
        try:

            def post(url, cookie=None):
                headers = {"cookie": cookie} if cookie else {}
                request = urllib.request.Request(
                    url, data=b"{}", method="POST", headers=headers
                )
                try:
                    with urllib.request.urlopen(request, timeout=10) as response:
                        return response.status, json.loads(response.read())
                except urllib.error.HTTPError as error:
                    return error.code, json.loads(error.read())

            menu = f"{fake.innertube_url}/account/account_menu"
            _, signed_in = post(
                menu, f"SAPISID={fake_youtube.SIGNED_IN_SAPISID}; SID=x"
            )
            self.assertIn("MoosicBox Test", json.dumps(signed_in))
            self.assertIn(f"{fake.url}/img/yt3.ggpht.com/", json.dumps(signed_in))
            _, revoked = post(menu, "SAPISID=revoked")
            self.assertTrue(
                revoked["responseContext"]["mainAppWebResponseContext"]["loggedOut"]
            )

            status, code = post(f"{fake.oauth_url}/device/code")
            self.assertEqual(status, 200)
            self.assertEqual(code["user_code"], fake_youtube.OAUTH_USER_CODE)
            status, pending = post(f"{fake.oauth_url}/token")
            self.assertEqual(status, 428)
            self.assertEqual(pending["error"], "authorization_pending")
            self.assertIn("oauth:device", fake.requests)
        finally:
            fake.stop()

    def test_a_cookie_jar_signs_in_only_with_a_sapisid(self):
        self.assertIn("SAPISID\tx", fake_youtube.cookie_jar("x"))
        self.assertNotIn("SAPISID", fake_youtube.cookie_jar(None))
        with self.assertRaises(ValueError):
            seeded_server.SeededServer("/nonexistent", "/tmp/x").sign_in_to_youtube(
                "magic"
            )


if __name__ == "__main__":
    unittest.main()
