#!/usr/bin/env python3
"""Debug-symbol sidecars for every native binary a release ships (REL-009, #649).

Each shipped binary and target gets ``<name>-v<version>-<triple>-symbols.tar.zst``:

* Linux ``kernal-symbolize``: a post-link split of the fully linked binary
  (``objcopy --only-keep-debug``, ``strip --strip-debug``,
  ``objcopy --add-gnu-debuglink``), so the sidecar holds every crate's DWARF,
  std and C dependencies included. ``[profile.release]`` keeps
  ``split-debuginfo = "off"`` for exactly this reason (forge-ci/soldr
  docs/DEBUG_SIDECARS.md).
* macOS ``kernal-symbolize``: the ``.dSYM`` bundle that
  ``split-debuginfo = "packed"`` (set per target by release.yml) produces.
* Windows ``kernal-symbolize.exe``: the ``kernal_symbolize.pdb`` MSVC writes.
* ConPTY ``conpty.dll``/``OpenConsole.exe`` (vendored Microsoft builds): their
  PDBs from Microsoft's public symbol server, matched by the image's CodeView
  GUID and age.

A missing sidecar is an error, never a skip. ``check DIR`` writes
``SHA256SUMS`` over the release assets and fails when any expected sidecar is
absent.

``worker --target T --binary PATH --out DIR``  split/collect one worker's symbols
``conpty --out DIR``                           fetch and pack the ConPTY PDBs
``dsymutil-path``                              print a directory holding dsymutil
``check DIR``                                  require every sidecar, write SHA256SUMS
``registry-check DIR``                         fail if a wheel/sdist/crate holds symbols
"""

from __future__ import annotations

import argparse
import glob
import hashlib
import os
import re
import shlex
import shutil
import struct
import subprocess
import sys
import time
import urllib.error
import urllib.request
import uuid
from collections.abc import Callable, Iterable

try:
    from ci import _env
    from ci._env import EnvKey
except ImportError:  # run as a script: ci/ is sys.path[0]
    import _env
    from _env import EnvKey
from dataclasses import dataclass
from pathlib import Path

try:
    from ci import build_conpty_assets
except ImportError:  # run as a script: ci/ is sys.path[0]
    import build_conpty_assets

REPO = Path(__file__).resolve().parent.parent
WORKER = "kernal-symbolize"
# Mirrors release.yml's symbolizer-workers matrix.
WORKER_TARGETS = (
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc",
    "aarch64-pc-windows-msvc",
)
CONPTY = "conpty-sidecar"
# build_conpty_assets.ARCHES -> the Windows triple each archive serves.
CONPTY_TRIPLES = {"x64": "x86_64-pc-windows-msvc", "arm64": "aarch64-pc-windows-msvc", "x86": "i686-pc-windows-msvc"}
SYMBOL_SERVER = "https://msdl.microsoft.com/download/symbols"
SUMS = "SHA256SUMS"


class SymbolError(RuntimeError):
    """A sidecar cannot be produced, or one is missing."""


@dataclass(frozen=True)
class Binutils:
    objcopy: str
    strip: str


@dataclass(frozen=True)
class CodeView:
    pdb_name: str
    guid: uuid.UUID
    age: int

    @property
    def symbol_path(self) -> str:
        key = f"{self.guid.hex.upper()}{self.age:X}"
        return f"{self.pdb_name}/{key}/{self.pdb_name}"


def symbols_asset_name(name: str, version: str, triple: str) -> str:
    return f"{name}-v{version}-{triple}-symbols.tar.zst"


def expected_symbol_assets(version: str) -> list[str]:
    workers = [symbols_asset_name(WORKER, version, triple) for triple in WORKER_TARGETS]
    conpty_assets = [symbols_asset_name(CONPTY, version, triple) for triple in CONPTY_TRIPLES.values()]
    return workers + conpty_assets


def manifest_version() -> str:
    match = re.search(r'(?m)^version = "([^"]*)"', (REPO / "Cargo.toml").read_text(encoding="utf-8"))
    if not match:
        raise SymbolError("Cargo.toml has no package version")
    return match.group(1)


def run_tool(args: list[str]) -> None:
    print("+ " + shlex.join(args), flush=True)
    if subprocess.run(args, check=False).returncode != 0:
        raise SymbolError(f"{args[0]} failed: {shlex.join(args)}")


def llvm_search_dirs() -> list[Path]:
    """Ubuntu's versioned LLVM installs, newest first, then rustup's llvm-tools."""
    dirs = sorted((Path(p) for p in glob.glob("/usr/lib/llvm-*/bin")), key=lambda p: p.parent.name, reverse=True)
    rustup = _env.get(EnvKey.RUSTUP_HOME) or str(Path.home() / ".rustup")
    dirs += [Path(p) for p in sorted(glob.glob(f"{rustup}/toolchains/*/lib/rustlib/*/bin"))]
    return dirs


