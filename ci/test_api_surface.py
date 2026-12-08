"""Unit tests proving the public API surface lint catches breaking changes (RED -> GREEN)."""

from __future__ import annotations

import copy
import unittest
from typing import Any

from ci import check_api_surface as api


def _sample_doc() -> dict[str, Any]:
    return {
        "root": 0,
        "paths": {
            "0": {"crate_id": 0, "path": ["kernal_api"], "kind": "module"},
            "1": {"crate_id": 0, "path": ["kernal_api", "private_mod", "Client"], "kind": "struct"},
            "2": {"crate_id": 0, "path": ["kernal_api", "Status"], "kind": "enum"},
            "100": {"crate_id": 1, "path": ["core", "result", "Result"], "kind": "enum"},
            "101": {"crate_id": 1, "path": ["core", "fmt", "Debug"], "kind": "trait"},
            "102": {"crate_id": 1, "path": ["core", "marker", "Send"], "kind": "trait"},
        },
        "index": {
            "0": {
                "id": 0,
                "name": "kernal_api",
                "attrs": [],
                "inner": {"module": {"is_crate": True, "items": [10, 2, 3]}},
            },
            "10": {
                "id": 10,
                "name": None,
                "attrs": [],
                "inner": {"use": {"source": "private_mod::Client", "name": "Client", "id": 1, "is_glob": False}},
            },
            "1": {
                "id": 1,
                "name": "Client",
                "attrs": [],
                "inner": {
                    "struct": {
                        "kind": {"plain": {"fields": [11], "has_stripped_fields": True}},
                        "generics": {"params": [], "where_predicates": []},
                        "impls": [12, 13, 14],
                    }
                },
            },
            "11": {
                "id": 11,
                "name": "timeout_ms",
                "attrs": [],
                "inner": {"struct_field": {"primitive": "u64"}},
            },
            "12": {
                "id": 12,
                "name": None,
                "attrs": [],
                "inner": {
                    "impl": {
                        "is_unsafe": False,
                        "generics": {"params": [], "where_predicates": []},
                        "trait": None,
                        "for": {"resolved_path": {"path": "Client", "id": 1, "args": None}},
                        "items": [15],
                        "is_negative": False,
                        "is_synthetic": False,
                        "blanket_impl": None,
                    }
                },
            },
            "15": {
                "id": 15,
                "name": "connect",
                "attrs": [],
                "inner": {
                    "function": {
                        "header": {"is_const": False, "is_unsafe": False, "is_async": True, "abi": "Rust"},
                        "generics": {"params": [], "where_predicates": []},
                        "sig": {
                            "inputs": [
                                [
                                    "self",
                                    {
                                        "borrowed_ref": {
                                            "lifetime": None,
                                            "is_mutable": False,
                                            "type": {"generic": "Self"},
                                        }
                                    },
                                ],
                                [
                                    "url",
                                    {
                                        "borrowed_ref": {
                                            "lifetime": None,
                                            "is_mutable": False,
                                            "type": {"primitive": "str"},
                                        }
                                    },
                                ],
                            ],
                            "output": {
                                "resolved_path": {
                                    "path": "Result",
                                    "id": 100,
                                    "args": {
                                        "angle_bracketed": {
                                            "args": [
                                                {"type": {"resolved_path": {"path": "Status", "id": 2, "args": None}}},
                                                {"type": {"primitive": "u32"}},
                                            ],
                                            "constraints": [],
                                        }
                                    },
                                }
                            },
                            "is_c_variadic": False,
                        },
                    }
                },
            },
            "13": {
                "id": 13,
                "name": None,
                "attrs": [],
                "inner": {
                    "impl": {
                        "is_unsafe": False,
                        "generics": {"params": [], "where_predicates": []},
                        "trait": {"path": "Debug", "id": 101, "args": None},
                        "for": {"resolved_path": {"path": "Client", "id": 1, "args": None}},
                        "items": [],
                        "is_negative": False,
                        "is_synthetic": False,
                        "blanket_impl": None,
                    }
                },
            },
            "14": {
                "id": 14,
                "name": None,
                "attrs": [],
                "inner": {
                    "impl": {
                        "is_unsafe": False,
                        "generics": {"params": [], "where_predicates": []},
                        "trait": {"path": "Send", "id": 102, "args": None},
                        "for": {"resolved_path": {"path": "Client", "id": 1, "args": None}},
                        "items": [],
                        "is_negative": False,
                        "is_synthetic": True,
                        "blanket_impl": None,
                    }
                },
            },
            "2": {
                "id": 2,
                "name": "Status",
                "attrs": [],
                "inner": {
                    "enum": {
                        "generics": {"params": [], "where_predicates": []},
                        "variants": [21, 22],
                        "impls": [],
                    }
                },
            },
            "21": {"id": 21, "name": "Ok", "attrs": [], "inner": {"variant": {"kind": "plain"}}},
            "22": {
                "id": 22,
                "name": "Failed",
                "attrs": [],
                "inner": {"variant": {"kind": {"tuple": [23]}}},
            },
            "23": {"id": 23, "name": None, "attrs": [], "inner": {"struct_field": {"primitive": "u16"}}},
            "3": {
                "id": 3,
                "name": "version",
                "attrs": [],
                "inner": {
                    "function": {
                        "header": {"is_const": True, "is_unsafe": False, "is_async": False, "abi": "Rust"},
                        "generics": {"params": [], "where_predicates": []},
                        "sig": {"inputs": [], "output": {"primitive": "u32"}, "is_c_variadic": False},
                    }
                },
            },
        },
    }


