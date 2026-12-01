"""Unit tests for the portable C probe command of libopus/src/oracle.py."""

import importlib.util
from pathlib import Path, PurePosixPath
import unittest

# Load by path: putting libopus/src on sys.path would shadow this directory's
# qualification_matrix module with libopus/src's.
_SPEC = importlib.util.spec_from_file_location(
    "libopus_oracle", Path(__file__).resolve().parents[2] / "libopus/src/oracle.py"
)
_ORACLE = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(_ORACLE)
probe_command = _ORACLE.probe_command

GCC = "/usr/bin/cc -DOPUS_BUILD -O3 -o celt/bands.c.o -c celt/bands.c"
MSVC = (
    '"C:\\Program Files\\Microsoft Visual Studio\\18\\Enterprise\\VC\\Tools\\MSVC'
    '\\14.52.37025\\bin\\HostX64\\x64\\cl.exe" /nologo -DOPUS_BUILD /DWIN32 /O2 /Ob2 '
    "/DNDEBUG -MD /Fo celt\\bands.c.obj /c celt\\bands.c"
)


class ProbeCommandTests(unittest.TestCase):
    def test_gcc_keeps_the_established_flags(self):
        command, output = probe_command(
            GCC,
            [PurePosixPath("/t/accum.c")],
            PurePosixPath("/t/accum"),
            defines=["FIXED_POINT=1", "VAR_ARRAYS=1"],
            includes=[PurePosixPath("/s/include"), PurePosixPath("/s/celt")],
            archive=PurePosixPath("/b/libopus.a"),
            math_library=True,
            windows=False,
        )
        self.assertEqual(
            command,
            [
                "/usr/bin/cc",
                "-std=c99",
                "-DFIXED_POINT=1",
                "-DVAR_ARRAYS=1",
                "-I/s/include",
                "-I/s/celt",
                "/t/accum.c",
                "/b/libopus.a",
                "-lm",
                "-o",
                "/t/accum",
            ],
        )
        self.assertEqual(output, Path("/t/accum"))

    def test_gcc_optimized_without_archive(self):
        command, _ = probe_command(
            GCC, ["o.c"], "o", optimize=True, math_library=True, windows=False
        )
        self.assertEqual(command, ["/usr/bin/cc", "-std=c99", "-O2", "o.c", "-lm", "-o", "o"])

    def test_msvc_uses_its_own_syntax_runtime_and_no_vlas(self):
        command, output = probe_command(
            MSVC,
            ["accum.c"],
            "accum",
            defines=["FIXED_POINT=1", "VAR_ARRAYS=1"],
            includes=["include", "celt"],
            archive="opus.lib",
            optimize=True,
            math_library=True,
            windows=True,
        )
        compiler = (
            "C:\\Program Files\\Microsoft Visual Studio\\18\\Enterprise\\VC\\Tools"
            "\\MSVC\\14.52.37025\\bin\\HostX64\\x64\\cl.exe"
        )
        self.assertEqual(
            command,
            [
                compiler,
                "/nologo",
                "/std:c11",
                "/O2",
                "/DFIXED_POINT=1",
                "/DUSE_ALLOCA",
                "/Iinclude",
                "/Icelt",
                "accum.c",
                "opus.lib",
                "/MD",
                "/Feaccum.exe",
            ],
        )
        self.assertEqual(output, Path("accum.exe"))

    def test_msvc_runtime_defaults_to_the_release_dll_runtime(self):
        command, _ = probe_command('"cl.exe" /c x.c', ["p.c"], "p", windows=True)
        self.assertIn("/MD", command)
        command, _ = probe_command('"cl.exe" /MT /c x.c', ["p.c"], "p", windows=True)
        self.assertIn("/MT", command)
        self.assertNotIn("/MD", command)

    def test_windows_suffix_is_kept_when_given(self):
        _, output = probe_command(GCC, ["p.c"], "p.exe", windows=True)
        self.assertEqual(output, Path("p.exe"))


if __name__ == "__main__":
    unittest.main()