def find_tool(name: str, which: Callable[[str], str | None], llvm_dirs: Iterable[Path]) -> str | None:
    found = which(name)
    if found:
        return found
    for directory in llvm_dirs:
        candidate = directory / name
        if candidate.is_file():
            return str(candidate)
    return None


def select_binutils(
    target: str,
    *,
    host: str | None = None,
    which: Callable[[str], str | None] = shutil.which,
    llvm_dirs: Iterable[Path] | None = None,
) -> Binutils:
    """LLVM binutils read every target; host GNU binutils only the host's own."""
    dirs = list(llvm_search_dirs() if llvm_dirs is None else llvm_dirs)
    objcopy = find_tool("llvm-objcopy", which, dirs)
    strip_tool = find_tool("llvm-strip", which, dirs)
    if objcopy and strip_tool:
        return Binutils(objcopy, strip_tool)
    machine = host or os.uname().machine
    if target.startswith(f"{machine}-"):
        gnu_objcopy, gnu_strip = which("objcopy"), which("strip")
        if gnu_objcopy and gnu_strip:
            return Binutils(gnu_objcopy, gnu_strip)
    raise SymbolError(f"no llvm-objcopy/llvm-strip found for {target}; host GNU binutils cannot read it")


def split_elf(binary: Path, debug: Path, tools: Binutils, *, runner: Callable[[list[str]], None] = run_tool) -> None:
    runner([tools.objcopy, "--only-keep-debug", str(binary), str(debug)])
    runner([tools.strip, "--strip-debug", str(binary)])
    runner([tools.objcopy, f"--add-gnu-debuglink={debug}", str(binary)])


def collect_worker_symbols(target: str, release_dir: Path, stage: Path, binary: Path | None = None) -> Path:
    """Stage one worker's sidecar contents into ``stage``; Linux strips ``binary`` in place."""
    shutil.rmtree(stage, ignore_errors=True)
    stage.mkdir(parents=True)
    if "-linux-" in target:
        if binary is None or not binary.is_file():
            raise SymbolError(f"staged Linux binary {binary} is missing")
        debug = binary.with_name(binary.name + ".debug")
        split_elf(binary, debug, select_binutils(target))
        shutil.move(str(debug), stage / debug.name)
    elif "-apple-" in target:
        dsym = release_dir / f"{WORKER}.dSYM"
        if not dsym.is_dir():
            raise SymbolError(f'{dsym} is missing: build with split-debuginfo = "packed" and dsymutil on PATH')
        shutil.copytree(dsym, stage / dsym.name)
    elif "-windows-" in target:
        pdb = release_dir / f"{WORKER.replace('-', '_')}.pdb"
        if not pdb.is_file():
            raise SymbolError(f"{pdb} is missing: MSVC release builds must keep debug info")
        shutil.copy2(pdb, stage / pdb.name)
    else:
        raise SymbolError(f"no symbol sidecar rule for {target}")
    return stage


def pack_sidecar(stage: Path, archive: Path) -> Path:
    build_conpty_assets.pack(stage, archive, _env.get(EnvKey.SOURCE_DATE_EPOCH) or "0")
    shutil.rmtree(stage)
    print(f"wrote {archive} ({archive.stat().st_size} bytes)")
    return archive


def worker(target: str, binary: Path, out: Path) -> int:
    release_dir = REPO / "target" / target / "release"
    stage = collect_worker_symbols(target, release_dir, out / f"symbols-stage-{target}", binary)
    pack_sidecar(stage, out / symbols_asset_name(WORKER, manifest_version(), target))
    return 0


def codeview(image: bytes) -> CodeView:
    """The image's CodeView RSDS record: PDB name, GUID and age."""
    at = image.find(b"RSDS")
    end = image.find(b"\0", at + 24) if at >= 0 else -1
    if at < 0 or end < 0:
        raise SymbolError("image has no CodeView RSDS debug record")
    guid = uuid.UUID(bytes_le=image[at + 4 : at + 20])
    (age,) = struct.unpack("<I", image[at + 20 : at + 24])
    name = image[at + 24 : end].decode("utf-8").replace("\\", "/").rsplit("/", 1)[-1]
    return CodeView(pdb_name=name, guid=guid, age=age)


def verify_pdb(record: CodeView, pdb: bytes) -> None:
    if not pdb.startswith(b"Microsoft C/C++ MSF 7.00") or record.guid.bytes_le not in pdb:
        raise SymbolError(f"{record.pdb_name} does not carry the image's GUID {record.guid}")


