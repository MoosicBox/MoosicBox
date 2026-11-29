"""Silence matrix coverage tests use fake codec processes, not acceptance evidence."""

import unittest
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import PurePosixPath, PureWindowsPath
from unittest.mock import patch

import qualification_matrix as matrix


class SourceIdentityTests(unittest.TestCase):
    def test_paths_use_same_case_sensitive_order_and_bytes_on_all_hosts(self):
        for root in (PurePosixPath('/repo'), PureWindowsPath('C:/repo')):
            keys = sorted(matrix._source_key(root / name, root)
                          for name in ('pkg/src/A.rs', 'pkg/Cargo.toml', 'pkg/a.rs'))
            self.assertEqual(['/'.join(key) for key in keys],
                             ['pkg/Cargo.toml', 'pkg/a.rs', 'pkg/src/A.rs'])


class Codec:
    peak = 0
    wrong_duration = False

    def __init__(self, unused):
        self.mode = 1002
        self.channels = 1

    def __enter__(self):
        return self

    def __exit__(self, *unused):
        return False

    def request(self, operation, **fields):
        if operation in ("encoder", "decoder"):
            self.channels = fields["channels"]
            return {"ok": True}
        if operation == "configure":
            for control, value in fields["controls"]:
                if control == 11002:
                    self.mode = value
            return {"ok": True}
        if operation == "create":
            return {"constructed": True}
        if operation == "encode":
            return {"packet": [self.mode]}
        if operation == "decode":
            size = fields["frame_size"]
            return dict(
                samples=size - int(self.wrong_duration),
                pcm=[self.peak] * (size * self.channels),
            )
        raise AssertionError(operation)


class SilenceMatrixTests(unittest.TestCase):
    def collect(self):
        with patch.object(matrix, "Native", Codec), patch.object(
            matrix, "Oracle", Codec
        ), patch.object(matrix, "packet_mode", side_effect=lambda packet: packet[0]):
            return matrix.silence_matrix("unused", "unused")

    def tearDown(self):
        Codec.peak = 0
        Codec.wrong_duration = False

    def test_all_auto_and_explicit_silence_cases_run(self):
        rows = self.collect()
        self.assertEqual(len(rows), 36)
        self.assertTrue(all(row["status"] == "pass" for row in rows))
        self.assertEqual({row["mode"] for row in rows}, {0, 1000, 1001, 1002})
        self.assertEqual({row["channels"] for row in rows}, {1, 2})
        self.assertTrue(all(row["frames"] == 12 for row in rows))

    def test_one_lsb_passes_two_lsb_silence_fails(self):
        Codec.peak = 1
        self.assertTrue(all(row["status"] == "pass" for row in self.collect()))
        Codec.peak = 2
        self.assertTrue(
            all(row["status"] == "silence_above_1lsb" for row in self.collect())
        )

    def test_duration_mismatch_is_failure_not_skipped(self):
        Codec.wrong_duration = True
        self.assertTrue(all(row["status"] == "codec_failure" for row in self.collect()))