class ApiSurfaceLintTests(unittest.TestCase):
    def test_renders_complete_public_surface_and_ignores_private_reexport_origin(self):
        base = _sample_doc()
        lines = api.render_api_surface(base)
        self.assertIn("pub struct kernal_api::Client /* private fields */", lines)
        self.assertIn("pub field kernal_api::Client.timeout_ms: u64", lines)
        self.assertIn(
            "pub async fn kernal_api::Client::connect(self: &Self, url: &str) -> core::result::Result<kernal_api::Status, u32>",
            lines,
        )
        self.assertIn("impl core::fmt::Debug for kernal_api::Client", lines)
        self.assertIn("auto impl Send for kernal_api::Client", lines)
        self.assertIn("pub enum kernal_api::Status", lines)
        self.assertIn("pub variant kernal_api::Status::Ok", lines)
        self.assertIn("pub variant kernal_api::Status::Failed(u16)", lines)
        self.assertIn("pub const fn kernal_api::version() -> u32", lines)

        # Moving the private defining module does not alter the public API surface.
        moved = copy.deepcopy(base)
        moved["paths"]["1"]["path"] = ["kernal_api", "renamed_internal_backend", "Client"]
        moved["index"]["10"]["inner"]["use"]["source"] = "renamed_internal_backend::Client"
        self.assertEqual(api.diff_surfaces(lines, api.render_api_surface(moved), "test"), [])

    def test_detects_method_signature_change(self):
        base_lines = api.render_api_surface(_sample_doc())
        mutated = _sample_doc()
        mutated["index"]["15"]["inner"]["function"]["header"]["is_async"] = False
        diff = api.diff_surfaces(base_lines, api.render_api_surface(mutated), "test")
        self.assertTrue(diff)
        self.assertTrue(any("-pub async fn kernal_api::Client::connect" in line for line in diff))

    def test_detects_dropped_auto_trait_send(self):
        base_lines = api.render_api_surface(_sample_doc())
        mutated = _sample_doc()
        mutated["index"]["14"]["inner"]["impl"]["is_negative"] = True
        diff = api.diff_surfaces(base_lines, api.render_api_surface(mutated), "test")
        self.assertTrue(any("-auto impl Send for kernal_api::Client" in line for line in diff))
        self.assertTrue(any("+auto impl !Send for kernal_api::Client" in line for line in diff))

    def test_detects_removed_variant_and_added_non_exhaustive(self):
        base_lines = api.render_api_surface(_sample_doc())
        mutated = _sample_doc()
        mutated["index"]["2"]["inner"]["enum"]["variants"] = [21]
        mutated["index"]["2"]["attrs"] = ["non_exhaustive"]
        diff = api.diff_surfaces(base_lines, api.render_api_surface(mutated), "test")
        self.assertTrue(any("-pub variant kernal_api::Status::Failed(u16)" in line for line in diff))
        self.assertTrue(any("+pub enum kernal_api::Status #[non_exhaustive]" in line for line in diff))

    def test_detects_public_field_type_change(self):
        base_lines = api.render_api_surface(_sample_doc())
        mutated = _sample_doc()
        mutated["index"]["11"]["inner"]["struct_field"] = {"primitive": "u32"}
        diff = api.diff_surfaces(base_lines, api.render_api_surface(mutated), "test")
        self.assertTrue(any("-pub field kernal_api::Client.timeout_ms: u64" in line for line in diff))
        self.assertTrue(any("+pub field kernal_api::Client.timeout_ms: u32" in line for line in diff))


if __name__ == "__main__":
    unittest.main()
