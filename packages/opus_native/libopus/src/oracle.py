"""Explicit-path client for the Cargo-linked reference_oracle example.

No auto-build, cache search, fixture writes, shared-library loading or silent skip.
"""

import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys

MSVC_DRIVERS = {"cl", "cl.exe", "clang-cl", "clang-cl.exe"}


def probe_command(
    compile_command,
    sources,
    output,
    *,
    defines=(),
    includes=(),
    archive=None,
    optimize=False,
    math_library=False,
    windows=None,
):
    """Command compiling a temporary C probe with the qualified compiler.

    `compile_command` is a qualified `compile_commands.json` command; its
    compiler (not a guessed PATH one) builds the probe. GCC/Clang drivers get
    the established `-std=c99 ... -o` flags. MSVC (`cl`) has no VLAs and its
    own flag syntax, so it gets C11 (for `restrict`), `USE_ALLOCA` in place of
    `VAR_ARRAYS`, the archive's C runtime flag and `/Fe`. `windows` (default:
    this host) adds the executable suffix and drops `-lm`.
    """
    windows = os.name == "nt" if windows is None else windows
    compiler = shlex.split(compile_command)[0]
    output = Path(output)
    if windows and not output.suffix:
        output = output.with_suffix(".exe")
    name = re.split(r"[\\/]", compiler)[-1].lower()
    if name in MSVC_DRIVERS:
        runtime = re.search(r"(?<!\S)[/-](MDd?|MTd?)(?!\S)", compile_command)
        command = [compiler, "/nologo", "/std:c11"]
        command += ["/O2"] if optimize else []
        command += [
            "/D" + ("USE_ALLOCA" if define == "VAR_ARRAYS=1" else define)
            for define in defines
        ]
        command += ["/I" + str(include) for include in includes]
        command += [str(source) for source in sources]
        command += [str(archive)] if archive else []
        command += ["/" + (runtime.group(1) if runtime else "MD")]
        command += ["/Fe" + str(output)]
    else:
        command = [compiler, "-std=c99"]
        command += ["-O2"] if optimize else []
        command += ["-D" + define for define in defines]
        command += ["-I" + str(include) for include in includes]
        command += [str(source) for source in sources]
        command += [str(archive)] if archive else []
        command += ["-lm"] if math_library and not windows else []
        command += ["-o", str(output)]
    return command, output


def compile_probe(compile_command, sources, output, **options):
    """Compile a probe; return its executable path.

    Compiler output (MSVC echoes source names and warnings on stdout) never
    reaches this process's stdout, which carries probe data; on failure it is
    reported on stderr. Objects land beside the executable.
    """
    command, output = probe_command(compile_command, sources, output, **options)
    result = subprocess.run(
        command,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        cwd=Path(output).parent,
        check=False,
    )
    if result.returncode:
        sys.stderr.write(result.stdout.decode("utf-8", "replace"))
        raise subprocess.CalledProcessError(result.returncode, command)
    return output


class Oracle:
    """One persistent encoder/decoder pair. Use as a context manager."""

    def __init__(self, executable):
        executable = str(Path(executable).resolve(strict=True))
        self.manifest = json.loads(subprocess.check_output([executable, "provenance"]))
        if self.manifest["schema"] != "moosicbox.opus.reference.v1":
            raise ValueError("unsupported reference manifest")
        self.process = subprocess.Popen(
            [executable],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            text=True,
            encoding="utf-8",
        )

    def request(self, op, **fields):
        """Send one bounded command; EOF/error is always a failed oracle run."""
        request = json.dumps(dict(op=op, **fields), separators=(",", ":")) + "\n"
        if len(request.encode("utf-8")) > 1048576:
            raise ValueError("oracle request exceeds 1 MiB")
        self.process.stdin.write(request)
        self.process.stdin.flush()
        response = self.process.stdout.readline(1048577)
        if not response or len(response.encode("utf-8")) > 1048576:
            raise RuntimeError("reference oracle failed or exceeded response bound")
        return json.loads(response)

    def __enter__(self):
        return self

    def __exit__(self, kind, value, traceback):
        self.process.stdin.close()
        self.process.stdout.close()
        status = self.process.wait()
        if status and kind is None:
            raise RuntimeError(f"reference oracle exited {status}")
