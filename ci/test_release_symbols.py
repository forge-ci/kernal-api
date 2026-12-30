"""REL-009: every shipped native binary has a debug-symbol sidecar (#649)."""

from __future__ import annotations

import hashlib
import re
import struct
import tempfile
import unittest
import uuid
from pathlib import Path

import tomllib

try:
    from ci import release_symbols
except ImportError:  # run as a script: ci/ is sys.path[0]
    import release_symbols

ROOT = Path(__file__).resolve().parents[1]


def fake_pe(pdb_name: str, guid: uuid.UUID, age: int) -> bytes:
    """Bytes carrying exactly one CodeView RSDS record, like a real PE image."""
    record = b"RSDS" + guid.bytes_le + struct.pack("<I", age) + pdb_name.encode() + b"\0"
    return b"MZ" + b"\0" * 62 + record + b"\0" * 16


class Names(unittest.TestCase):
    def test_symbols_asset_name(self) -> None:
        self.assertEqual(
            release_symbols.symbols_asset_name("kernal-symbolize", "0.1.42", "x86_64-unknown-linux-gnu"),
            "kernal-symbolize-v0.1.42-x86_64-unknown-linux-gnu-symbols.tar.zst",
        )

    def test_every_shipped_binary_has_an_expected_sidecar(self) -> None:
        expected = release_symbols.expected_symbol_assets("0.1.42")
        self.assertEqual(len(expected), len(release_symbols.WORKER_TARGETS) + len(release_symbols.CONPTY_TRIPLES))
        self.assertIn("conpty-sidecar-v0.1.42-aarch64-pc-windows-msvc-symbols.tar.zst", expected)
        self.assertIn("kernal-symbolize-v0.1.42-aarch64-apple-darwin-symbols.tar.zst", expected)


class LinuxSplit(unittest.TestCase):
    def test_post_link_split_runs_objcopy_strip_debuglink_in_order(self) -> None:
        calls: list[list[str]] = []
        tools = release_symbols.Binutils(objcopy="llvm-objcopy", strip="llvm-strip")
        release_symbols.split_elf(Path("bin/k"), Path("sym/k.debug"), tools, runner=calls.append)
        self.assertEqual(
            calls,
            [
                ["llvm-objcopy", "--only-keep-debug", "bin/k", "sym/k.debug"],
                ["llvm-strip", "--strip-debug", "bin/k"],
                ["llvm-objcopy", "--add-gnu-debuglink=sym/k.debug", "bin/k"],
            ],
        )

    def test_cross_target_never_falls_back_to_host_gnu_binutils(self) -> None:
        found = {"objcopy": "/usr/bin/objcopy", "strip": "/usr/bin/strip"}
        with self.assertRaises(release_symbols.SymbolError):
            release_symbols.select_binutils("aarch64-unknown-linux-gnu", host="x86_64", which=found.get, llvm_dirs=())
        native = release_symbols.select_binutils(
            "x86_64-unknown-linux-gnu", host="x86_64", which=found.get, llvm_dirs=()
        )
        self.assertEqual(native, release_symbols.Binutils("/usr/bin/objcopy", "/usr/bin/strip"))


