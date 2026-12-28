#!/usr/bin/env python3
"""A real `moosicbox-server` with a small seeded library, for app scenarios.

The library is generated deterministically at run time: FLAC sine tones with
Vorbis comments (artist, album, title, track number, date) and a PNG cover per
album. The server runs with a fresh HOME, so its config and library SQLite
databases are temporary. It is seeded through the server's own HTTP API: turn off
"Require sign-in", create the `master` profile, then scan the fixture directory
with `/scan/run-scan-path`.

A new server only answers signed-in devices. The scenarios are about what the app
shows once it's in, so the seeding signs in with the link that the server's
`sign-in-link` command prints, turns the setting off, and signs out again.

Its YouTube provider asks a stand-in YouTube (`fake_youtube.py`) serving the
captured InnerTube fixtures (and the phone sign-in's OAuth endpoints), and
finds a stand-in yt-dlp on its `PATH` that extracts the stand-in's own
stream (one video fails as unavailable), so the YouTube pages and settings
render the same on every run, and videos play and download. Its HOME has browser profiles the stand-in
yt-dlp reads as signed in to YouTube, signed out, and unreadable.

A scenario can start it signed in to YouTube (`youtube_sign_in`):
`revoked-cookies` signs in with a cookies.txt YouTube no longer accepts, so
the sign-in needs a reconnect from the start.

Standalone use (prints the URL and keeps serving until interrupted):

    python3 seeded_server.py --server target/debug/moosicbox-server --root /tmp/seeded
"""

import argparse
import json
import math
import os
from pathlib import Path
import shutil
import signal
import socket
import struct
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

import fake_youtube

PROFILE = "master"
SAMPLE_RATE = 8000
BLOCK_SIZE = 4096
# 59 blocks of 4096 samples: ~30.2 s per track at 8 kHz, long enough to seek in.
BLOCKS = 59

# Scenario plans refer to these (e.g. /albums?albumId=1&source=Library).
EXPECTED_ALBUM_IDS = {
    "Sine Waves Vol. 1": 1,
    "Sine Waves Vol. 2": 2,
    "Reproducible Builds": 3,
    "Zero Latitude": 4,
}
EXPECTED_ARTIST_IDS = {
    "Aurora Fixture": 1,
    "The Deterministic Ensemble": 2,
    "Null Island Quartet": 3,
}

# Small but realistic: three artists, four albums, nine tracks. Names are long
# enough to exercise truncation without being absurd.
LIBRARY = [
    {
        "artist": "Aurora Fixture",
        "album": "Sine Waves Vol. 1",
        "date": "2019",
        "color": (196, 72, 64),
        "tracks": ["Opening Tone", "Second Harmonic", "Low Hum"],
    },
    {
        "artist": "Aurora Fixture",
        "album": "Sine Waves Vol. 2",
        "date": "2021",
        "color": (64, 132, 196),
        "tracks": ["Return of the Tone", "Octave Up"],
    },
    {
        "artist": "The Deterministic Ensemble",
        "album": "Reproducible Builds",
        "date": "2023",
        "color": (72, 168, 96),
        "tracks": ["Pinned Dependencies", "Locked Versions"],
    },
    {
        "artist": "Null Island Quartet",
        "album": "Zero Latitude",
        "date": "2024",
        "color": (200, 160, 48),
        "tracks": ["Equator", "Prime Meridian"],
    },
]


def crc8(data):
    crc = 0
    for byte in data:
        crc ^= byte
        for _ in range(8):
            crc = ((crc << 1) ^ 0x07) & 0xFF if crc & 0x80 else (crc << 1) & 0xFF
    return crc


def crc16(data):
    crc = 0
    for byte in data:
        crc ^= byte << 8
        for _ in range(8):
            crc = (
                ((crc << 1) ^ 0x8005) & 0xFFFF if crc & 0x8000 else (crc << 1) & 0xFFFF
            )
    return crc


def utf8_number(value):
    """FLAC's UTF-8-like frame number coding."""
    if value < 0x80:
        return bytes([value])
    if value < 0x800:
        return bytes([0xC0 | (value >> 6), 0x80 | (value & 0x3F)])
    return bytes(
        [0xE0 | (value >> 12), 0x80 | ((value >> 6) & 0x3F), 0x80 | (value & 0x3F)]
    )


