"""Turns raw `yt-dlp -J` captures into the fixtures in `ytdlp/` (run by capture.sh).

usage: python3 -I ytdlp_fixtures.py <raw dir> <out dir>

The raw dir holds `<case>.json` (stdout), `<case>.stderr`, and `<case>.exit` for each
case. A case that exited 0 becomes `<case>.json`; any other becomes `<case>.stderr`.
`cases.json` indexes them for the provider's fake `YtDlpRunner`; cases missing from the
raw dir keep their existing entry and files.

* The capturing machine's public IP (the `ip=` parameter of every googlevideo URL)
  becomes 203.0.113.7 (TEST-NET-3).
* `automatic_captions` (hundreds of machine-translated caption tracks, ~0.5 MB per
  video) is emptied; `subtitles` is kept.
* `bot_check.stderr` can't be captured on demand: it is built from the captured
  `age_restricted.stderr` with YouTube's bot-check reason (see README.md).
"""

import json
import os
import re
import sys
import urllib.request

NOTES = {
    "normal": "VOD with audio-only 139/140/249/250/251, video-only DASH, and muxed 18",
    "short": "19 s VOD",
    "age_restricted_embeddable": "age_limit 18 and availability needs_auth, but anonymous extraction succeeds through the embedded client",
    "audio_only_hls": "itags 233/234 are HLS audio with acodec null; the source of media/sine_sweep_*",
    "smpte_bars": "no itag 251, only 139/140; the source of media/smpte_bars_140.m4a",
    "live": "24/7 live stream: HLS (m3u8_native) formats only, is_live true, no duration",
    "age_restricted": "age-gated and not embeddable: needs cookies",
    "upcoming": "scheduled live stream (premieres report the same way)",
    "members_only": "members-only video",
    "region_locked": "available in JP only; captured from the US",
    "removed": "removed for a Terms of Service violation",
    "not_found": "an id that doesn't exist",
}


def public_ip():
    if os.environ.get("CAPTURE_IP"):
        return os.environ["CAPTURE_IP"]
    with urllib.request.urlopen("https://api.ipify.org", timeout=10) as response:
        return response.read().decode().strip()


def main(raw, out):
    ip = public_ip()

    def scrub(text):
        return text.replace(ip, "203.0.113.7")

    os.makedirs(out, exist_ok=True)
    manifest_path = os.path.join(out, "cases.json")
    manifest = json.load(open(manifest_path)) if os.path.exists(manifest_path) else {}

    for name, note in NOTES.items():
        stem = os.path.join(raw, name)
        if not os.path.exists(stem + ".exit"):
            continue
        for old in (f"{name}.json", f"{name}.stderr"):
            if os.path.exists(os.path.join(out, old)):
                os.remove(os.path.join(out, old))
        code = int(open(stem + ".exit").read().strip())
        entry = {"note": note, "exit_code": code, "captured": True}
        if code == 0:
            data = json.load(open(stem + ".json"))
            if data.get("automatic_captions"):
                data["automatic_captions"] = {}
            text = scrub(json.dumps(data, ensure_ascii=False, separators=(",", ":")))
            assert ip not in text
            open(os.path.join(out, f"{name}.json"), "w").write(text + "\n")
            entry = {"video_id": data["id"], **entry, "stdout": f"{name}.json"}
        else:
            stderr = scrub(open(stem + ".stderr").read())
            video_id = re.search(r"\[youtube\] ([\w-]{11}):", stderr).group(1)
            open(os.path.join(out, f"{name}.stderr"), "w").write(stderr)
            entry = {"video_id": video_id, **entry, "stderr": f"{name}.stderr"}
        manifest[name] = entry

    age = open(os.path.join(out, "age_restricted.stderr")).read()
    bot = re.sub(
        r"\[youtube\] [\w-]{11}: Sign in to confirm your age\.[^.]*\.",
        "[youtube] SkVqJ1SGeL0: Sign in to confirm you’re not a bot.",
        age,
    )
    assert "not a bot" in bot, age
    open(os.path.join(out, "bot_check.stderr"), "w").write(bot)
    manifest["bot_check"] = {
        "video_id": "SkVqJ1SGeL0",
        "note": "YouTube's bot check; synthesized from age_restricted.stderr, see README.md",
        "exit_code": 1,
        "captured": False,
        "stderr": "bot_check.stderr",
    }

    with open(manifest_path, "w") as file:
        json.dump(manifest, file, indent=2, ensure_ascii=False)
        file.write("\n")


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
