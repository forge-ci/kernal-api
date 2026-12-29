#!/usr/bin/env -S uv run --no-project --script
"""All-thread stack dump of a stuck process and its descendants (#617).

Usage: ``ci/hang_dump.py <pid> [label]`` (Linux).

Prints the process tree, each process's kernel wait channel and open fds, then
``gdb -batch -ex 'thread apply all bt'`` for every process (``eu-stack`` when
gdb is absent). The dump goes to stderr and to
``$KERNAL_API_SCREENSHOT_PROOF_DIR`` (uploaded as the screenshot-diagnostics
artifact), falling back to ``$RUNNER_TEMP``. Attaching needs ptrace rights: CI
sets ``kernel.yama.ptrace_scope=0`` so the runner may be dumped from its own
child. Diagnostic only: every failure is reported and the exit status is 0, so
the caller still kills and fails the proof.
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

try:
    from ci import _env
    from ci._env import EnvKey
except ImportError:  # run as a script: ci/ is sys.path[0]
    import _env
    from _env import EnvKey

STACK_BUDGET = 90


def children() -> dict[int, list[int]]:
    tree: dict[int, list[int]] = {}
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        try:
            stat = (entry / "stat").read_text()
        except OSError:
            continue
        parent = int(stat.rsplit(")", 1)[1].split()[1])
        tree.setdefault(parent, []).append(int(entry.name))
    return tree


def descendants(root: int) -> list[int]:
    """``root`` and its live descendants, without this dumper's own subtree."""
    # The runner spawns `uv`, which spawns this interpreter: prune both.
    excluded = {os.getpid(), os.getppid()}
    tree, found, queue = children(), [], [root]
    while queue:
        pid = queue.pop(0)
        found.append(pid)
        queue.extend(child for child in sorted(tree.get(pid, [])) if child not in excluded)
    return found


def read(path: Path) -> str:
    try:
        return path.read_text(errors="replace")
    except OSError as error:
        return f"<{error.strerror}>"


def describe(pid: int) -> str:
    proc = Path(f"/proc/{pid}")
    lines = [
        f"==== pid {pid}: {read(proc / 'cmdline').replace(chr(0), ' ').strip()}",
        f"wchan: {read(proc / 'wchan')}",
        "-- open fds",
    ]
    try:
        fds = sorted((proc / "fd").iterdir(), key=lambda fd: int(fd.name))
    except OSError as error:
        fds = []
        lines.append(f"<{error.strerror}>")
    for fd in fds:
        try:
            lines.append(f"{fd.name} -> {os.readlink(fd)}")
        except OSError as error:
            lines.append(f"{fd.name} -> <{error.strerror}>")
    return "\n".join(lines)


def stacks(pid: int) -> str:
    if shutil.which("gdb"):
        command = ["gdb", "-p", str(pid), "-batch", "-nx", "-q", "-ex", "set pagination off"]
        command += ["-ex", "thread apply all bt"]
    elif shutil.which("eu-stack"):
        command = ["eu-stack", "-p", str(pid)]
    else:
        return "neither gdb nor eu-stack is installed"
    try:
        done = subprocess.run(
            command,
            check=False,
            text=True,
            encoding="utf-8",
            errors="replace",
            capture_output=True,
            timeout=STACK_BUDGET,
        )
    except subprocess.TimeoutExpired:
        return f"{command[0]} exceeded {STACK_BUDGET}s"
    return "\n".join(line for line in (done.stdout + done.stderr).splitlines() if not line.startswith("[New LWP"))


def dump(root: int, label: str) -> str:
    pids = descendants(root)
    when = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    parts = [f"==== kernal-hang-dump label={label} root={root} at {when} (#617)", "==== process tree"]
    tree = subprocess.run(
        ["ps", "-o", "pid,ppid,pgid,sid,stat,etime,wchan:32,args", "-p", ",".join(map(str, pids))],
        check=False,
        text=True,
        encoding="utf-8",
        errors="replace",
        capture_output=True,
    )
    parts.append(tree.stdout + tree.stderr)
    parts.extend(describe(pid) for pid in pids)
    for pid in pids:
        parts.append(f"==== stacks of pid {pid}")
        parts.append(stacks(pid))
    parts.append(f"==== end kernal-hang-dump root={root}")
    return "\n".join(parts) + "\n"


def main(argv: list[str]) -> int:
    if not argv or not argv[0].isdigit():
        print("usage: hang_dump.py <pid> [label]", file=sys.stderr)
        return 0
    root, label = int(argv[0]), (argv[1] if len(argv) > 1 else "hang")
    text = dump(root, label)
    sys.stderr.write(text)
    directory = Path(
        _env.get(EnvKey.KERNAL_API_SCREENSHOT_PROOF_DIR) or _env.get(EnvKey.RUNNER_TEMP) or tempfile.gettempdir()
    )
    try:
        directory.mkdir(parents=True, exist_ok=True)
        out = directory / f"hang-dump-{label}-{root}-{int(time.time())}.txt"
        out.write_text(text, encoding="utf-8")
        print(f"kernal-hang-dump written to {out}", file=sys.stderr)
    except OSError as error:
        print(f"kernal-hang-dump could not write a file: {error}", file=sys.stderr)
    sys.stderr.flush()
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
