"""Scrubs and trims a captured InnerTube response into a fixture (run by capture.sh).

usage: python3 -I scrub.py <in.json> <out.json> [--keep N]

The output is compact JSON, like the API serves it.

* Every visitorData value (and the `visitor_data` tracking param) becomes a fixed
  placeholder; the capturing machine's public IP becomes 203.0.113.7 (TEST-NET-3).
* Ad payloads (`adSlotRenderer`) are replaced by {"trimmed": true}; their wrappers
  (`searchPyvRenderer`, `adSlotRenderer`) stay so parsers see an unknown renderer.
* Lists of Shorts (`shortsLockupViewModel`) keep their first SHORTS_KEEP items.
* With --keep N, every item list longer than N keeps its first N items plus a trailing
  continuation item, if it has one. Only lists of item renderers (ITEMS) are cut.
"""
import json
import os
import sys
import urllib.request

VISITOR = "CgtGSVhUVVJFLVZJU0lUT1Io3LHUrgYyCgoCVVMSBBoAIGc%3D"


def public_ip():
    if os.environ.get("CAPTURE_IP"):
        return os.environ["CAPTURE_IP"]
    with urllib.request.urlopen("https://api.ipify.org", timeout=10) as response:
        ip = response.read().decode().strip()
    os.environ["CAPTURE_IP"] = ip
    return ip


IP = public_ip()
CONT = ("continuationItemRenderer", "continuationItemViewModel")
# Item renderers whose lists --keep truncates; tabs, sections, and the like are kept whole.
ITEMS = {
    "lockupViewModel", "richItemRenderer", "playlistVideoRenderer", "videoRenderer",
    "gridVideoRenderer", "gridPlaylistRenderer", "gridChannelRenderer", "channelRenderer",
    "compactVideoRenderer", "shortsLockupViewModel", "reelItemRenderer",
    "backstagePostThreadRenderer", "postRenderer", "tileRenderer",
} | set(CONT)
# Shorts shelves (search results' `gridShelfViewModel`s) always keep only their first few items.
SHORTS_KEEP = 4

def scrub_str(s):
    return s.replace(IP, "203.0.113.7")

def walk(v, keep):
    if isinstance(v, dict):
        out = {}
        for k, x in v.items():
            if k == "visitorData" and isinstance(x, str):
                out[k] = VISITOR
            elif k == "adSlotRenderer":
                out[k] = {"trimmed": True}
            else:
                out[k] = walk(x, keep)
        if out.get("key") == "visitor_data" and isinstance(out.get("value"), str):
            out["value"] = VISITOR
        return out
    if isinstance(v, list):
        items = [walk(x, keep) for x in v]
        if keep is not None and len(items) > keep + 1 and all(isinstance(x, dict) and len(x) == 1 and next(iter(x)) in ITEMS for x in items):
            tail = [x for x in items[keep:] if next(iter(x)) in CONT]
            items = items[:keep] + tail[-1:]
        if len(items) > SHORTS_KEEP and all(isinstance(x, dict) and list(x) == ["shortsLockupViewModel"] for x in items):
            items = items[:SHORTS_KEEP]
        return items
    if isinstance(v, str):
        return scrub_str(v)
    return v

args = sys.argv[1:]
keep = None
if "--keep" in args:
    i = args.index("--keep"); keep = int(args[i + 1]); del args[i:i + 2]
src, dst = args
data = json.load(open(src))
out = json.dumps(walk(data, keep), ensure_ascii=False, separators=(",", ":"))
assert IP not in out
open(dst, "w").write(out + "\n")
