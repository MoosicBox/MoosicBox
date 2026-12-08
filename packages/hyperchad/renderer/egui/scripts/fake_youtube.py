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
  once and nothing to render), any channel's (the captured channel's,
  under the id asked for) home, videos, Shorts, live,
  podcasts and playlists tabs, its videos sorted Popular and Oldest (the
  videos tab's chips), its about, a search of it (any query), a playlist,
  each list's next page (later pages are empty),
  a video's player (the captured player's, under the id asked for and
  with the title the captured lists give it) and
  watch page (the first video found for "blender" has the captured watch
  page with chapters), and the guide.
* Every thumbnail and avatar URL in them is rewritten to
  `GET /img/<host>/<path>` here (the stand-in's own image hosts; the seeded
  server's `YOUTUBE_THUMBNAIL_URL` is `/img/i.ytimg.com` here too), which
  answers with a PNG whose color and stripes are made from the URL, so each
  image differs from the next but never between runs. Only the server
  fetches them: it serves the app every image resized from
  `/files/videos|channels|video-playlists/...` (each fetch is recorded as
  `img:<path>`).
* The account menu answers signed in as the fixtures' account ("MoosicBox
  Test", `@moosicboxtest`) to a request whose `SAPISID` cookie is
  `signed-in`, and signed out to any other (a session YouTube no longer
  accepts).
* The phone sign-in's OAuth device flow (`POST /o/oauth2/device/code` and
  `/o/oauth2/token`, the server's `YOUTUBE_OAUTH_URL`) hands out the code
  `OAUTH_USER_CODE` and waits for an approval that never comes.

* `GET /media/<id>.webm` is every video's stream (`STREAM`, with byte
  ranges), which the stand-in yt-dlp extracts, so the videos play and
  download. Each request is recorded as `media:<id>`.

`write_fake_ytdlp` writes the stand-in yt-dlp, and `write_fake_browsers` the
browser profiles of a home that the server finds signed in to YouTube (see
each).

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

# Every video's stream: a quiet 330 Hz tone, Opus in WebM (YouTube's itag 251),
# 2:30 long like the captured player (`STREAM_SECONDS`); see the README.
STREAM = Path(__file__).resolve().parent / "media/video_stream.webm"

# The Blender channel the channel fixtures were captured from, and the
# playlist the playlist fixtures were.
CHANNEL = "UCSMOQeBJ2RAnuFungnQOxLg"
# The video the player fixture was captured from.
PLAYER_VIDEO = "SkVqJ1SGeL0"
PLAYLIST = "PLa1F2ddGya_87HJ72v_IgKUTNLIXSMfvB"

# moosicbox_youtube_models::innertube::ChannelTabParams::params, and
# CHANNEL_SEARCH_PARAMS
VIDEOS_TAB = "EgZ2aWRlb3PyBgQKAjoA"
SHORTS_TAB = "EgZzaG9ydHPyBgUKA5oBAA%3D%3D"
LIVE_TAB = "EgdzdHJlYW1z8gYECgJ6AA%3D%3D"
PODCASTS_TAB = "Eghwb2RjYXN0c_IGBQoDugEA"
PLAYLISTS_TAB = "EglwbGF5bGlzdHPyBgoKCEIGCgIQaCIA"
SEARCH_PARAMS = "EgZzZWFyY2jyBgQKAloA"

# A channel's tabs by their params, and the fixture each answers with.
TABS = {
    VIDEOS_TAB: "browse_channel_videos",
    SHORTS_TAB: "browse_channel_shorts",
    LIVE_TAB: "browse_channel_live",
    PODCASTS_TAB: "browse_channel_podcasts",
    PLAYLISTS_TAB: "browse_channel_playlists",
    SEARCH_PARAMS: "browse_channel_search",
}

# Each list's first page, and the fixture of the page its continuation asks for.
CONTINUED = {
    "search_all": "search_all_continuation",
    "browse_channel_videos": "browse_channel_videos_continuation",
    "browse_channel_videos_popular": "browse_channel_videos_popular_continuation",
    "browse_channel_playlists": "browse_channel_playlists_continuation",
    "browse_channel_search": "browse_channel_search_continuation",
    "browse_playlist": "browse_playlist_continuation",
}

