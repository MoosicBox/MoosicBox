#!/usr/bin/env python3
"""A stand-in YouTube for the seeded server's YouTube provider.

The provider asks InnerTube at the server's `YOUTUBE_INNERTUBE_URL`, which the
seeded server points here, and finds yt-dlp on its `PATH`, where the seeded
server puts `write_fake_ytdlp`'s script. Nothing reaches the network, so the
YouTube pages render the same on every run:

* `POST /youtubei/v1/<endpoint>` answers with the captured InnerTube fixtures
  of `packages/youtube/tests/fixtures/innertube/` (the Blender channel, its
  playlists and open movies): a search for "blender" (any other search
  finds nothing, so searching the seeded library gets YouTube's answer at
  once and nothing to render), a channel's home, videos and
  playlists tabs, a playlist, each list's next page (later pages are empty),
  a video's player and watch page, and the guide.
* Every thumbnail and avatar URL in them is rewritten to
  `GET /img/<host>/<path>` here, which answers with a PNG whose color and
  stripes are made from the URL, so each image differs from the next but
  never between runs.

Standalone use (prints the InnerTube URL and serves until interrupted):

    python3 fake_youtube.py
"""

import hashlib
import io
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import re
import sys
import threading

FIXTURES = (
    Path(__file__).resolve().parents[5] / "packages/youtube/tests/fixtures/innertube"
)

# The Blender channel the channel fixtures were captured from, and the
# playlist the playlist fixtures were.
CHANNEL = "UCSMOQeBJ2RAnuFungnQOxLg"
PLAYLIST = "PLa1F2ddGya_87HJ72v_IgKUTNLIXSMfvB"

# moosicbox_youtube_models::innertube::ChannelTab::params
VIDEOS_TAB = "EgZ2aWRlb3PyBgQKAjoA"
PLAYLISTS_TAB = "EglwbGF5bGlzdHPyBgoKCEIGCgIQaCIA"

# Each list's first page, and the fixture of the page its continuation asks for.
CONTINUED = {
    "search_all": "search_all_continuation",
    "browse_channel_videos": "browse_channel_videos_continuation",
    "browse_channel_playlists": "browse_channel_playlists_continuation",
    "browse_playlist": "browse_playlist_continuation",
}

# The hosts YouTube serves thumbnails and avatars from, with or without a
# scheme (`//yt3.googleusercontent.com/...` appears too).
IMAGE_HOSTS = re.compile(
    r"(?:https?:)?//(i\.ytimg\.com|i[0-9]\.ytimg\.com|yt3\.ggpht\.com|yt3\.googleusercontent\.com)/"
)

IMAGE_SIZE = (320, 180)

# The query the captured search answers; others find nothing.
SEARCH_QUERY = "blender"

# Responses that aren't captures: a search that finds nothing.
INLINE = {
    "search_empty": json.dumps(
        {
            "estimatedResults": "0",
            "contents": {
                "twoColumnSearchResultsRenderer": {
                    "primaryContents": {"sectionListRenderer": {"contents": []}}
                }
            },
        }
    ),
}


def fixture_text(name):
    if name in INLINE:
        return INLINE[name]
    return (FIXTURES / f"{name}.json").read_text()


def continuation_tokens(value):
    """Every `continuationCommand` token in a response, in document order."""
    tokens = []
    if isinstance(value, dict):
        command = value.get("continuationCommand")
        if isinstance(command, dict) and isinstance(command.get("token"), str):
            tokens.append(command["token"])
        for child in value.values():
            tokens.extend(continuation_tokens(child))
    elif isinstance(value, list):
        for child in value:
            tokens.extend(continuation_tokens(child))
    return tokens


def continuation_fixtures():
    """Maps each first page's continuation tokens to its next page's fixture."""
    fixtures = {}
    for first, following in CONTINUED.items():
        for token in continuation_tokens(json.loads(fixture_text(first))):
            fixtures.setdefault(token, following)
    return fixtures