def flac_bytes(frequency, tags):
    """Mono 16-bit FLAC with verbatim subframes: valid, simple and deterministic."""
    total = BLOCK_SIZE * BLOCKS
    streaminfo = struct.pack(">HH", BLOCK_SIZE, BLOCK_SIZE)
    streaminfo += (0).to_bytes(3, "big") * 2  # unknown min/max frame size
    # 20 bits rate, 3 bits channels-1, 5 bits bps-1, 36 bits total samples.
    packed = (SAMPLE_RATE << 44) | (0 << 41) | (15 << 36) | total
    streaminfo += packed.to_bytes(8, "big") + bytes(16)  # MD5 unknown
    vendor = b"moosicbox egui fixture"
    comments = [f"{key}={value}".encode() for key, value in tags.items()]
    vorbis = struct.pack("<I", len(vendor)) + vendor + struct.pack("<I", len(comments))
    for comment in comments:
        vorbis += struct.pack("<I", len(comment)) + comment
    out = bytearray(b"fLaC")
    out += bytes([0x00]) + len(streaminfo).to_bytes(3, "big") + streaminfo
    out += bytes([0x84]) + len(vorbis).to_bytes(3, "big") + vorbis
    for frame in range(BLOCKS):
        # Sync + fixed blocking, block size 4096 (code 12), 8 kHz (code 4),
        # mono, 16 bits per sample.
        header = bytes([0xFF, 0xF8, 0xC4, 0x08]) + utf8_number(frame)
        header += bytes([crc8(header)])
        samples = bytearray()
        for index in range(BLOCK_SIZE):
            n = frame * BLOCK_SIZE + index
            fade = min(1.0, n / 2000, (total - n) / 2000)
            value = int(
                9000 * fade * math.sin(2 * math.pi * frequency * n / SAMPLE_RATE)
            )
            samples += struct.pack(">h", value)
        body = header + bytes([0x02]) + samples  # verbatim subframe, no wasted bits
        out += body + struct.pack(">H", crc16(body))
    return bytes(out)


def write_cover(path, color, label):
    from PIL import Image, ImageDraw

    image = Image.new("RGB", (240, 240), color)
    draw = ImageDraw.Draw(image)
    dark = tuple(max(0, c - 60) for c in color)
    draw.rectangle((24, 24, 215, 215), outline=dark, width=12)
    draw.ellipse((80, 80, 160, 160), fill=dark)
    draw.text((32, 196), label[:24], fill=(255, 255, 255))
    image.save(path, format="PNG", optimize=False)


def generate_library(root):
    """Write the fixture library under `root`; return its expected shape."""
    root.mkdir(parents=True, exist_ok=True)
    expected = {"artists": set(), "albums": [], "tracks": 0}
    frequency = 220.0
    for entry in LIBRARY:
        album_dir = root / entry["artist"] / entry["album"]
        album_dir.mkdir(parents=True, exist_ok=True)
        write_cover(album_dir / "cover.png", entry["color"], entry["album"])
        write_cover(album_dir / "artist.png", entry["color"][::-1], entry["artist"])
        for number, title in enumerate(entry["tracks"], start=1):
            tags = {
                "ARTIST": entry["artist"],
                "ALBUMARTIST": entry["artist"],
                "ALBUM": entry["album"],
                "TITLE": title,
                "TRACKNUMBER": str(number),
                "DATE": entry["date"],
            }
            (album_dir / f"{number:02d} - {title}.flac").write_bytes(
                flac_bytes(frequency, tags)
            )
            frequency *= 1.122462  # whole-tone steps, all below Nyquist
            expected["tracks"] += 1
        expected["artists"].add(entry["artist"])
        expected["albums"].append(entry["album"])
    expected["artists"] = sorted(expected["artists"])
    return expected


def free_port():
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