# The videos tab's sort chips, and the fixture of the tab sorted that way.
SORTED = {
    "Popular": "browse_channel_videos_popular",
    "Oldest": "browse_channel_videos_oldest",
}

# The hosts YouTube serves thumbnails and avatars from, with or without a
# scheme (`//yt3.googleusercontent.com/...` appears too).
IMAGE_HOSTS = re.compile(
    r"(?:https?:)?//(i\.ytimg\.com|i[0-9]\.ytimg\.com|yt3\.ggpht\.com|yt3\.googleusercontent\.com)/"
)

IMAGE_SIZE = (320, 180)

# The query the captured search answers; others find nothing.
SEARCH_QUERY = "blender"

# The first video that search finds. Its watch page is the captured one with
# chapters (`next_chapters`, from another video), so its page shows them;
# every other video's is `next`.
CHAPTERED_VIDEO = "WhWc3b3KhnY"

# The second video that search finds: the stand-in yt-dlp answers it as
# YouTube answers a video that's gone, so playing or downloading it fails.
UNAVAILABLE_VIDEO = "_cMxraX_5RE"

# How long every video's stream is: the captured player's length (2:30).
STREAM_SECONDS = 150

# The phone sign-in's code, and where it is entered.
OAUTH_USER_CODE = "MBX-QRS-TUVW"
OAUTH_DEVICE_CODE = json.dumps(
    {
        "device_code": "fake-device-code",
        "user_code": OAUTH_USER_CODE,
        "verification_url": "https://www.google.com/device",
        "expires_in": 1800,
        "interval": 5,
    }
)
OAUTH_PENDING = json.dumps(
    {"error": "authorization_pending", "error_description": "Precondition Required"}
)

# The SAPISID cookie value the account menu answers signed in to.
SIGNED_IN_SAPISID = "signed-in"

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


def list_tokens(response):
    """The continuation tokens of a response's lists (its `contents` and
    continuation actions), not of its header's panels."""
    tokens = []
    for key in ("contents", "onResponseReceivedActions", "onResponseReceivedCommands"):
        if key in response:
            tokens.extend(continuation_tokens(response[key]))
    return tokens


def chip_tokens(response):
    """The tokens of a response's sort chips, by label."""
    chips = {}

    def walk(value):
        if isinstance(value, dict):
            chip = value.get("chipViewModel")
            if isinstance(chip, dict):
                tokens = continuation_tokens(chip)
                if tokens:
                    chips.setdefault(chip.get("text"), tokens[0])
            for child in value.values():
                walk(child)
        elif isinstance(value, list):
            for child in value:
                walk(child)

    walk(response)
    return chips


def about_token(home):
    """The token of a channel home page's about: the panel its header's
    description opens."""
    header = home["header"]["pageHeaderRenderer"]["content"]["pageHeaderViewModel"]
    return continuation_tokens(header["description"])[0]


def continuation_fixtures():
    """Maps each continuation token the fixtures hand out to the fixture it
    asks for: the videos tab's chips to the tab sorted, the home page's
    about to the about, and each first page's lists to its next page."""
    videos = json.loads(fixture_text("browse_channel_videos"))
    fixtures = {
        chip_tokens(videos)[label]: fixture for label, fixture in SORTED.items()
    }
    fixtures[about_token(json.loads(fixture_text("browse_channel_home")))] = (
        "browse_channel_about"
    )
    for first, following in CONTINUED.items():
        for token in list_tokens(json.loads(fixture_text(first))):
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
            return TABS.get(params, "browse_channel_home")
        if browse_id.startswith("VL"):
            return "browse_playlist"
        raise KeyError(f"browse {browse_id}")
    if endpoint == "next":
        if body.get("videoId") == CHAPTERED_VIDEO:
            return "next_chapters"
        return "next"
    if endpoint == "player":
        return "player"
    if endpoint == "guide":
        return "guide_anonymous"
    raise KeyError(endpoint)


def as_channel(text, browse_id):
    """A channel page answered for `browse_id`: the captured channel's
    page, its id swapped for `browse_id`, so every channel is the captured
    one under its own id (its tabs link to its own pages)."""
    if not browse_id.startswith("UC") or browse_id == CHANNEL:
        return text
    return text.replace(CHANNEL, browse_id)


