"""Fail-closed qualification inputs and acceptance; no downloads or fixture writes."""

import hashlib
import json
import math
from pathlib import Path
import wave

MANIFEST = (
    Path(__file__).resolve().parents[1] / "fixtures" / "qualification_inputs.json"
)


def sha256(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def verify_inputs(directory):
    """Verify the reviewed WAV bytes before any codec process is launched."""
    manifest = json.loads(MANIFEST.read_text(encoding="utf-8"))
    if manifest["schema"] != "moosicbox.opus.qualification-inputs.v1":
        raise ValueError("unsupported qualification input schema")
    result = {}
    for label, entry in manifest["media"].items():
        path = Path(directory) / entry["file"]
        if path.stat().st_size != entry["bytes"] or sha256(path) != entry["sha256"]:
            raise ValueError(f"unreviewed media bytes: {label}")
        with wave.open(str(path), "rb") as wav:
            if (
                wav.getframerate(),
                wav.getnchannels(),
                wav.getsampwidth(),
                wav.getcomptype(),
            ) != (entry["rate"], entry["channels"], 2, "NONE"):
                raise ValueError(f"unexpected WAV format: {label}")
        result[label] = path.resolve(strict=True)
    return manifest, result


def verify_reference(manifest, expected):
    """Validate portable reference policy, not a machine-specific binary hash."""
    if (
        manifest.get("schema") != expected["reference_schema"]
        or manifest.get("revision") != expected["reference_revision"]
        or manifest.get("tracked_clean") is not True
        or manifest.get("fixed_point") is not True
        or any(
            manifest.get(key) is not False
            for key in ("float_api", "intrinsics", "qext", "res24")
        )
    ):
        raise ValueError(
            "reference does not satisfy reviewed portable fixed-point policy"
        )


def verify_build_receipt(path, source_hash, native_hash, reference_hash):
    """Bind an explicitly retained coherent build observation to tested images.

    This is local evidence supplied by the build owner, not signed attestation.
    Before/after source identities must be captured around the actual build.
    """
    receipt = json.loads(Path(path).read_text(encoding="utf-8"))
    expected = {
        "schema": "moosicbox.opus.qualification-build.v1",
        "source_before_sha256": source_hash,
        "source_after_sha256": source_hash,
        "native_sha256": native_hash,
        "reference_sha256": reference_hash,
    }
    if any(receipt.get(key) != value for key, value in expected.items()):
        raise ValueError(
            "build receipt does not match current source and executable identities"
        )
    if not receipt.get("command") or not receipt.get("profile"):
        raise ValueError("build receipt requires exact command and profile")
    return receipt


ABSOLUTE_SNR_DB = 3
# Before libopus-compatible acceptance, explicit CELT/Hybrid and Auto requests
# below this total bitrate were rejected at construction. Those newly accepted
# low-rate requests use the explicit C-relative gate below; nothing else does.
PREVIOUS_NON_SILK_FLOOR_BPS = 32000
C_RELATIVE_POLICY = (
    "per channel: native SNR > 3 dB, or native SNR >= pinned C SNR for the same "
    "input and requested configuration when C is also below the absolute bar"
)


def c_relative_scope(mode, bitrate):
    """Newly supported low-rate Auto/Hybrid/CELT requests (not SILK, not others)."""
    return mode in (0, 1001, 1002) and bitrate < PREVIOUS_NON_SILK_FLOOR_BPS


def c_relative_gate(native_snr_db, reference_snr_db, threshold=ABSOLUTE_SNR_DB):
    """Auditable per-channel gate recording both native and pinned C numbers.

    A channel passes on the unchanged absolute bar, or, only when it misses that
    bar, when native is at least as good as the pinned C encoder on the same
    input/configuration. Missing, mismatched or nonfinite numbers fail.
    """
    channels = []
    if not native_snr_db or len(native_snr_db) != len(reference_snr_db):
        return dict(policy=C_RELATIVE_POLICY, threshold_db=threshold, channels=channels,
                    passed=False, error="missing or mismatched per-channel SNR")
    for index, (native, reference) in enumerate(zip(native_snr_db, reference_snr_db)):
        if not all(isinstance(value, (int, float)) and not isinstance(value, bool)
                   and math.isfinite(value) for value in (native, reference)):
            basis, passed = "nonfinite", False
        elif native > threshold:
            basis, passed = "absolute", True
        elif native >= reference:
            basis, passed = "not_worse_than_pinned_c", True
        else:
            basis, passed = "below_absolute_and_pinned_c", False
        channels.append(dict(channel=index, native_snr_db=native,
                             reference_snr_db=reference, basis=basis, passed=passed))
    return dict(policy=C_RELATIVE_POLICY, threshold_db=threshold, channels=channels,
                passed=all(row["passed"] for row in channels))


HYBRID_REGIONS = ("0..2", "2..4", "4..6", "6..12", "12..14", "16..18", "18..24", "24..26", "26..32")
HYBRID_REGION_POLICY = (
    "per public hybrid region: native SNR > 3 dB or zero error (digitally silent "
    "regions: RMS error <= 1 LSB); where the pinned C encoder, on the same input and per-frame "
    "requests decoded by pinned C at its declared delay, misses that bar, native "
    "passes when it is not worse than C (SNR >= C, or RMS error <= C)"
)


def hybrid_region_gate(metric, native, reference):
    """Recompute one public hybrid region verdict from its two printed numbers.

    Mirrors the Rust public_region_verdict exactly: the absolute bar applies
    unchanged wherever pinned C meets it; zero error on a region with signal
    (SNR = +inf) passes that bar (approved); NaN never passes.
    """
    if metric not in ("snr_db", "rms_lsb"):
        raise ValueError(f"unknown hybrid region metric: {metric}")
    silent = metric == "rms_lsb"

    def absolute(value):
        if silent:
            return value <= 1.0
        return value == math.inf or (math.isfinite(value) and value > ABSOLUTE_SNR_DB)

    reference_absolute = absolute(reference)
    if absolute(native):
        basis, passed = "absolute", True
    elif reference_absolute or math.isnan(reference) or math.isnan(native):
        basis, passed = "below_absolute", False
    elif (native <= reference) if silent else (native >= reference):
        basis, passed = "not_worse_than_pinned_c", True
    else:
        basis, passed = "below_absolute_and_pinned_c", False
    return dict(metric=metric, native=native, reference=reference,
                reference_absolute=reference_absolute, basis=basis, passed=passed)


def quality_status(snr_db, maximum_parity_error, gate=None):
    if not math.isfinite(snr_db) or not math.isfinite(maximum_parity_error):
        return "nonfinite_quality_metric"
    if maximum_parity_error > 2:
        return "native_reference_error_above_2lsb"
    if gate is not None:
        # C-relative scope only; the absolute rule still applies everywhere else.
        return "pass" if gate.get("passed") is True else "waveform_snr_below_absolute_and_pinned_c"
    if snr_db <= ABSOLUTE_SNR_DB:
        return "waveform_snr_not_above_3db"
    return "pass"


def accepted(failures, media_missing, artifact_stable, source_changed, build_verified):
    return (
        failures == 0
        and not media_missing
        and artifact_stable
        and not source_changed
        and build_verified
    )
