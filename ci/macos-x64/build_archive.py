#!/usr/bin/env python3
"""Cross-build x86_64-apple-darwin test binaries on Linux.

Soldr carries its own blessed cross toolchain -- bundled LLVM plus a managed
macOS SDK -- so this produces real Mach-O executables with no Mac involved.
Measured locally: 25 binaries, 103 files, ~112 MB archive, ~85 s.
"""

from __future__ import annotations

import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))
from ci import _env  # pylint: disable=wrong-import-position
from ci._env import EnvKey  # pylint: disable=wrong-import-position


def main() -> int:
    out = Path(_env.get(EnvKey.OUT) or Path.cwd() / "kernal-x64.tar.zst")
    returncode = subprocess.run(
        [
            "soldr",
            "cargo",
            "nextest",
            "archive",
            "--target",
            "x86_64-apple-darwin",
            "--all-features",
            "--archive-file",
            str(out),
        ],
        check=False,
    ).returncode
    if returncode != 0:
        return returncode
    print(f"archive: {out.stat().st_size / (1024 * 1024):.0f}M -> {out}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