def runs_text(value):
    """The text of an InnerTube text object (`simpleText` or `runs`)."""
    if isinstance(value, dict):
        if "simpleText" in value:
            return value["simpleText"]
        if "runs" in value:
            return "".join(run.get("text", "") for run in value["runs"])
    return None


def video_titles():
    """Each video's title as the captured responses list it, by its id
    (the first one listed)."""
    titles = {}

    def walk(value):
        if isinstance(value, dict):
            video_id = value.get("videoId")
            title = runs_text(value.get("title"))
            if isinstance(video_id, str) and title:
                titles.setdefault(video_id, title)
            for child in value.values():
                walk(child)
        elif isinstance(value, list):
            for child in value:
                walk(child)

    for path in sorted(FIXTURES.glob("*.json")):
        walk(json.loads(path.read_text()))
    return titles


def as_video(text, video_id, title=None):
    """A player response answered for `video_id`: the captured player's,
    its id swapped for `video_id` and its title for `title` (when the
    captures list one), so every video is the captured one under its own id
    and name (its stream is extracted, and its download named, as its
    own)."""
    if not video_id or video_id == PLAYER_VIDEO:
        return text
    text = text.replace(PLAYER_VIDEO, video_id)
    if title is None:
        return text
    player = json.loads(text)
    player["videoDetails"]["title"] = title
    microformat = player.get("microformat", {}).get("playerMicroformatRenderer")
    if microformat is not None:
        microformat["title"] = {"simpleText": title}
    return json.dumps(player)


def rewrite_images(text, base):
    """Points the response's image URLs at `base` (`http://host:port`)."""
    return IMAGE_HOSTS.sub(lambda match: f"{base}/img/{match.group(1)}/", text)


def byte_range(header, length):
    """The `(start, end)` (inclusive) a `Range: bytes=...` `header` asks of
    `length` bytes; `None` for the whole, and `ValueError` when it can't be
    satisfied."""
    if not header:
        return None
    match = re.fullmatch(r"bytes=(\d*)-(\d*)", header.strip())
    if match is None or match.groups() == ("", ""):
        raise ValueError(header)
    first, last = match.groups()
    if first == "":
        start, end = max(0, length - int(last)), length - 1
    else:
        start = int(first)
        end = min(int(last), length - 1) if last else length - 1
    if start >= length or start > end:
        raise ValueError(header)
    return start, end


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
                if path == "/o/oauth2/device/code":
                    fake.requests.append("oauth:device")
                    self.respond(200, "application/json", OAUTH_DEVICE_CODE.encode())
                    return
                if path == "/o/oauth2/token":
                    self.respond(428, "application/json", OAUTH_PENDING.encode())
                    return
                if not path.startswith("/youtubei/v1/"):
                    self.respond(404, "text/plain", b"not found")
                    return
                endpoint = path.rsplit("/", 1)[-1]
                fake.requests.append(f"{endpoint}:{body.get('browseId') or ''}")
                if endpoint == "account_menu":
                    cookies = self.headers.get("cookie") or ""
                    signed_in = f"SAPISID={SIGNED_IN_SAPISID}" in cookies
                    name = (
                        "account_menu_signed_in"
                        if signed_in
                        else "account_menu_anonymous"
                    )
                    self.respond(
                        200,
                        "application/json",
                        rewrite_images(fixture_text(name), fake.url).encode(),
                    )
                    return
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
                if endpoint == "browse":
                    text = as_channel(text, body.get("browseId") or "")
                elif endpoint == "player":
                    video_id = body.get("videoId") or ""
                    text = as_video(text, video_id, fake.titles.get(video_id))
                self.respond(
                    200,
                    "application/json",
                    rewrite_images(text, fake.url).encode(),
                )

            def do_GET(self):
                if self.path.startswith("/media/"):
                    self.stream()
                    return
                if not self.path.startswith("/img/"):
                    self.respond(404, "text/plain", b"not found")
                    return
                fake.requests.append(f"img:{self.path}")
                self.respond(200, "image/png", image_png(self.path))

            def stream(self):
                name = self.path.split("?", 1)[0].removeprefix("/media/")
                if not name.endswith(".webm"):
                    self.respond(404, "text/plain", b"not found")
                    return
                fake.requests.append(f"media:{name.removesuffix('.webm')}")
                length = len(fake.stream)
                try:
                    wanted = byte_range(self.headers.get("range"), length)
                except ValueError:
                    self.send_response(416)
                    self.send_header("content-range", f"bytes */{length}")
                    self.send_header("content-length", "0")
                    self.end_headers()
                    return
                start, end = wanted or (0, length - 1)
                body = fake.stream[start : end + 1]
                self.send_response(200 if wanted is None else 206)
                self.send_header("content-type", "audio/webm")
                self.send_header("accept-ranges", "bytes")
                if wanted is not None:
                    self.send_header("content-range", f"bytes {start}-{end}/{length}")
                self.send_header("content-length", str(len(body)))
                self.end_headers()
                try:
                    self.wfile.write(body)
                except (BrokenPipeError, ConnectionResetError):
                    # The player stops reading when it seeks or stops
                    pass

        self.requests = []
        self.titles = video_titles()
        self.stream = STREAM.read_bytes()
        self.server = ThreadingHTTPServer(("127.0.0.1", port), Handler)
        self.server.daemon_threads = True
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        self.innertube_url = f"{self.url}/youtubei/v1"
        # Where the server finds a video's thumbnails by its id
        # (`YOUTUBE_THUMBNAIL_URL`): the stand-in's own `i.ytimg.com`.
        self.thumbnail_url = f"{self.url}/img/i.ytimg.com"
        self.oauth_url = f"{self.url}/o/oauth2"
        # Where the stand-in yt-dlp finds the videos' stream
        self.media_url = f"{self.url}/media"
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)

    def start(self):
        self.thread.start()
        return self

    def stop(self):
        self.server.shutdown()
        self.server.server_close()


