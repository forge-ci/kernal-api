"""RED -> GREEN guard tests for ci/lint_stringly.py (STR-04..06)."""

from __future__ import annotations

import unittest

from ci import lint_stringly


class LintStringlyTests(unittest.TestCase):
    def test_red_to_green_stringly_rules(self) -> None:
        # RED: raw tag compare (STR001), closed-set dataclass str field (STR002),
        # Enum .value leak (STR003), Literal (STR004), StrEnum (STR005).
        bad = (
            "from dataclasses import dataclass\n"
            "from enum import Enum, StrEnum\n"
            "from typing import Literal\n"
            "class BadStr(StrEnum):\n"
            "    A = 'a'\n"
            "class Mode(Enum):\n"
            "    FAST = 'fast'\n"
            "@dataclass(frozen=True)\n"
            "class Rec:\n"
            "    mode: str\n"
            "T = Literal['fast', 'slow']\n"
            "def check(x: str) -> bool:\n"
            "    return x == 'fast' or Mode.FAST.value == x\n"
        )
        rules = {finding.rule for finding in lint_stringly.scan_text(bad)}
        self.assertTrue({"STR001", "STR002", "STR003", "STR004", "STR005"} <= rules, rules)

        # GREEN: plain Enum parsed at an edge function passes with 0 findings.
        good = (
            "from dataclasses import dataclass\n"
            "from enum import Enum\n"
            "class Mode(Enum):\n"
            "    FAST = 'fast'\n"
            "@dataclass(frozen=True)\n"
            "class Rec:\n"
            "    mode: Mode\n"
            "# stringly: edge\n"
            "def parse_mode(raw: str) -> Mode:\n"
            "    return Mode(raw)\n"
            "def is_fast(rec: Rec) -> bool:\n"
            "    return rec.mode is Mode.FAST\n"
        )
        self.assertEqual(lint_stringly.scan_text(good), [])

    def test_repo_stringly_baseline_is_clean(self) -> None:
        self.assertEqual(lint_stringly.main([]), 0)


if __name__ == "__main__":
    unittest.main()