def route(endpoint, body, continuations):
    """The fixture that answers `endpoint` with the request `body`.

    `None` stands for an empty response (a list's page past the captured
    ones), which ends the list. Anything else is unknown: `KeyError`.
    """
    token = body.get("continuation")
    if token is not None:
        if endpoint in ("search", "browse"):
            return continuations.get(token)
        raise KeyError(f"{endpoint} continuation")
    if endpoint == "search":
        if SEARCH_QUERY in body.get("query", "").lower():
            return "search_all"
        return "search_empty"
    if endpoint == "browse":
        browse_id = body.get("browseId", "")
        params = body.get("params")
        if browse_id.startswith("UC"):
            if params == VIDEOS_TAB:
                return "browse_channel_videos"
            if params == PLAYLISTS_TAB:
                return "browse_channel_playlists"
            return "browse_channel_home"
        if browse_id.startswith("VL"):
            return "browse_playlist"
        raise KeyError(f"browse {browse_id}")
    if endpoint == "next":
        return "next"
    if endpoint == "player":
        return "player"
    if endpoint == "guide":
        return "guide_anonymous"
    raise KeyError(endpoint)


def rewrite_images(text, base):
    """Points the response's image URLs at `base` (`http://host:port`)."""
    return IMAGE_HOSTS.sub(lambda match: f"{base}/img/{match.group(1)}/", text)


def image_png(path):
    """A deterministic PNG for the image at `path`: a color and stripes from
    its hash."""
    from PIL import Image, ImageDraw

    digest = hashlib.sha256(path.encode()).digest()
    color = tuple(64 + byte % 160 for byte in digest[:3])
    dark = tuple(max(0, c - 50) for c in color)
    image = Image.new("RGB", IMAGE_SIZE, color)
    draw = ImageDraw.Draw(image)
    stripes = 2 + digest[3] % 5
    width = IMAGE_SIZE[0] // (stripes * 2)
    for stripe in range(stripes):
        left = stripe * width * 2 + width // 2
        draw.rectangle((left, 0, left + width // 2, IMAGE_SIZE[1]), fill=dark)
    output = io.BytesIO()
    image.save(output, format="PNG", optimize=False)
    return output.getvalue()


class FakeYoutube:
    """Serves the fixtures and images on a local port until stopped."""

    def __init__(self, port=0):
        continuations = continuation_fixtures()
        fake = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def respond(self, status, content_type, body):
                self.send_response(status)
                self.send_header("content-type", content_type)
                self.send_header("content-length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_POST(self):
                path = self.path.split("?", 1)[0]
                length = int(self.headers.get("content-length") or 0)
                body = json.loads(self.rfile.read(length) or b"{}")
                if not path.startswith("/youtubei/v1/"):
                    self.respond(404, "text/plain", b"not found")
                    return
                endpoint = path.rsplit("/", 1)[-1]
                fake.requests.append(f"{endpoint}:{body.get('browseId') or ''}")
                try:
                    name = route(endpoint, body, continuations)
                except KeyError:
                    self.respond(
                        404,
                        "application/json",
                        b'{"error":{"code":404,"message":"Requested entity was not found."}}',
                    )
                    return
                text = "{}" if name is None else fixture_text(name)
                self.respond(
                    200,
                    "application/json",
                    rewrite_images(text, fake.url).encode(),
                )

            def do_GET(self):
                if not self.path.startswith("/img/"):
                    self.respond(404, "text/plain", b"not found")
                    return
                self.respond(200, "image/png", image_png(self.path))

        self.requests = []
        self.server = ThreadingHTTPServer(("127.0.0.1", port), Handler)
        self.server.daemon_threads = True
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        self.innertube_url = f"{self.url}/youtubei/v1"
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)

    def start(self):
        self.thread.start()
        return self

    def stop(self):
        self.server.shutdown()
        self.server.server_close()


FAKE_YTDLP_VERSION = "2026.11.23"
FAKE_JS_RUNTIME = "deno-2.5.6"


def write_fake_ytdlp(directory):
    """Writes a `yt-dlp` that reports a fixed version and JavaScript runtime
    (what the settings show) into `directory`, and returns its path.
    Extractions fail: the YouTube pages never play."""
    directory.mkdir(parents=True, exist_ok=True)
    script = directory / "yt-dlp"
    script.write_text(
        "#!/bin/sh\n"
        f'if [ "$1" = "--version" ]; then echo {FAKE_YTDLP_VERSION}; exit 0; fi\n'
        f'echo "[debug] JS runtimes: {FAKE_JS_RUNTIME}" >&2\n'
        'echo "ERROR: the seeded server\'s yt-dlp extracts nothing" >&2\n'
        "exit 1\n"
    )
    script.chmod(0o755)
    return script


def main():
    fake = FakeYoutube().start()
    print(fake.innertube_url, flush=True)
    try:
        threading.Event().wait()
    except KeyboardInterrupt:
        pass
    finally:
        fake.stop()


if __name__ == "__main__":
    sys.exit(main())