FAKE_YTDLP_VERSION = "2026.11.23"
FAKE_JS_RUNTIME = "deno-2.5.6"


def cookie_jar(sapisid):
    """A Netscape cookies.txt of youtube.com cookies; signed in (with the
    session cookies) when `sapisid` is given."""
    lines = ["# Netscape HTTP Cookie File"]
    cookies = [("PREF", "f6=40000000"), ("VISITOR_INFO1_LIVE", "fake-visitor")]
    if sapisid is not None:
        cookies += [
            ("SAPISID", sapisid),
            ("__Secure-3PAPISID", sapisid),
            ("__Secure-3PSID", "fake-psid"),
            ("LOGIN_INFO", "fake-login-info"),
        ]
    for name, value in cookies:
        lines.append(f".youtube.com\tTRUE\t/\tTRUE\t2000000000\t{name}\t{value}")
    return "\n".join(lines) + "\n"


def ytdlp_video_json(video_id, media_url, size):
    """What the stand-in yt-dlp prints for `video_id` (`-J`): the video
    with one audio-only format, its stream at `media_url` (`STREAM`, `size`
    bytes)."""
    return json.dumps(
        {
            "_type": "video",
            "id": video_id,
            "title": "",
            "duration": STREAM_SECONDS,
            "live_status": "not_live",
            "formats": [
                {
                    "format_id": "251",
                    "format_note": "the seeded server's stream",
                    "url": f"{media_url}/{video_id}.webm",
                    "ext": "webm",
                    "acodec": "opus",
                    "vcodec": "none",
                    "asr": 48000,
                    "audio_channels": 1,
                    "abr": 8,
                    "filesize": size,
                }
            ],
        },
        separators=(",", ":"),
    )


