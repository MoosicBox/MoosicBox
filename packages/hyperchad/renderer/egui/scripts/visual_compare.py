"""Reference-screenshot comparison and the baseline environment manifest.

A capture matches its baseline when the dimensions are equal and at most
`pixel_budget` pixels differ by more than `channel_tolerance` in any RGBA
channel. Differing pixels are painted magenta in `diff.png`; the rest of the
image is the baseline dimmed to 25%, so the change is visible in context.
"""

import hashlib
import json
import math
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess

# The suite runs on pinned software rendering, so captures are normally
# bit-identical. The defaults absorb rare anti-aliasing noise only.
DEFAULT_CHANNEL_TOLERANCE = 2
DEFAULT_PIXEL_BUDGET = 0.0005  # fraction of the image's pixels


def sha256(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def budget_pixels(budget, width, height):
    """`budget` is a fraction (< 1) of the image or an absolute pixel count."""
    if budget < 1:
        return int(budget * width * height)
    return int(budget)


def compare(actual, baseline, output, channel_tolerance, pixel_budget, ignore=()):
    """Compare two PNGs; write evidence under `output`; return a result dict.

    Pixels inside the `ignore` rectangles (`[x, y, width, height]`, physical
    pixels) never count as differing."""
    from PIL import Image, ImageChops, ImageDraw

    output = Path(output)
    output.mkdir(parents=True, exist_ok=True)
    result = {
        "actual": str(actual),
        "baseline": str(baseline),
        "channel_tolerance": channel_tolerance,
    }
    if not Path(baseline).is_file():
        result.update(status="missing-baseline")
        return result
    with Image.open(actual) as a, Image.open(baseline) as b:
        a = a.convert("RGBA")
        b = b.convert("RGBA")
        allowed = budget_pixels(pixel_budget, b.width, b.height)
        result.update(
            actual_size=list(a.size), baseline_size=list(b.size), pixel_budget=allowed
        )
        if a.size != b.size:
            result.update(status="mismatch", reason="dimensions differ")
            return result
        difference = ImageChops.difference(a, b)
        # Per-pixel maximum over the four channels, thresholded at the tolerance.
        channels = difference.split()
        maximum = channels[0]
        for channel in channels[1:]:
            maximum = ImageChops.lighter(maximum, channel)
        mask = maximum.point(lambda v: 255 if v > channel_tolerance else 0, "L")
        if ignore:
            draw = ImageDraw.Draw(mask)
            for x, y, width, height in ignore:
                draw.rectangle(
                    (
                        math.floor(x),
                        math.floor(y),
                        math.ceil(x + width) - 1,
                        math.ceil(y + height) - 1,
                    ),
                    fill=0,
                )
            result["ignored"] = [list(rect) for rect in ignore]
        differing = mask.histogram()[255]
        result.update(
            differing_pixels=differing,
            max_channel_delta=maximum.getextrema()[1],
            bbox=list(mask.getbbox()) if differing else None,
        )
        if differing:
            dimmed = b.convert("RGB").point(lambda v: v // 4)
            magenta = Image.new("RGB", b.size, (255, 0, 255))
            Image.composite(magenta, dimmed, mask).save(output / "diff.png")
            shutil.copyfile(baseline, output / "expected.png")
            shutil.copyfile(actual, output / "actual.png")
        result["status"] = "match" if differing <= allowed else "mismatch"
        if result["status"] == "mismatch":
            result["reason"] = f"{differing} pixels differ (budget {allowed})"
    return result


def cargo_lock_version(repository, name):
    text = (Path(repository) / "Cargo.lock").read_text()
    match = re.search(
        rf'\[\[package\]\]\nname = "{re.escape(name)}"\nversion = "([^"]+)"', text
    )
    return match.group(1) if match else None


def glx_renderer(graphics_txt):
    """The renderer/version lines from a launcher `graphics.txt`."""
    lines = Path(graphics_txt).read_text().splitlines() if graphics_txt else []
    wanted = ("OpenGL renderer string", "OpenGL core profile version string")
    return {
        line.split(":", 1)[0].strip(): line.split(":", 1)[1].strip()
        for line in lines
        if line.split(":", 1)[0].strip() in wanted
    }


def environment(repository, graphics_txt=None):
    """What a baseline depends on; differences explain pixel changes."""
    try:
        rustc = subprocess.run(
            ["rustc", "--version"], capture_output=True, text=True, timeout=10
        ).stdout.strip()
    except (OSError, subprocess.SubprocessError):
        rustc = None
    return {
        "mesa": os.environ.get("HYPERCHAD_EGUI_VISUAL_MESA"),
        "gl": glx_renderer(graphics_txt),
        "fonts": os.environ.get("HYPERCHAD_EGUI_VISUAL_FONTS"),
        "egui": cargo_lock_version(repository, "egui"),
        "eframe": cargo_lock_version(repository, "eframe"),
        "wgpu": cargo_lock_version(repository, "wgpu"),
        "rustc": rustc,
        "machine": platform.machine(),
    }


def environment_differences(recorded, current):
    """Keys whose values differ; scale is per scenario and compared separately."""
    return sorted(
        key
        for key in set(recorded) | set(current)
        if recorded.get(key) != current.get(key) and key != "rustc"
    )


def load_manifest(path):
    path = Path(path)
    if not path.is_file():
        return {"environment": {}, "scenarios": {}}
    return json.loads(path.read_text())


def write_manifest(path, manifest):
    Path(path).write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n")