def fetch(url: str) -> bytes:
    for attempt in range(3):
        try:
            with urllib.request.urlopen(url, timeout=120) as response:
                return response.read()
        except (urllib.error.URLError, TimeoutError) as error:
            if attempt == 2:
                raise SymbolError(f"fetching {url} failed: {error}") from error
            time.sleep(5 * (attempt + 1))
    raise AssertionError("unreachable")


def conpty(out: Path, fetcher: Callable[[str], bytes] = fetch) -> int:
    version = manifest_version()
    for arch, triple in CONPTY_TRIPLES.items():
        stage = out / f"symbols-stage-{arch}"
        shutil.rmtree(stage, ignore_errors=True)
        stage.mkdir(parents=True)
        for name in build_conpty_assets.INPUTS:
            image = REPO / "vendor" / "win32" / "conpty" / arch / name
            build_conpty_assets.check_input(image)
            record = codeview(image.read_bytes())
            pdb = fetcher(f"{SYMBOL_SERVER}/{record.symbol_path}")
            verify_pdb(record, pdb)
            (stage / record.pdb_name).write_bytes(pdb)
        pack_sidecar(stage, out / symbols_asset_name(CONPTY, version, triple))
    return 0


def dsymutil_path() -> int:
    tool = find_tool("dsymutil", shutil.which, llvm_search_dirs()) or find_tool(
        "llvm-dsymutil", shutil.which, llvm_search_dirs()
    )
    if tool is None:
        raise SymbolError("no dsymutil found: the macOS .dSYM sidecar cannot be built")
    directory = Path(tool).parent
    if Path(tool).name != "dsymutil":
        shim = REPO / "target" / "dsymutil-shim"
        shim.mkdir(parents=True, exist_ok=True)
        link = shim / "dsymutil"
        link.unlink(missing_ok=True)
        link.symlink_to(tool)
        directory = shim
    print(directory)
    return 0


def write_sha256sums(assets: Path, version: str) -> Path:
    """Fail on any missing sidecar, then list every asset's sha256."""
    missing = [name for name in expected_symbol_assets(version) if not (assets / name).is_file()]
    if missing:
        raise SymbolError("missing debug-symbol sidecars: " + ", ".join(missing))
    lines = [
        f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {path.name}\n"
        for path in sorted(assets.iterdir())
        if path.is_file() and path.name != SUMS
    ]
    sums = assets / SUMS
    sums.write_text("".join(lines), encoding="utf-8", newline="\n")
    return sums


# Owner rule (#649): registry packages ship stripped binaries and no symbol
# files; symbols live only in the GitHub release's sidecars.
SYMBOL_MEMBER = re.compile(r"(\.pdb|\.debug|\.dwp|\.dwo|-symbols\.tar\.zst)$|\.dSYM(/|$)", re.IGNORECASE)


def package_members(package: Path) -> list[str]:
    import tarfile
    import zipfile

    if package.suffix in (".whl", ".zip"):
        with zipfile.ZipFile(package) as archive:
            return archive.namelist()
    if package.name.endswith((".tar.gz", ".crate")):
        with tarfile.open(package, "r:gz") as archive:
            return archive.getnames()
    return []


def symbol_files_in_packages(directory: Path) -> list[str]:
    """Every symbol member of every wheel, sdist or crate in ``directory``."""
    return [
        f"{package.name}:{member}"
        for package in sorted(directory.iterdir())
        if package.is_file()
        for member in package_members(package)
        if SYMBOL_MEMBER.search(member)
    ]


def registry_check(directory: Path) -> int:
    found = symbol_files_in_packages(directory)
    if found:
        raise SymbolError("registry packages must carry no debug symbols: " + ", ".join(found))
    print(f"no debug symbols in {directory}")
    return 0


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=(__doc__ or "").splitlines()[0])
    sub = parser.add_subparsers(dest="command", required=True)
    one = sub.add_parser("worker")
    one.add_argument("--target", required=True)
    one.add_argument("--binary", type=Path, required=True)
    one.add_argument("--out", type=Path, required=True)
    sub.add_parser("conpty").add_argument("--out", type=Path, required=True)
    sub.add_parser("dsymutil-path")
    sub.add_parser("check").add_argument("directory", type=Path)
    sub.add_parser("registry-check").add_argument("directory", type=Path)
    args = parser.parse_args(argv)
    try:
        if args.command == "worker":
            return worker(args.target, args.binary, args.out)
        if args.command == "conpty":
            return conpty(args.out)
        if args.command == "dsymutil-path":
            return dsymutil_path()
        if args.command == "registry-check":
            return registry_check(args.directory)
        print(f"wrote {write_sha256sums(args.directory, manifest_version())}")
        return 0
    except SymbolError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