class SeededServer:
    """Owns one server process, its temp HOME and its fixture library."""

    def __init__(self, executable, root, port=None, timeout=60, youtube_sign_in=None):
        self.executable = Path(executable).absolute()
        self.root = Path(root).absolute()
        self.port = port or free_port()
        self.timeout = timeout
        self.youtube_sign_in = youtube_sign_in
        self.process = None
        self.youtube = None
        self.url = f"http://127.0.0.1:{self.port}"

    def environment(self):
        home = self.root / "home"
        env = {
            key: os.environ[key]
            for key in ("PATH", "LD_LIBRARY_PATH", "LANG")
            if key in os.environ
        }
        # The stand-in yt-dlp comes first on the PATH; it extracts the
        # stand-in YouTube's stream
        fake_bin = fake_youtube.write_fake_ytdlp(
            self.root / "bin",
            media_url=self.youtube.media_url if self.youtube is not None else None,
        ).parent
        env["PATH"] = os.pathsep.join(
            part for part in (str(fake_bin), env.get("PATH")) if part
        )
        if self.youtube is not None:
            env["YOUTUBE_INNERTUBE_URL"] = self.youtube.innertube_url
            env["YOUTUBE_OAUTH_URL"] = self.youtube.oauth_url
            env["YOUTUBE_THUMBNAIL_URL"] = self.youtube.thumbnail_url
        env.update(
            HOME=str(home),
            XDG_CONFIG_HOME=str(home / "config"),
            XDG_DATA_HOME=str(home / "data"),
            XDG_STATE_HOME=str(home / "state"),
            XDG_CACHE_HOME=str(home / "cache"),
            MOOSICBOX_STATE_DIR=str(home / "state"),
            MOOSICBOX_LOG_DIR=str(self.root / "logs"),
            BIND_ADDR="127.0.0.1",
            PORT=str(self.port),
            ACTIX_WORKERS="2",
            MAX_THREADS="16",
            RUST_LOG=os.environ.get("SEEDED_SERVER_RUST_LOG", "info"),
            TZ="UTC",
        )
        for name in ("config", "data", "state", "cache"):
            (home / name).mkdir(parents=True, exist_ok=True)
        fake_youtube.write_fake_browsers(home)
        (self.root / "logs").mkdir(parents=True, exist_ok=True)
        return env

    def request(
        self, method, path, query=None, timeout=10, body=None, token=None, json_body=None
    ):
        url = self.url + path
        if query:
            url += "?" + urllib.parse.urlencode(query)
        headers = {"moosicbox-profile": PROFILE}
        if token is not None:
            headers["Authorization"] = f"Bearer {token}"
        if json_body is not None:
            headers["Content-Type"] = "application/json"
            body = json.dumps(json_body).encode()
        request = urllib.request.Request(
            url, method=method, headers=headers, data=body
        )
        with urllib.request.urlopen(request, timeout=timeout) as response:
            body = response.read()
        return json.loads(body) if body.strip() else None

    def start(self):
        if not self.executable.is_file():
            raise FileNotFoundError(f"missing server executable {self.executable}")
        self.root.mkdir(parents=True, exist_ok=True)
        self.youtube = fake_youtube.FakeYoutube().start()
        log = (self.root / "server.log").open("ab")
        self.process = subprocess.Popen(
            [str(self.executable), str(self.port)],
            cwd=self.root,
            env=self.environment(),
            stdout=log,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )
        log.close()
        deadline = time.monotonic() + self.timeout
        last = None
        while time.monotonic() < deadline:
            if self.process.poll() is not None:
                raise RuntimeError(
                    f"moosicbox-server exited ({self.process.returncode}); see {self.root / 'server.log'}"
                )
            try:
                self.request("GET", "/config/profiles", timeout=2)
                break
            except OSError as error:  # URLError, HTTPError and timeouts too
                # A new server is up, but only lets signed-in devices in
                if isinstance(error, urllib.error.HTTPError) and error.code == 401:
                    if (self.root / "library.json").is_file():
                        raise RuntimeError("the seeded server requires sign-in")
                    break
                last = error
                time.sleep(0.2)
        else:
            raise TimeoutError(
                f"moosicbox-server did not become ready (last: {last}); "
                f"see {self.root / 'server.log'}"
            )
        if self.youtube_sign_in is not None:
            self.sign_in_to_youtube(self.youtube_sign_in)
        return self

    def let_everyone_in(self):
        """Turns off "Require sign-in", as the server's owner would: signed in
        with a link from the server's own command, and signed out afterwards."""
        link = subprocess.run(
            [str(self.executable), "sign-in-link", str(self.port)],
            cwd=self.root,
            env=self.environment(),
            capture_output=True,
            text=True,
            timeout=self.timeout,
        )
        if link.returncode:
            raise RuntimeError(f"sign-in-link failed: {link.stderr.strip()}")
        token = urllib.parse.parse_qs(
            urllib.parse.urlsplit(link.stdout.split()[-1]).query
        )["magicToken"][0]
        device = self.request(
            "GET", "/auth/magic-token", {"magicToken": token, "name": "Seeding"}
        )
        token = device["access_token"]
        settings = self.request(
            "POST", "/auth/settings", token=token, json_body={"requireSignIn": False}
        )
        if settings["requireSignIn"]:
            raise RuntimeError("the server still requires sign-in")
        self.request("DELETE", f"/auth/devices/{device['device_id']}", token=token)

    def sign_in_to_youtube(self, sign_in):
        """Signs the seeded profile in to YouTube as `sign_in` says:
        `revoked-cookies` uploads a cookies.txt YouTube's account menu
        answers signed out, so the sign-in needs a reconnect."""
        if sign_in != "revoked-cookies":
            raise ValueError(f"unknown YouTube sign-in {sign_in!r}")
        deadline = time.monotonic() + self.timeout
        while True:
            try:
                auth = self.request(
                    "POST",
                    "/youtube/auth/cookies",
                    timeout=self.timeout,
                    body=fake_youtube.cookie_jar("revoked").encode(),
                )
                break
            except urllib.error.HTTPError as error:
                # The profile's YouTube provider is set up asynchronously
                if time.monotonic() > deadline:
                    raise RuntimeError(
                        f"YouTube sign-in failed: {error.read()!r}"
                    ) from error
                time.sleep(0.25)
        if auth["health"]["state"] != "NEEDS_RECONNECT":
            raise RuntimeError(f"the revoked sign-in still works: {auth}")

    def seed(self, library_root=None):
        """Create the profile and scan the generated library with the real scanner.

        Albums are scanned one at a time in `LIBRARY` order: one scan of the
        whole tree assigns database IDs in a nondeterministic order, and the
        scenario plans name albums and artists by ID.
        """
        library_root = Path(library_root or self.root / "library").resolve()
        expected = generate_library(library_root)
        self.let_everyone_in()
        # Creating a profile migrates its databases, which can take a while
        self.request(
            "POST", "/config/profiles", {"name": PROFILE}, timeout=self.timeout
        )
        for entry in LIBRARY:
            self.scan(library_root / entry["artist"] / entry["album"])
        albums = {album["title"]: album["albumId"] for album in self.albums()}
        artists = {
            artist["title"]: artist["artistId"]
            for artist in self.request("GET", "/menu/artists")
        }
        expected["album_ids"] = albums
        expected["artist_ids"] = artists
        if albums != EXPECTED_ALBUM_IDS or artists != EXPECTED_ARTIST_IDS:
            raise RuntimeError(f"unexpected seeded IDs: {albums} {artists}")
        (self.root / "library.json").write_text(json.dumps(expected, indent=2) + "\n")
        return expected

    def scan(self, path):
        deadline = time.monotonic() + self.timeout
        while True:
            try:
                self.request(
                    "POST",
                    "/scan/run-scan-path",
                    {"path": str(path)},
                    timeout=self.timeout,
                )
                return
            except urllib.error.HTTPError as error:
                # The profile's library database is created asynchronously.
                if time.monotonic() > deadline:
                    raise RuntimeError(f"scan failed: {error.read()!r}") from error
                time.sleep(0.25)

    def albums(self):
        page = self.request("GET", "/menu/albums", {"offset": 0, "limit": 100})
        return page["items"] if isinstance(page, dict) else page

    def stop(self):
        if self.youtube is not None:
            self.youtube.stop()
            self.youtube = None
        if self.process is None:
            return
        try:
            os.killpg(self.process.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        try:
            self.process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            os.killpg(self.process.pid, signal.SIGKILL)
            self.process.wait(timeout=5)
        self.process = None

    def __enter__(self):
        return self.start()

    def __exit__(self, *_):
        self.stop()


def seeded_template(executable, root):
    """Seed once into `root`; returns the library description."""
    with SeededServer(executable, root) as server:
        return server.seed()


def clone(template, destination):
    """Copy a seeded server root so each scenario gets its own databases."""
    shutil.copytree(template, destination, symlinks=True)
    for log in (destination / "logs").glob("*"):
        log.unlink()
    return destination


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--server", required=True, type=Path)
    parser.add_argument("--root", required=True, type=Path)
    parser.add_argument("--port", type=int)
    options = parser.parse_args()
    server = SeededServer(options.server, options.root, options.port).start()
    try:
        library = server.seed()
        print(json.dumps({"url": server.url, **library}, indent=2), flush=True)
        while True:
            time.sleep(1)
    except KeyboardInterrupt:
        pass
    finally:
        server.stop()


if __name__ == "__main__":

    def interrupted(signum, _frame):
        raise KeyboardInterrupt(f"received signal {signum}")

    signal.signal(signal.SIGTERM, interrupted)
    try:
        main()
    except Exception as error:  # noqa: BLE001 - CLI reports any failure
        print(f"seeded-server: {error}", file=sys.stderr)
        sys.exit(1)