class FakeEncoder:
    """In-process codec: a packet carries mode and gain-scaled PCM, decode returns it."""

    gain = {"native": 0.2, "reference": 0.1}
    modes = {"native": None, "reference": None}
    reject = None

    def __init__(self, role):
        self.role = role
        self.mode = 0
        self.channels = 1

    def __enter__(self):
        return self

    def __exit__(self, *unused):
        return False

    def request(self, operation, **fields):
        if operation in ("encoder", "decoder"):
            self.channels = fields["channels"]
            return {"ok": True}
        if operation == "configure":
            for control, value in fields["controls"]:
                if control == 11002:
                    self.mode = value
            return {"ok": True}
        if operation == "create":
            if FakeEncoder.reject:
                return {"constructed": False, "unsupported": FakeEncoder.reject}
            return {"constructed": True}
        if operation == "lookahead":
            return {"samples": 0}
        if operation == "encode":
            mode = FakeEncoder.modes[self.role] or self.mode or 1000
            scale = FakeEncoder.gain[self.role]
            return {"packet": [mode] + [round(x * scale) for x in fields["pcm"]]}
        if operation == "decode":
            pcm = fields["packet"][1:]
            return dict(samples=len(pcm) // self.channels, pcm=pcm)
        raise AssertionError(operation)


class QualityGateTests(unittest.TestCase):
    """Strict core media: exact requested cells, explicit C-relative low-rate gate."""

    def setUp(self):
        import os
        import wave

        handle, path = tempfile.mkstemp(suffix=".wav")
        os.close(handle)
        self.addCleanup(os.unlink, path)
        with wave.open(path, "wb") as wav:
            wav.setnchannels(1)
            wav.setsampwidth(2)
            wav.setframerate(8000)
            samples = [((i * 37) % 200 - 100) * 50 for i in range(4000)]
            wav.writeframes(b"".join(x.to_bytes(2, "little", signed=True) for x in samples))
        self.path = path
        self.addCleanup(setattr, FakeEncoder, "gain", dict(FakeEncoder.gain))
        self.addCleanup(setattr, FakeEncoder, "modes", dict(FakeEncoder.modes))
        self.addCleanup(setattr, FakeEncoder, "reject", None)

    def collect(self):
        with patch.object(matrix, "Native", lambda unused: FakeEncoder("native")), \
                patch.object(matrix, "Oracle", lambda unused: FakeEncoder("reference")), \
                patch.object(matrix, "packet_mode", side_effect=lambda packet: packet[0]), \
                patch.object(matrix, "reference_lookahead", return_value=0):
            report = matrix.quality("native", "reference", self.path, "speech")
        return {(row["mode"], row["bitrate"]): row for row in report["metrics"]}

    def test_requested_cells_are_never_substituted(self):
        rows = self.collect()
        self.assertEqual(sorted(rows), sorted(matrix.media_cells(8000, 1)))
        self.assertEqual(len(rows), 15)
        self.assertTrue(all(row["interface"] == "public_constructor" for row in rows.values()))
        scoped = {key for key, row in rows.items() if row["quality_gate"] == "c_relative"}
        self.assertEqual(scoped, {(0, 16000), (1002, 16000)})

    def test_c_relative_passes_only_when_native_not_worse_than_pinned_c(self):
        # Native ~1.9 dB, pinned C ~0.9 dB: libopus itself misses the 3-dB bar.
        rows = self.collect()
        for key in ((0, 16000), (1002, 16000)):
            row = rows[key]
            self.assertEqual(row["status"], "pass", key)
            channel, = row["c_relative"]["channels"]
            self.assertEqual(channel["basis"], "not_worse_than_pinned_c")
            self.assertAlmostEqual(channel["native_snr_db"], 1.938, places=2)
            self.assertAlmostEqual(channel["reference_snr_db"], 0.915, places=2)
            self.assertEqual(row["reference_channel_snr_db"], [channel["reference_snr_db"]])
        # Every other absolute gate is unchanged: the same 1.9 dB fails there.
        for key, row in rows.items():
            if row["quality_gate"] != "c_relative":
                self.assertEqual(row["status"], "waveform_snr_not_above_3db", key)
                self.assertNotIn("c_relative", row)
        FakeEncoder.gain = {"native": 0.2, "reference": 0.3}
        rows = self.collect()
        for key in ((0, 16000), (1002, 16000)):
            self.assertEqual(rows[key]["status"],
                             "waveform_snr_below_absolute_and_pinned_c", key)
            self.assertEqual(rows[key]["c_relative"]["channels"][0]["basis"],
                             "below_absolute_and_pinned_c")

    def test_absolute_bar_still_passes_c_relative_cells(self):
        FakeEncoder.gain = {"native": 0.6, "reference": 0.9}
        rows = self.collect()
        self.assertTrue(all(row["status"] == "pass" for row in rows.values()))
        self.assertEqual(rows[(1002, 16000)]["c_relative"]["channels"][0]["basis"], "absolute")

    def test_constructor_rejection_is_a_failure_not_a_substitution(self):
        FakeEncoder.gain = {"native": 0.6, "reference": 0.9}
        FakeEncoder.reject = "adaptive encoding requires 24/48 kHz, 10/20 ms"
        rows = self.collect()
        self.assertEqual(len(rows), 15)
        for row in rows.values():
            self.assertEqual(row["status"], "constructor_rejected")
            self.assertFalse(row["constructed"])
            self.assertIn("adaptive encoding requires", row["error"])
        # Pinned C numbers stay on record for the rejected low-rate requests.
        self.assertAlmostEqual(rows[(1002, 16000)]["reference_channel_snr_db"][0], 20.0, places=1)
        with patch.object(matrix, "Native", lambda unused: FakeEncoder("native")), \
                patch.object(matrix, "Oracle", lambda unused: FakeEncoder("reference")), \
                patch.object(matrix, "packet_mode", side_effect=lambda packet: packet[0]):
            silence = matrix.silence_matrix("native", "reference")
        self.assertEqual(len(silence), 36)
        self.assertTrue(all(row["status"] == "constructor_rejected" for row in silence))

    def test_low_rate_mode_follows_pinned_c_never_arbitrary(self):
        FakeEncoder.gain = {"native": 0.6, "reference": 0.9}
        FakeEncoder.modes = {"native": 1000, "reference": 1000}
        rows = self.collect()
        self.assertEqual(rows[(1002, 16000)]["status"], "pass")
        self.assertEqual(rows[(1002, 16000)]["allowed_modes"], [1000, 1002])
        # Outside the low-rate scope, an explicit mode must be honoured exactly.
        self.assertEqual(rows[(1002, 64000)]["status"], "codec_failure")
        FakeEncoder.modes = {"native": 1000, "reference": 1002}
        rows = self.collect()
        self.assertEqual(rows[(1002, 16000)]["status"], "codec_failure")
        self.assertIn("differs from requested mode", rows[(1002, 16000)]["error"])


class NativeTransportTests(unittest.TestCase):
    def client(self, program):
        # Exercise actual cross-platform Python pipes, without Rust/C or selectors.
        client = matrix.Native.__new__(matrix.Native)
        client.errors = tempfile.TemporaryFile()
        client.process = subprocess.Popen(
            [sys.executable, "-u", "-c", program],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=client.errors,
        )
        client.REQUEST_TIMEOUT = 0.3
        self.addCleanup(client.__exit__, None, None, None)
        return client

    def assert_stopped(self, client):
        self.assertIsNotNone(client.process.poll())
        self.assertFalse(
            any(
                thread.name == "opus-native-exchange" and thread.is_alive()
                for thread in threading.enumerate()
            )
        )
        with self.assertRaises(RuntimeError):
            client.request("again")

    def test_persistent_roundtrips_without_selectors(self):
        client = self.client(
            "import sys,json\nfor line in sys.stdin:\n print(json.dumps({'ok':json.loads(line)['op']}),flush=True)"
        )
        self.assertEqual(client.request("first"), {"ok": "first"})
        self.assertEqual(client.request("second"), {"ok": "second"})

    def test_timeout_bounds_partial_line_and_reaps_child(self):
        client = self.client(
            "import sys,time; sys.stdin.readline(); sys.stdout.write('{'); sys.stdout.flush(); time.sleep(30)"
        )
        started = time.monotonic()
        with self.assertRaises(TimeoutError):
            client.request("partial")
        self.assertLess(time.monotonic() - started, 5)
        self.assert_stopped(client)

    def test_timeout_bounds_blocked_stdin_write(self):
        client = self.client("import time; time.sleep(30)")
        with self.assertRaises(TimeoutError):
            client.request("large", payload="x" * 900000)
        self.assert_stopped(client)

    def test_eof_truncation_invalid_json_and_oversize_fail_closed(self):
        programs = (
            "import sys; sys.stdin.readline()",
            "import sys; sys.stdin.readline(); sys.stdout.write('{}'); sys.stdout.flush()",
            "import sys; sys.stdin.readline(); print('not-json',flush=True)",
            "import sys; sys.stdin.readline(); sys.stdout.write('x'*1048577); sys.stdout.flush()",
        )
        for program in programs:
            with self.subTest(program=program):
                client = self.client(program)
                with self.assertRaises((RuntimeError, ValueError)):
                    client.request("bad")
                self.assert_stopped(client)

    def test_adapter_error_reason_is_retained(self):
        client = self.client(
            "import sys; sys.stdin.readline(); sys.stderr.write('Error: Unsupported(\"why\")'); sys.stderr.flush()"
        )
        with self.assertRaisesRegex(RuntimeError, r'native stderr: Error: Unsupported\("why"\)'):
            client.request("encode")
        self.assert_stopped(client)

    def test_oversize_request_rejected_before_exchange(self):
        client = self.client(
            "import sys,json\nfor line in sys.stdin:\n print('{}',flush=True)"
        )
        with self.assertRaises(ValueError):
            client.request("large", payload="x" * 1048576)
        self.assertEqual(client.request("still-usable"), {})


if __name__ == "__main__":
    unittest.main()
