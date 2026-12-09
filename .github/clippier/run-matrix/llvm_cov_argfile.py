"""Rerun an `llvm-cov export` that Windows refused to spawn, via a response file.

cargo-llvm-cov passes every instrumented object (`-object` per test binary of
every feature combination) and an ignore regex naming every other workspace
member on the `llvm-cov` command line. Windows caps a command line at 32767
characters, so large stacked cases fail with "The filename or extension is too
long. (os error 206)" before llvm-cov runs. cargo-llvm-cov has already merged
the profile data at that point and prints the exact command it tried, so run
that same command with its arguments in an LLVM `@response` file instead.

Usage: llvm_cov_argfile.py LOG OUTPUT
Exit 3 when LOG is not such a failure; otherwise llvm-cov's exit status.
"""

import os
import re
import shlex
import subprocess
import sys
import tempfile
from pathlib import Path

NOT_APPLICABLE = 3


def refused_command(text):
    text = re.sub(r"\x1b\[[0-?]*[ -/]*[@-~]", "", text)
    if "(os error 206)" not in text:
        return None
    match = re.search(
        r"error: failed to generate report: could not execute process `(.*?)` "
        r"\(never executed\)",
        text,
    )
    if match is None:
        return None
    # cargo-llvm-cov displays commands with POSIX shell quoting under Git Bash
    # (MSYSTEM is set on GitHub's Windows runners).
    argv = shlex.split(match.group(1), posix=True)
    if (
        len(argv) < 3
        or re.fullmatch(r"llvm-cov(\.exe)?", Path(argv[0].replace("\\", "/")).name)
        is None
        or argv[1] != "export"
        or "-format=lcov" not in argv
    ):
        return None
    return argv


def quote(arg):
    # LLVM tokenizes response files with the host's command-line rules.
    return subprocess.list2cmdline([arg]) if os.name == "nt" else shlex.quote(arg)


def main(log, output):
    argv = refused_command(Path(log).read_text(encoding="utf-8", errors="replace"))
    if argv is None:
        return NOT_APPLICABLE
    print(
        f"Retrying llvm-cov export with {len(argv) - 2} arguments in a response file",
        file=sys.stderr,
    )
    fd, argfile = tempfile.mkstemp(suffix=".rsp", dir=os.environ.get("RUNNER_TEMP"))
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as file:
            file.writelines(f"{quote(arg)}\n" for arg in argv[2:])
        with open(output, "wb") as out:
            return subprocess.run([argv[0], argv[1], f"@{argfile}"], stdout=out).returncode
    finally:
        os.unlink(argfile)


if __name__ == "__main__":
    sys.exit(main(*sys.argv[1:]))