def write_fake_ytdlp(directory, media_url=None):
    """Writes a `yt-dlp` that reports a fixed version and JavaScript runtime
    (what the settings show) into `directory`, and returns its path.

    With a `media_url` (`FakeYoutube.media_url`), it extracts every video
    (`-J ... -- <watch URL>`) as `STREAM` there (`ytdlp_video_json`), except
    `UNAVAILABLE_VIDEO`, which it
    answers as YouTube answers a video that's gone; without one, every
    extraction fails, so the YouTube pages never play.

    Asked for a browser's cookies (`--cookies-from-browser B --cookies
    FILE`), it writes them as the browsers of `write_fake_browsers` have
    them: the Firefox profile named "default" signed in (its `SAPISID` is
    the one the account menu answers signed in to), the other Firefox
    profiles signed out, and Chromium's cookies undecryptable without the
    keyring's key."""
    directory.mkdir(parents=True, exist_ok=True)
    signed_in = directory / "signed-in-cookies.txt"
    signed_in.write_text(cookie_jar(SIGNED_IN_SAPISID))
    signed_out = directory / "signed-out-cookies.txt"
    signed_out.write_text(cookie_jar(None))
    if media_url is None:
        extract = (
            'echo "ERROR: the seeded server\'s yt-dlp extracts nothing" >&2\nexit 1\n'
        )
    else:
        # The video's JSON, with its id in place of the placeholder
        template = ytdlp_video_json("VIDEO_ID", media_url, STREAM.stat().st_size)
        (directory / "video.json").write_text(template)
        extract = (
            'id="${last##*v=}"\n'
            f'if [ "$id" = "{UNAVAILABLE_VIDEO}" ]; then\n'
            '    echo "ERROR: [youtube] $id: This video is unavailable" >&2\n'
            "    exit 1\n"
            "fi\n"
            f'sed "s/VIDEO_ID/$id/g" "{directory / "video.json"}"\n'
            "exit 0\n"
        )
    script = directory / "yt-dlp"
    script.write_text(
        "#!/bin/sh\n"
        f'if [ "$1" = "--version" ]; then echo {FAKE_YTDLP_VERSION}; exit 0; fi\n'
        'browser=""\n'
        'jar=""\n'
        'last=""\n'
        "while [ $# -gt 0 ]; do\n"
        '    case "$1" in\n'
        '        --cookies-from-browser) browser="$2"; shift 2 ;;\n'
        '        --cookies) jar="$2"; shift 2 ;;\n'
        '        *) last="$1"; shift ;;\n'
        "    esac\n"
        "done\n"
        'if [ -n "$browser" ] && [ -n "$jar" ]; then\n'
        '    case "$browser" in\n'
        "        firefox:*.default)\n"
        f'            cp "{signed_in}" "$jar"\n'
        '            echo "Extracted 6 cookies from firefox"\n'
        "            exit 0 ;;\n"
        "        firefox:*)\n"
        f'            cp "{signed_out}" "$jar"\n'
        '            echo "Extracted 2 cookies from firefox"\n'
        "            exit 0 ;;\n"
        "        chromium*)\n"
        "            printf '# Netscape HTTP Cookie File\\n' > \"$jar\"\n"
        '            echo "Extracted 12 cookies from chromium (12 could not be decrypted)"\n'
        '            echo "WARNING: cannot decrypt v11 cookies: no key found" >&2\n'
        "            exit 0 ;;\n"
        "    esac\n"
        '    echo "ERROR: no such browser profile: $browser" >&2\n'
        "    exit 1\n"
        "fi\n"
        f'echo "[debug] JS runtimes: {FAKE_JS_RUNTIME}" >&2\n' + extract
    )
    script.chmod(0o755)
    return script


def write_fake_browsers(home):
    """Writes browser profiles under `home` (a Linux home whose config
    directory is `home/config`) for the server to find: Firefox's
    "default" profile (signed in) and "work" profile (signed out), and a
    Chromium profile whose cookies can't be decrypted. Only their names
    and cookie databases' places matter: the stand-in yt-dlp answers
    their cookies."""
    firefox = home / ".mozilla" / "firefox"
    firefox.mkdir(parents=True, exist_ok=True)
    (firefox / "profiles.ini").write_text(
        "[Profile0]\nName=default\nIsRelative=1\nPath=fixture.default\nDefault=1\n\n"
        "[Profile1]\nName=work\nIsRelative=1\nPath=fixture.work\n"
    )
    for profile in ("fixture.default", "fixture.work"):
        (firefox / profile).mkdir(exist_ok=True)
        (firefox / profile / "cookies.sqlite").write_bytes(b"")
    chromium = home / "config" / "chromium" / "Default"
    chromium.mkdir(parents=True, exist_ok=True)
    (chromium / "Cookies").write_bytes(b"")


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
