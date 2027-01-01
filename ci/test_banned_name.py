"""The banned-name lint catches new uses and keeps its exemptions narrow."""

from __future__ import annotations

import unittest

import tomllib

from ci.banned_name import ENGINE, EXEMPTIONS, NAME, ROOT, Exemption, Occurrence, scan, tracked_files


class BannedNameTests(unittest.TestCase):
    def violations(self, path: str, data: bytes) -> tuple[Occurrence, ...]:
        return scan({path: data}, EXEMPTIONS).violations

    def test_a_new_use_is_caught_in_any_case_and_any_kind_of_file(self) -> None:
        for spelling in (NAME, NAME.upper(), NAME.capitalize()):
            for path in ("src/lib.rs", "Cargo.toml", "Cargo.lock", "docs/lsm-store.md", "tests/fixtures/x.bin"):
                with self.subTest(path=path, spelling=spelling):
                    found = self.violations(path, b"first\n\0\xff use " + spelling + b"_x;\n")
                    self.assertEqual([(item.path, item.line_number) for item in found], [(path, 2)])

    def test_a_path_is_caught(self) -> None:
        for name in (NAME.decode(), NAME.decode().upper()):
            self.assertEqual(len(self.violations(f"src/{name}_store.rs", b"")), 1)

    def test_the_vendored_source_is_not_exempt_beyond_its_copyright_line(self) -> None:
        header = b"// Copyright (c) 2024-present, " + NAME + b"-rs"
        path = f"{ENGINE}db.rs"
        self.assertEqual(self.violations(path, header + b"\n"), ())
        self.assertEqual(len(self.violations(path, header + b" and more\n")), 1)
        self.assertEqual(len(self.violations(path, b"use " + NAME + b"::Database;\n")), 1)
        self.assertEqual(len(self.violations("src/lib.rs", header + b"\n")), 1)

    def test_an_exemption_without_a_use_is_reported(self) -> None:
        stale = Exemption("docs/old.md", "gone")
        self.assertEqual(scan({"docs/old.md": b"nothing"}, (stale,)).unused, (stale,))

    def test_this_repository_is_clean(self) -> None:
        report = scan(tracked_files(ROOT), EXEMPTIONS)
        self.assertEqual(report.violations, ())
        self.assertEqual(report.unused, ())

    def test_the_lint_runs_it(self) -> None:
        manifest = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
        extra = manifest["workspace"]["metadata"]["soldr"]["lint"]["extra"]
        self.assertIn(["python3", "ci/banned_name.py"], extra)


if __name__ == "__main__":
    unittest.main()