class WorkerSidecars(unittest.TestCase):
    def test_missing_platform_sidecar_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            release = Path(tmp)
            (release / "kernal-symbolize.exe").write_bytes(b"MZ")
            with self.assertRaisesRegex(release_symbols.SymbolError, "kernal_symbolize.pdb"):
                release_symbols.collect_worker_symbols("x86_64-pc-windows-msvc", release, release / "stage")
            (release / "kernal-symbolize").write_bytes(b"\x7fELF")
            with self.assertRaisesRegex(release_symbols.SymbolError, "dSYM"):
                release_symbols.collect_worker_symbols("aarch64-apple-darwin", release, release / "stage")

    def test_windows_and_macos_sidecars_are_staged(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            release = Path(tmp)
            (release / "kernal_symbolize.pdb").write_bytes(b"pdb")
            stage = release_symbols.collect_worker_symbols("x86_64-pc-windows-msvc", release, release / "w")
            self.assertEqual((stage / "kernal_symbolize.pdb").read_bytes(), b"pdb")
            dwarf = release / "kernal-symbolize.dSYM/Contents/Resources/DWARF"
            dwarf.mkdir(parents=True)
            (dwarf / "kernal-symbolize").write_bytes(b"dwarf")
            stage = release_symbols.collect_worker_symbols("x86_64-apple-darwin", release, release / "m")
            self.assertTrue((stage / "kernal-symbolize.dSYM/Contents/Resources/DWARF/kernal-symbolize").is_file())


class ConptySymbols(unittest.TestCase):
    def test_codeview_record_and_symbol_server_path(self) -> None:
        guid = uuid.UUID("09b1f53f-9639-4d86-ac5b-4e57a23d7382")
        record = release_symbols.codeview(fake_pe("C:\\__w\\1\\s\\bin\\x64\\Release\\conpty.pdb", guid, 1))
        self.assertEqual(record.pdb_name, "conpty.pdb")
        self.assertEqual(record.symbol_path, "conpty.pdb/09B1F53F96394D86AC5B4E57A23D73821/conpty.pdb")

    def test_pdb_must_carry_the_image_guid(self) -> None:
        guid = uuid.uuid4()
        record = release_symbols.codeview(fake_pe("x.pdb", guid, 2))
        release_symbols.verify_pdb(record, b"Microsoft C/C++ MSF 7.00" + guid.bytes_le + b"rest")
        with self.assertRaises(release_symbols.SymbolError):
            release_symbols.verify_pdb(record, b"Microsoft C/C++ MSF 7.00" + uuid.uuid4().bytes_le)
        with self.assertRaises(release_symbols.SymbolError):
            release_symbols.codeview(b"MZ no debug directory")


class Checksums(unittest.TestCase):
    def test_sha256sums_lists_every_asset_and_requires_every_sidecar(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            assets = Path(tmp)
            for name in release_symbols.expected_symbol_assets("1.2.3"):
                (assets / name).write_bytes(name.encode())
            (assets / "kernal-symbolize-x86_64-unknown-linux-gnu").write_bytes(b"bin")
            sums = release_symbols.write_sha256sums(assets, "1.2.3")
            lines = sums.read_text(encoding="utf-8").splitlines()
            digest = hashlib.sha256(b"bin").hexdigest()
            self.assertIn(f"{digest}  kernal-symbolize-x86_64-unknown-linux-gnu", lines)
            self.assertEqual(len(lines), len(release_symbols.expected_symbol_assets("1.2.3")) + 1)
            sums.unlink()
            missing = release_symbols.expected_symbol_assets("1.2.3")[0]
            (assets / missing).unlink()
            with self.assertRaisesRegex(release_symbols.SymbolError, missing):
                release_symbols.write_sha256sums(assets, "1.2.3")


class Wiring(unittest.TestCase):
    def test_release_profile_keeps_line_tables_and_does_not_strip(self) -> None:
        profile = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["profile"]["release"]
        self.assertIn(profile["debug"], ("line-tables-only", "limited", "full", 1, 2, True))
        self.assertIn(profile.get("strip", "none"), ("none", False))
        self.assertEqual(profile["split-debuginfo"], "off")

    def test_release_workflow_stages_and_checks_sidecars(self) -> None:
        workflow = (ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8")
        self.assertIn("CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO: ${{ matrix.split_debuginfo }}", workflow)
        self.assertEqual(workflow.count("split_debuginfo: packed"), 2)
        self.assertEqual(workflow.count('split_debuginfo: "off"'), 4)
        # zccache does not uplift the Apple .dSYM (release run 46268758422).
        self.assertIn("ZCCACHE_DISABLE: ${{ contains(matrix.target, 'apple') && '1' || '0' }}", workflow)
        self.assertIn("python3 ci/release_symbols.py worker", workflow)
        matrix = re.findall(r"(?m)^\s+- target: (\S+)$", workflow)
        self.assertEqual(sorted(matrix), sorted(release_symbols.WORKER_TARGETS))
        self.assertIn("python3 ci/release_symbols.py conpty", workflow)
        self.assertIn("python3 ci/release_symbols.py check", workflow)
        self.assertIn("release_symbols.write_sha256sums", (ROOT / "ci/release_steps.py").read_text(encoding="utf-8"))


class RegistryPackagesCarryNoSymbols(unittest.TestCase):
    """Owner rule: wheels, sdists and crates ship stripped, with no symbol files."""

    def _write(self, directory: Path) -> None:
        import tarfile
        import zipfile

        with zipfile.ZipFile(directory / "kernal_api-0.1.42-py3-none-any.whl", "w") as wheel:
            wheel.writestr("kernal_api/__init__.py", "")
        source = directory / "lib.rs"
        source.write_text("", encoding="utf-8")
        with tarfile.open(directory / "kernal-api-0.1.42.crate", "w:gz") as crate:
            crate.add(source, "kernal-api-0.1.42/src/lib.rs")
        source.unlink()

    def test_clean_packages_pass(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            self._write(directory)
            self.assertEqual(release_symbols.symbol_files_in_packages(directory), [])

    def test_symbol_members_are_reported(self) -> None:
        import zipfile

        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            self._write(directory)
            with zipfile.ZipFile(directory / "kernal_api-0.1.42-py3-none-win_amd64.whl", "w") as wheel:
                wheel.writestr("kernal_api/kernal_symbolize.pdb", "x")
                wheel.writestr("kernal_api/kernal-symbolize.dSYM/Contents/Info.plist", "x")
                wheel.writestr("kernal_api/kernal-symbolize.debug", "x")
                wheel.writestr("kernal_api/x-symbols.tar.zst", "x")
            found = release_symbols.symbol_files_in_packages(directory)
            self.assertEqual(len(found), 4, found)
            self.assertEqual(release_symbols.main(["registry-check", str(directory)]), 1)

    def test_release_runs_the_registry_check(self) -> None:
        workflow = (ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8")
        self.assertIn("python3 ci/release_symbols.py registry-check registry-packages", workflow)


if __name__ == "__main__":
    unittest.main()
