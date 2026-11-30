"""Portable selection tests: no Cargo, codec executable, network or baseline writes."""

import argparse
from pathlib import Path, PurePosixPath, PureWindowsPath
import tempfile
import unittest
from unittest.mock import Mock, patch
import wave

import qualification_ci as ci
import qualification_inputs as ci_inputs


def hybrid_cell_output(cell, overrides=None):
    """The public hybrid test's per-region audit lines, as the Rust test prints them."""
    if ci.hybrid_negative_control(cell):
        return f"public negative-control cell=[{cell.replace(':', ', ')}] explicit-SWB rejection PASS\n"
    lines = []
    for region in ci_inputs.HYBRID_REGIONS:
        metric, native, reference = (overrides or {}).get(region, ("snr_db", 12.5, 13.25))
        gate = ci_inputs.hybrid_region_gate(metric, native, reference)
        lines.append(
            f"public hybrid C-RELATIVE cell=[{cell.replace(':', ', ')}] region={region} metric={metric} "
            f"native={native} reference={reference} reference_absolute={str(gate['reference_absolute']).lower()} "
            f"basis={gate['basis']} pass={str(gate['passed']).lower()}\n")
    return "".join(lines)


def compiled_listing():
    """Every name an exact filter may select, as the current build lists them."""
    names = [name for _, _, name in ci.acceptance_inventory()]
    names += [ci.SPEECH_TEST, ci.EXTENDED_TEST, *ci.PRODUCT_LIVE_TESTS]
    for family, count in ci.DECODER_FAMILIES.items():
        names += [f"{family}::case_{index}" for index in range(count)]
    return "".join(f"{name}: test\n" for name in dict.fromkeys(names))


def named_pass(execution):
    def run(argv, **kwargs):
        if "--list" in argv:
            return compiled_listing()
        name = argv[argv.index("--") - 1]
        return f"test {name} ... ok\n" + execution.run.return_value
    execution.run.side_effect = run


def executed(execution):
    return [call for call in execution.run.call_args_list if "--list" not in call.args[0]]


class SelectionTests(unittest.TestCase):
    def test_source_keys_are_portable_without_changing_case(self):
        for root in (PureWindowsPath('C:/work'), PurePosixPath('/work')):
            with self.subTest(root=root):
                self.assertEqual(ci.source_key(root / 'packages/Opus/File.rs', root),
                                 'packages/Opus/File.rs')
    def test_shards_cover_required_inventory_once(self):
        shards = [ci.selected_live_tests(shard) for shard in ci.LIVE_SHARDS]
        flat = [tuple(row) for shard in shards for row in shard]
        self.assertEqual(len(flat), len(set(flat)))
        required = {
            row
            for row in ci.acceptance_inventory()
            if row[2] not in (ci.PUBLIC_MEDIA_TEST, ci.LAYOUT_TEST, ci.HYBRID_TEST)
        }
        self.assertEqual(set(flat) | {("--lib", None, ci.SPEECH_TEST), ("--lib", None, ci.EXTENDED_TEST)}, required)
        pairs = [pair for shard in ci.FLOOR_SHARDS for pair in ci.floor_cases(shard)]
        self.assertEqual(len(pairs), 536)
        self.assertEqual(len(set(pairs)), 536)
        self.assertEqual(sum(name == ci.SPEECH_TEST for name, _ in pairs), 120)
        self.assertEqual(set(pairs), set(ci.floor_cases()))
        cases = [case for shard in ci.PUBLIC_SHARDS for case in ci.public_cases(shard)]
        self.assertEqual(len(cases), 192)
        self.assertEqual(len(set(cases)), 192)
        self.assertTrue(
            all(len(ci.public_cases(shard)) == 8 for shard in ci.PUBLIC_SHARDS)
        )
        self.assertLessEqual(max(map(len, shards)), 8)
        with self.assertRaises(ValueError):
            ci.selected_live_tests("live-99")

    def test_compare_requires_every_coherent_shard(self):
        import json

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for pid in ci.PLATFORMS:
                for mode, profiles, shards in (
                    ("native", ("debug", "release"), (None,)),
                    ("quality", ("release",), ci.QUALITY_SHARDS),
                ):
                    for profile in profiles:
                        for shard in shards:
                            dest = root / f"{pid}-{profile}-{mode}-{shard}"
                            dest.mkdir()
                            row = dict(
                                schema="moosicbox.opus.ci.v2",
                                platform=pid,
                                profile=profile,
                                mode=mode,
                                quality_shard=shard,
                                accepted=True,
                                revision="synthetic",
                                source_sha256={"test": "source"},
                                rustc=f"release: test\nhost: {pid}",
                            )
                            if mode == "native":
                                (dest / "data").mkdir()
                                (dest / "data/test.pcm").write_bytes(b"\\x01\\x00")
                                (dest / "probe").write_bytes(pid.encode())
                                row["products"] = [dict(package=p, features=f, target=t, passed=1)
                                                   for p, f, t in ci.PRODUCT_TESTS]
                                row.update(
                                    executable_file="probe",
                                    executable_sha256=ci.digest(dest / "probe"),
                                    fingerprints=ci.probe_files(dest / "data"),
                                )
                            elif shard == "core":
                                ci.write_json(
                                    dest / "quality.json",
                                    {"accepted": True, "failures": 0},
                                )
                                row["quality_sha256"] = ci.digest(dest / "quality.json")
                            else:
                                ci.write_json(
                                    dest / "media-transform.json", {"synthetic": True}
                                )
                                row.update(
                                    required_tests=ci.selected_live_tests(shard),
                                    media_transform_sha256=ci.digest(
                                        dest / "media-transform.json"
                                    ),
                                )
                                if shard in ci.FLOOR_SHARDS:
                                    row["floor_cases"] = ci.floor_cases(shard)
                                if shard in ci.HYBRID_SHARDS:
                                    row["hybrid_cells"] = ci.hybrid_cells(shard)
                                    row["hybrid_region_gates"] = {
                                        cell: ci.require_hybrid_regions(hybrid_cell_output(cell), cell)
                                        for cell in row["hybrid_cells"]}
                                if shard in ci.LAYOUT_SHARDS:
                                    row["layout_cell"] = ci.layout_cell(shard)
                                if shard in ci.PUBLIC_SHARDS:
                                    row["public_cases"] = ci.public_cases(shard)
                            ci.write_json(dest / "ci.json", row)
            with patch("builtins.print"):
                ci.compare(argparse.Namespace(root=root))
            summary = json.loads((root / "platform-acceptance.json").read_text(encoding="utf-8"))
            self.assertEqual(len(summary["executions"]), 764)
            public_report = root / "linux-x64-release-quality-public-0/ci.json"
            public_original = public_report.read_text(encoding="utf-8")
            forged_public = json.loads(public_original)
            forged_public["public_cases"] = forged_public["public_cases"][:-1]
            ci.write_json(public_report, forged_public)
            with self.assertRaisesRegex(RuntimeError, "public 192-case shard coverage"):
                ci.compare(argparse.Namespace(root=root))
            public_report.write_text(public_original)
            hybrid_report = root / "linux-x64-release-quality-hybrid-3/ci.json"
            hybrid_original = hybrid_report.read_text(encoding="utf-8")
            forged_hybrid = json.loads(hybrid_original)
            first = next(cell for cell in forged_hybrid["hybrid_cells"]
                         if not ci.hybrid_negative_control(cell))
            forged_hybrid["hybrid_region_gates"][first][0]["native"] = 1.0
            ci.write_json(hybrid_report, forged_hybrid)
            with self.assertRaisesRegex(RuntimeError, "verdict does not recompute"):
                ci.compare(argparse.Namespace(root=root))
            del forged_hybrid["hybrid_region_gates"]
            ci.write_json(hybrid_report, forged_hybrid)
            with self.assertRaisesRegex(RuntimeError, "region gate evidence missing"):
                ci.compare(argparse.Namespace(root=root))
            hybrid_report.write_text(hybrid_original)
            report = root / "windows-x64-release-quality-live-7/ci.json"
            original = report.read_text(encoding="utf-8")
            report.unlink()
            with self.assertRaisesRegex(RuntimeError, "missing real executions"):
                ci.compare(argparse.Namespace(root=root))
            report.write_text(original)
            forged = json.loads(original)
            forged["required_tests"] = []
            ci.write_json(report, forged)
            with self.assertRaisesRegex(RuntimeError, "coverage changed"):
                ci.compare(argparse.Namespace(root=root))
            forged = json.loads(original)
            forged["source_sha256"] = {"test": "different"}
            ci.write_json(report, forged)
            with self.assertRaisesRegex(RuntimeError, "common source"):
                ci.compare(argparse.Namespace(root=root))

    def test_public_shard_exact_filters_and_environment_mask(self):
        with tempfile.TemporaryDirectory() as directory:
            execution = Mock(output=Path(directory))
            named_pass(execution)
            execution.run.return_value = (
                "test result: ok. 1 passed; 0 failed; 0 ignored;\n"
            )
            env = {
                "MOOSICBOX_OPUS_SILK_CASE": "inherited-wrong-case",
                "MOOSICBOX_OPUS_QUALIFICATION_MEDIA": "verified-media",
            }
            ci.live_acceptance(execution, "release", env, "public-0")
            self.assertEqual(len(executed(execution)), 8)
            self.assertEqual(execution.run.call_count, 9)
            observed = []
            for call in executed(execution):
                self.assertIn(ci.PUBLIC_MEDIA_TEST, call.args[0])
                self.assertIn("--exact", call.args[0])
                self.assertEqual(
                    call.kwargs["env"]["MOOSICBOX_OPUS_QUALIFICATION_MEDIA"],
                    "verified-media",
                )
                observed.append(call.kwargs["env"]["MOOSICBOX_OPUS_SILK_CASE"])
            self.assertEqual(observed, list(ci.public_cases("public-0")))
            execution.reset_mock()
            ci.live_acceptance(execution, "release", env, "live-0")
            for call in executed(execution):
                self.assertNotIn("MOOSICBOX_OPUS_SILK_CASE", call.kwargs["env"])

    def test_layout_cells_are_exact_complete_and_proved(self):
        cells = [ci.layout_cell(shard) for shard in ci.LAYOUT_SHARDS]
        self.assertEqual(len(set(cells)), 40)
        self.assertEqual(
            set(cells),
            {
                f"{r}:{c}:{d}:{s}"
                for r in (24000, 48000)
                for c in (1, 2)
                for d in (10, 20)
                for s in range(5)
            },
        )
        with tempfile.TemporaryDirectory() as directory:
            execution = Mock(output=Path(directory))
            named_pass(execution)
            execution.run.return_value = (
                "test result: ok. 1 passed; 0 failed; 0 ignored;\n"
                "layout qualification executed=1 filtered=true\n"
            )
            ci.live_acceptance(
                execution,
                "release",
                {"MOOSICBOX_OPUS_LAYOUT_CELL": "wrong"},
                "layout-0",
            )
            self.assertEqual(len(executed(execution)), 1)
            call = execution.run.call_args
            self.assertIn(ci.LAYOUT_TEST, call.args[0])
            self.assertEqual(call.kwargs["env"]["MOOSICBOX_OPUS_LAYOUT_CELL"], cells[0])
            self.assertIn("--show-output", call.args[0])
            execution.run.return_value = (
                "test result: ok. 1 passed; 0 failed; 0 ignored;"
            )
            with self.assertRaisesRegex(RuntimeError, "exactly one filtered cell"):
                ci.live_acceptance(execution, "release", {}, "layout-0")

    def test_product_suites_native_only_and_zero_tests_fail(self):
        execution = Mock(env={})
        execution.run.return_value = "test result: ok. 3 passed; 0 failed; 0 ignored;"
        results = ci.product_tests(execution, "release")
        self.assertEqual(len(results), len(ci.PRODUCT_TESTS))
        for call, (package, features, target) in zip(execution.run.call_args_list, ci.PRODUCT_TESTS):
            argv = call.args[0]
            self.assertEqual(argv[argv.index("-p")+1], package)
            self.assertEqual(argv[argv.index("--features")+1], features)
            self.assertEqual(argv[argv.index("--test")+1], target)
            self.assertIn("--no-default-features", argv)
            self.assertIn("--release", argv)
            self.assertNotIn("--skip", argv)
        execution.run.return_value = "test result: ok. 0 passed; 0 failed;"
        with self.assertRaisesRegex(RuntimeError, "did not execute"):
            ci.product_tests(execution, "debug")

    def test_required_product_oracle_tests_are_exact_and_fail_closed(self):
        execution = Mock(env={})
        named_pass(execution)
        execution.run.return_value = "test result: ok. 1 passed; 0 failed; 0 ignored;"
        ci.product_live_tests(execution, Path("frozen-reference"))
        self.assertEqual(execution.run.call_count, 3)
        self.assertEqual(len(executed(execution)), 2)
        for call in executed(execution):
            self.assertIn("--exact", call.args[0])
            self.assertIn("--ignored", call.args[0])
            self.assertEqual(call.kwargs["env"]["MOOSICBOX_OPUS_REFERENCE_ORACLE"], "frozen-reference")
        execution.run.return_value = "running 0 tests\ntest result: ok. 0 passed; 0 failed;"
        with self.assertRaisesRegex(RuntimeError, "selected zero tests"):
            ci.product_live_tests(execution, Path("frozen-reference"))
        # A renamed/stale product oracle test fails before anything executes.
        execution = Mock(env={})
        execution.run.return_value = "selected_modes_match_qualified_public_c_pcm: test\n"
        with self.assertRaisesRegex(RuntimeError, "changing_mode_ogg_file_matches_public_c_and_player_seek"):
            ci.product_live_tests(execution, Path("frozen-reference"))
        self.assertEqual(execution.run.call_count, 1)

    def test_full_acceptance_clears_diagnostics_and_rejects_partial(self):
        dirty = {"MOOSICBOX_OPUS_PRODUCT_CELL":"0", "MOOSICBOX_OPUS_BOUNDED_PREFIX":"1",
                 "MOOSICBOX_OPUS_PUBLIC_CELL":"x", "retained":"yes"}
        with tempfile.TemporaryDirectory() as directory:
            with patch.dict(ci.os.environ, dirty):
                self.assertNotIn("MOOSICBOX_OPUS_BOUNDED_PREFIX", ci.Execution(Path(directory)).env)
        execution = Mock(env=dirty)
        execution.run.return_value = "test result: ok. 1 passed; 0 failed; PARTIAL_DIAGNOSTIC"
        with self.assertRaisesRegex(RuntimeError,"partial diagnostic"):
            ci.product_tests(execution,"release")
        self.assertNotIn("MOOSICBOX_OPUS_PRODUCT_CELL", execution.run.call_args.kwargs["env"])
        self.assertEqual(execution.run.call_args.kwargs["env"]["retained"], "yes")
        named_pass(execution)
        with self.assertRaisesRegex(RuntimeError,"partial diagnostic"):
            ci.product_live_tests(execution,Path("reference"))
        self.assertIn("bounded_reviewed_music_layout",ci.DEVELOPMENT_ONLY)
        self.assertIn("packages/opus_native/src/encoder/silk/bounded.rs",ci.sources())

    def test_source_identity_includes_scored_and_product_tests(self):
        source = ci.sources()
        self.assertIn("packages/opus_native/src/encoder/silk_scored.rs", source)
        self.assertIn("packages/audio_encoder/tests/opus_public_acceptance.rs", source)
        self.assertIn("packages/player/tests/opus_encode_modes.rs", source)

    def test_public_hybrid_matrix_exact_shards_and_proof(self):
        import itertools
        cells = [cell for shard in ci.HYBRID_SHARDS for cell in ci.hybrid_cells(shard)]
        expected = {':'.join(map(str, row)) for row in itertools.product(
            (24000,48000),(1,2),(10,20),(32000,64000,128000),(0,1),(0,1,2),(0,1),range(6))}
        self.assertEqual(len(cells),1728)
        self.assertEqual(set(cells),expected)
        self.assertEqual(len(set(cells)),len(cells))
        self.assertTrue(all(len(ci.hybrid_cells(s))==36 for s in ci.HYBRID_SHARDS))
        self.assertLessEqual(len(ci.HYBRID_SHARDS)*len(ci.PLATFORMS),256)
        with tempfile.TemporaryDirectory() as directory:
            execution=Mock(output=Path(directory))
            def run(argv, **kwargs):
                if "--list" in argv:
                    return compiled_listing()
                name = argv[argv.index("--") - 1]
                cell = kwargs['env'].get('MOOSICBOX_OPUS_PUBLIC_CELL')
                return (f"test {name} ... ok\n" + execution.proof
                        + (hybrid_cell_output(cell) if cell else ''))
            execution.run.side_effect = run
            execution.proof=('test result: ok. 1 passed; 0 failed; 0 ignored;\n'
                             'public coverage executed=1 failed=0 filtered=true\n')
            gates = ci.live_acceptance(execution,'release',{'MOOSICBOX_OPUS_PUBLIC_CELL':'wrong'},'hybrid-0')
            self.assertEqual(len(executed(execution)),36)
            observed=[call.kwargs['env']['MOOSICBOX_OPUS_PUBLIC_CELL'] for call in executed(execution)]
            self.assertEqual(observed,ci.hybrid_cells('hybrid-0'))
            self.assertEqual(sorted(gates), sorted(ci.hybrid_cells('hybrid-0')))
            ci.verify_hybrid_gates(gates, ci.hybrid_cells('hybrid-0'))
            execution.proof='test result: ok. 1 passed; 0 failed; 0 ignored;'
            with self.assertRaisesRegex(RuntimeError,'exactly one successful'):
                ci.live_acceptance(execution,'release',{},'hybrid-0')

    def test_public_hybrid_region_gate_is_c_relative_only_where_c_misses(self):
        from qualification_inputs import hybrid_region_gate
        self.assertEqual(hybrid_region_gate("snr_db", 3.5, -1.0)["basis"], "absolute")
        self.assertEqual(hybrid_region_gate("rms_lsb", 1.0, 9.0)["basis"], "absolute")
        # Pinned C meets the absolute bar: it applies unchanged.
        self.assertFalse(hybrid_region_gate("snr_db", 2.9, 3.1)["passed"])
        self.assertFalse(hybrid_region_gate("rms_lsb", 1.5, 0.5)["passed"])
        # Pinned C misses it: native passes when not worse than C.
        self.assertEqual(hybrid_region_gate("snr_db", 1.0, 1.0)["basis"], "not_worse_than_pinned_c")
        self.assertEqual(hybrid_region_gate("rms_lsb", 2.0, 13.9)["basis"], "not_worse_than_pinned_c")
        self.assertFalse(hybrid_region_gate("snr_db", -3.6, -3.3)["passed"])
        self.assertFalse(hybrid_region_gate("rms_lsb", 3.0, 2.5)["passed"])
        # Approved: zero error on a region with signal (SNR = +inf) passes the
        # absolute bar, for native and pinned C alike.
        exact = hybrid_region_gate("snr_db", float("inf"), 3.0103)
        self.assertEqual((exact["basis"], exact["passed"]), ("absolute", True))
        self.assertTrue(hybrid_region_gate("snr_db", float("inf"), float("inf"))["reference_absolute"])
        self.assertFalse(hybrid_region_gate("snr_db", -12.0, float("inf"))["passed"])
        self.assertFalse(hybrid_region_gate("snr_db", float("-inf"), -1.0)["passed"])
        # Silent regions keep the RMS rule: zero signal is never an SNR region.
        self.assertFalse(hybrid_region_gate("rms_lsb", float("inf"), 9.0)["passed"])
        self.assertFalse(hybrid_region_gate("snr_db", float("nan"), -1.0)["passed"])
        with self.assertRaises(ValueError):
            hybrid_region_gate("snr", 1.0, 1.0)

    def test_public_hybrid_regions_are_audited_from_output(self):
        cell = "48000:2:10:64000:1:0:0:2"
        output = hybrid_cell_output(cell, {"12..14": ("rms_lsb", 1.91, 12.78), "16..18": ("snr_db", -3.5, -6.9)})
        gates = ci.require_hybrid_regions(output, cell)
        self.assertEqual([g["region"] for g in gates], list(ci_inputs.HYBRID_REGIONS))
        self.assertEqual(gates[4]["basis"], "not_worse_than_pinned_c")
        for broken, message in (
            (output.replace("region=4..6", "region=6..12"), "exactly once"),
            ("\n".join(output.splitlines()[:-1]), "exactly once"),
            (output.replace("basis=not_worse_than_pinned_c", "basis=absolute", 1), "does not recompute"),
            (output.replace(cell.replace(":", ", "), "24000, 2, 10, 64000, 1, 0, 0, 2", 1), "another cell"),
        ):
            with self.assertRaisesRegex(RuntimeError, message):
                ci.require_hybrid_regions(broken, cell)
        # Measured at 088421f11: native -3.52 dB where pinned C reaches 11.51 dB.
        with self.assertRaisesRegex(RuntimeError, "gate failed"):
            ci.require_hybrid_regions(hybrid_cell_output(cell, {"16..18": ("snr_db", -3.52, 11.51)}), cell)
        negative = "24000:1:10:32000:0:0:0:3"
        with self.assertRaisesRegex(RuntimeError, "negative control"):
            ci.require_hybrid_regions("", negative)
        self.assertEqual(ci.require_hybrid_regions("public negative-control cell=[] explicit-SWB rejection PASS\n", negative), [])
        gates = {cell: ci.require_hybrid_regions(output, cell)}
        ci.verify_hybrid_gates(gates, [cell])
        forged = {cell: [dict(row) for row in gates[cell]]}
        forged[cell][5]["native"] = -9.0
        with self.assertRaisesRegex(RuntimeError, "does not recompute"):
            ci.verify_hybrid_gates(forged, [cell])
        with self.assertRaisesRegex(RuntimeError, "missing or changed"):
            ci.verify_hybrid_gates({}, [cell])

    def test_exact_hybrid_region_is_audited_and_survives_report_json(self):
        import json
        # Measured on the branch: 24k stereo -40 dB opening reconstructs exactly
        # (Rust prints SNR=inf) where pinned C reaches 3.0103 dB.
        cell = "24000:2:10:128000:1:2:0:4"
        output = hybrid_cell_output(cell, {"0..2": ("snr_db", float("inf"), 3.010299956639812)})
        self.assertIn("native=inf reference=3.010299956639812 reference_absolute=true basis=absolute pass=true", output)
        gates = {cell: ci.require_hybrid_regions(output, cell)}
        retained = json.loads(json.dumps(gates))
        ci.verify_hybrid_gates(retained, [cell])
        # Forged: an exact region recorded as finite, or missing entirely.
        forged = json.loads(json.dumps(gates))
        forged[cell][0]["native"] = 2.9
        with self.assertRaisesRegex(RuntimeError, "does not recompute"):
            ci.verify_hybrid_gates(forged, [cell])
        forged = json.loads(json.dumps(gates))
        del forged[cell][0]
        with self.assertRaisesRegex(RuntimeError, "coverage changed"):
            ci.verify_hybrid_gates(forged, [cell])
        # The printed verdict must also recompute: an exact region cannot be
        # reported as a failure, nor a 2.9 dB region with C at 3.01 as a pass.
        with self.assertRaisesRegex(RuntimeError, "does not recompute"):
            ci.require_hybrid_regions(output.replace("basis=absolute pass=true", "basis=below_absolute pass=false", 1), cell)
        with self.assertRaisesRegex(RuntimeError, "gate failed"):
            ci.require_hybrid_regions(hybrid_cell_output(cell, {"0..2": ("snr_db", 2.9, 3.010299956639812)}), cell)

    def test_current_ignored_inventory_is_explicitly_classified(self):
        required = ci.acceptance_inventory()
        self.assertGreater(len(required), 40)
        self.assertIn(
            "encoder::silk::public::public_floor_synthetic_matrix",
            [r[2] for r in required],
        )
        self.assertIn(
            "encoder::silk::public::public_floor_real_speech_matrix",
            [r[2] for r in required],
        )
        self.assertNotIn(
            "internal_practical_floor_media_matrix", [r[2] for r in required]
        )
        self.assertIn("internal_practical_floor_media_matrix", ci.DEVELOPMENT_ONLY)
        self.assertIn(
            "encoder::adaptive::tests::reference_public_practical_rd_quality",
            [r[2] for r in required],
        )
        self.assertNotIn("reference_public_practical_rd_quality", ci.DEVELOPMENT_ONLY)
        self.assertIn(
            "reference_unredundant_closed_loop_energy_proof", ci.DEVELOPMENT_ONLY
        )
        self.assertNotIn(
            "reference_unredundant_closed_loop_energy_proof",
            [r[2].rsplit("::", 1)[-1] for r in required],
        )
        self.assertIn(
            "encoder::adaptive::tests::reference_practical_unredundant_transition_quality",
            [r[2] for r in required],
        )
        self.assertIn(
            "encoder::adaptive::tests::reference_practical_auto_steady_quality",
            [r[2] for r in required],
        )

    def test_required_exact_tests_execute_with_oracle_and_media(self):
        with tempfile.TemporaryDirectory() as directory:
            execution = Mock(output=Path(directory))
            named_pass(execution)
            execution.run.return_value = "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;\n"
            env = {
                "MOOSICBOX_OPUS_REFERENCE_ORACLE": "explicit-oracle",
                "MOOSICBOX_OPUS_HYBRID_REAL_PCM": "reviewed.pcm",
                "MOOSICBOX_OPUS_SPEECH_WAV": "reviewed.wav",
            }
            ci.live_acceptance(execution, "release", env, "live-0")
            required = ci.expand_live_inventory(Mock(run=Mock(return_value=compiled_listing())),
                                                ci.selected_live_tests("live-0"), "release", {})
            self.assertEqual(len(executed(execution)), len(required))
            for call, (_, target, name) in zip(executed(execution), required):
                argv = call.args[0]
                self.assertIn(name, argv)
                self.assertIn("--exact", argv)
                self.assertIn("--ignored", argv)
                self.assertIn("--release", argv)
                self.assertIn("--offline", argv)
                self.assertEqual(call.kwargs["env"], env)
                if target:
                    self.assertEqual(argv[argv.index("--test") + 1], target)
                self.assertNotIn("internal_practical_floor_media_matrix", argv)
            self.assertTrue((Path(directory) / "acceptance-inventory.json").exists())

    def test_generated_decoder_families_require_complete_unique_list(self):
        family = "supported_output_fixtures_match_reference"
        row = ("--test", "decoder_completion", family)
        names = [family + "::case_" + str(i) for i in range(4)]
        execution = Mock()
        for listing in ([], names[:-1], names[:-1] + names[:1], names + [family + "::extra"]):
            execution.run.return_value = "\n".join(n + ": test" for n in listing)
            with self.assertRaisesRegex(RuntimeError, "decoder fixtures"):
                ci.expand_live_inventory(execution, [row], "release", {})
        execution.run.return_value = "\n".join(n + ": test" for n in reversed(names))
        self.assertEqual(ci.expand_live_inventory(execution, [row], "release", {}),
                         [(row[0], row[1], n) for n in names])

    def test_summary_cannot_substitute_for_named_pass(self):
        summary = "test result: ok. 1 passed; 0 failed; 0 ignored;"
        for output in (summary, "test wrong ... ok\n" + summary,
                       "test right ... ok\n" + summary + "\ntest result: ok. 0 passed;"):
            with self.assertRaisesRegex(RuntimeError, "did not execute once"):
                ci.require_exact_pass(output, "right")

    def test_zero_selected_test_is_failure(self):
        with tempfile.TemporaryDirectory() as directory:
            execution = Mock(output=Path(directory))
            output = ["test result: ok. 0 passed; 0 failed; 0 ignored;\n"]
            execution.run.side_effect = lambda argv, **kwargs: (
                compiled_listing() if "--list" in argv else output[0])
            with self.assertRaisesRegex(RuntimeError, "did not execute once"):
                ci.live_acceptance(execution, "release", {}, "live-0")
            self.assertEqual(len(executed(execution)), 1)
            output[0] = "running 0 tests\ntest result: ok. 0 passed;\n"
            with self.assertRaisesRegex(RuntimeError, "selected zero tests"):
                ci.live_acceptance(execution, "release", {}, "live-0")

    def test_stale_exact_filter_fails_before_any_test_runs(self):
        required = ci.selected_live_tests("live-0")
        stale = required[0][2]
        listing = compiled_listing().replace(f"{stale}: test\n", "")
        with tempfile.TemporaryDirectory() as directory:
            execution = Mock(output=Path(directory))
            execution.run.side_effect = lambda argv, **kwargs: (
                listing if "--list" in argv else self.fail("a test ran despite a stale filter"))
            with self.assertRaisesRegex(RuntimeError, "select zero tests: .*" + stale.split("::")[-1]):
                ci.live_acceptance(execution, "release", {}, "live-0")
            self.assertTrue(all("--list" in call.args[0] for call in execution.run.call_args_list))
        # Logical test_case family names are never passed as exact filters.
        self.assertNotIn(
            "supported_output_fixtures_match_reference",
            [name for _, _, name in ci.expand_live_inventory(
                Mock(run=Mock(return_value=compiled_listing())),
                [("--test", "decoder_completion", "supported_output_fixtures_match_reference")],
                "release", {})])
        with self.assertRaisesRegex(RuntimeError, "select zero tests"):
            ci.require_filters_select("a: test\na: test\n", ["a"], "duplicate")
        ci.require_filters_select("a: test\nb: test\n", ["a", "b"], "ok")

    def test_synthetic_silk_c_relative_gate_is_audited_from_output(self):
        cells = ci.c_relative_silk_cells()
        # 5 rates x 4 durations x 5 kinds x (mono 16k + stereo 16k/24k).
        self.assertEqual(len(cells), 300)
        self.assertIn(("EncoderConfig { sample_rate: Hz8000, channels: Stereo, bitrate: 16000, "
                       "frame_size: 80 }", "noise", 2), cells)

        def line(config, kind, channel, native, reference):
            return (f"public SILK C-RELATIVE {config} kind={kind} channel={channel} "
                    f"native_snr={native} reference_snr={reference} threshold=3\n")

        def output(override=None):
            text = ""
            for config, kind, count in cells:
                for channel in range(count):
                    native, reference = (override or {}).get((config, kind, channel), (9.0, 1.0))
                    text += line(config, kind, channel, native, reference)
            return text

        noise = cells.index(("EncoderConfig { sample_rate: Hz8000, channels: Stereo, bitrate: 16000, "
                             "frame_size: 80 }", "noise", 2))
        config, kind, _ = cells[noise]
        passing = output({(config, kind, 0): (1.5, -1.0), (config, kind, 1): (1.4, -0.5)})
        gates = ci.require_c_relative_silk(passing)
        self.assertEqual(len(gates), 300)
        gate = next(g for g in gates if (g["config"], g["kind"]) == (config, kind))
        self.assertEqual([(c["native_snr_db"], c["reference_snr_db"], c["basis"]) for c in gate["channels"]],
                         [(1.5, -1.0, "not_worse_than_pinned_c"), (1.4, -0.5, "not_worse_than_pinned_c")])
        first = line(config, kind, 0, 1.5, -1.0)
        for broken in ("", passing.replace(first, ""), passing + first,
                       passing.replace("kind=quiet", "kind=silence", 1)):
            with self.assertRaisesRegex(RuntimeError, "not recorded exactly once"):
                ci.require_c_relative_silk(broken)
        # Measured at 088421f11: native 1.516 dB vs pinned C 2.048 dB on channel 0.
        with self.assertRaisesRegex(RuntimeError, "gate failed"):
            ci.require_c_relative_silk(output({(config, kind, 0): (1.516, 2.048)}))
        # Where pinned C reaches 3 dB native must reach it too.
        with self.assertRaisesRegex(RuntimeError, "gate failed"):
            ci.require_c_relative_silk(output({(config, kind, 1): (2.9, 4.46)}))
        self.assertIn(("--lib", None, ci.SYNTHETIC_TEST), ci.acceptance_inventory())

    def test_heavy_floor_streams_spread_with_justified_bound(self):
        heavy = [pair for pair in ci.floor_cases() if ci.heavy_floor_case(*pair)]
        self.assertEqual(len(heavy), 20)
        self.assertIn((ci.EXTENDED_TEST, "music/16000/2/10/16000/1"), heavy)
        self.assertIn((ci.EXTENDED_TEST, "music/48000/2/10/16000/1"), heavy)
        for shard in ci.FLOOR_SHARDS:
            cases = ci.floor_cases(shard)
            self.assertLessEqual(sum(ci.heavy_floor_case(*pair) for pair in cases), 1)
            self.assertLessEqual(len(cases), 8)
        self.assertEqual(ci.floor_timeout(*heavy[0]), 1800)
        self.assertEqual(ci.floor_timeout(ci.EXTENDED_TEST, "speech/16000/2/10/16000/1"), 600)
        self.assertEqual(ci.floor_timeout(ci.SPEECH_TEST, "speech/8000/2/10/16000"), 600)
        self.assertEqual(ci.floor_timeout(ci.LAYOUT_TEST, None), 600)
        self.assertEqual(ci.floor_timeout("framing_caps_floors_and_rounding_against_pinned_c", None), 1800)
        self.assertEqual(ci.floor_timeout(ci.PUBLIC_MEDIA_TEST, "music/16000/2/10/32000/1"), 1800)
        self.assertEqual(ci.floor_timeout(ci.PUBLIC_MEDIA_TEST, "speech/16000/2/10/32000/1"), 600)
        name, case = ci.floor_cases("floor-0")[0]
        self.assertTrue(ci.heavy_floor_case(name, case))
        with tempfile.TemporaryDirectory() as directory:
            execution = Mock(output=Path(directory))
            def run(argv, **kwargs):
                if "--list" in argv:
                    return compiled_listing()
                selected = kwargs["env"]["MOOSICBOX_OPUS_SILK_CASE"]
                prefix = "public speech" if argv[argv.index("--") - 1] == ci.SPEECH_TEST else "public extended"
                return (f"test {argv[argv.index('--') - 1]} ... ok\n"
                        f"{prefix} SILK CASE START {selected}\n{prefix} SILK matrix executed=1 failures=0\n"
                        "test result: ok. 1 passed; 0 failed; 0 ignored;\n")
            execution.run.side_effect = run
            ci.live_acceptance(execution, "release", {}, "floor-0")
            timeouts = [(c.kwargs["env"]["MOOSICBOX_OPUS_SILK_CASE"], c.kwargs["timeout"])
                        for c in executed(execution)]
            self.assertEqual(timeouts[0], (case, 1800))
            self.assertTrue(all(t == 600 for _, t in timeouts[1:]))

    def test_workflow_schedules_every_quality_shard_exactly_once(self):
        import re
        text = (ci.ROOT / ".github/workflows/opus-native-qualification.yml").read_text(encoding="utf-8")
        shards = [s.strip() for line in re.findall(r"^\s+shard: \[(.*)\]$", text, re.M)
                  for s in line.split(",")]
        self.assertEqual(len(shards), len(set(shards)))
        self.assertEqual(set(shards), set(ci.QUALITY_SHARDS))

    def test_required_failure_stops_instead_of_skipping(self):
        with tempfile.TemporaryDirectory() as directory:
            execution = Mock(output=Path(directory))
            execution.run.side_effect = RuntimeError("required test failed")
            with self.assertRaisesRegex(RuntimeError, "required test failed"):
                ci.live_acceptance(execution, "release", {}, "live-0")
            self.assertEqual(execution.run.call_count, 1)

    def test_native_regression_remains_unfiltered(self):
        execution = Mock()
        ci.native_tests(execution, "release")
        argv = execution.run.call_args.args[0]
        self.assertIn("--lib", argv)
        self.assertIn("--tests", argv)
        self.assertNotIn("--skip", argv)
        self.assertNotIn("--ignored", argv)
        self.assertNotIn("--exclude", argv)

    def test_pcm_transform_is_exact_and_identity_recorded(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            music, speech = root / "music.wav", root / "speech.wav"
            pcm = b"\x01\x00\xff\x7f" * (32 * 960)
            with wave.open(str(music), "wb") as output:
                output.setnchannels(2)
                output.setsampwidth(2)
                output.setframerate(48000)
                output.writeframes(pcm)
            speech.write_bytes(b"mock-reviewed-speech")
            manifest = {"synthetic_test_fixture": True}
            with patch(
                "qualification_inputs.verify_inputs",
                return_value=(manifest, {"music": music, "speech": speech}),
            ):
                env = ci.media_environment(
                    root, root, {"retained": "yes"}, Path("oracle")
                )
            self.assertEqual(
                Path(env["MOOSICBOX_OPUS_HYBRID_REAL_PCM"]).read_bytes(), pcm
            )
            self.assertEqual(env["MOOSICBOX_OPUS_SPEECH_WAV"], str(speech))
            self.assertEqual(env["retained"], "yes")
            import json

            receipt = json.loads((root / "media-transform.json").read_text(encoding="utf-8"))
            self.assertEqual(
                receipt["output_sha256"],
                ci.digest(Path(env["MOOSICBOX_OPUS_HYBRID_REAL_PCM"])),
            )
            self.assertEqual(receipt["output_bytes"], len(pcm))

    def test_unreviewed_media_rejected_before_transform(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with patch(
                "qualification_inputs.verify_inputs",
                side_effect=ValueError("checksum mismatch"),
            ):
                with self.assertRaisesRegex(ValueError, "checksum mismatch"):
                    ci.media_environment(root, root, {}, Path("oracle"))
            self.assertFalse((root / "media-transform.json").exists())

    def test_strict_matrix_required_argv_and_acceptance(self):
        import json

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            execution = ci.Execution(root)

            def fake_child(argv, **kwargs):
                self.assertIn("--media-directory", argv)
                self.assertIn("--build-receipt", argv)
                self.assertNotIn("--diagnostic", argv)
                self.assertIn(str(ci.HERE / "qualification_matrix.py"), argv)
                self.assertEqual(kwargs["timeout"], 1800)
                (root / "quality.json").write_text(
                    json.dumps({"accepted": True, "failures": 0})
                )
                return Mock(returncode=0)

            with patch.object(ci.subprocess, "run", side_effect=fake_child):
                ci.strict_matrix(execution, Path("native"), Path("reference"))
            (root / "quality.json").write_text(
                json.dumps({"accepted": False, "failures": 1})
            )
            with patch.object(execution, "run"):
                with self.assertRaisesRegex(RuntimeError, "not accepted"):
                    ci.strict_matrix(execution, Path("native"), Path("reference"))

    def test_real_subprocess_arguments_mocked(self):
        with tempfile.TemporaryDirectory() as directory:
            execution = ci.Execution(Path(directory))
            with patch.object(ci.subprocess, "run") as child:
                child.return_value.returncode = 0
                ci.native_tests(execution, "release")
                self.assertEqual(child.call_args.kwargs["timeout"], 1800)
                self.assertEqual(child.call_args.kwargs["env"]["CARGO_BUILD_JOBS"], "2")
                self.assertEqual(
                    child.call_args.kwargs["env"]["CARGO_NET_OFFLINE"], "true"
                )


class DebugProfileTests(unittest.TestCase):
    def test_debug_profile_is_optimized_but_keeps_its_checks(self):
        self.assertEqual(ci.DEBUG_PROFILE_ENV["CARGO_PROFILE_DEV_DEBUG_ASSERTIONS"], "true")
        self.assertEqual(ci.DEBUG_PROFILE_ENV["CARGO_PROFILE_DEV_OVERFLOW_CHECKS"], "true")
        self.assertEqual(ci.DEBUG_PROFILE_ENV["CARGO_PROFILE_DEV_OPT_LEVEL"], "2")
        self.assertFalse(any(key.startswith("CARGO_PROFILE_RELEASE") for key in ci.DEBUG_PROFILE_ENV))


if __name__ == "__main__":
    unittest.main()
