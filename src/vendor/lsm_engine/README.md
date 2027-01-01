# Vendored LSM-tree engine

The private backend of the `lsm-store` feature. `src/lsm_store.rs` is the
public facade; nothing here is public.

## Origin

- Project: fjall, an embeddable log-structured storage engine by the fjall-rs authors
- Upstream: <https://github.com/fjall-rs/fjall>, based on release 3.1.12
- Imported from: <https://github.com/zackees/fjall>
- Revision: `a7e2237b65495a7cacfb0a1638cdce39abae6a49`
- Licence: MIT OR Apache-2.0; see `LICENSE-MIT` and `LICENSE-APACHE`

The revision adds these fixes to the release: the worker queue no longer
deadlocks during memtable rotation, recovery memory is bounded, sealed journals
with equal sequence numbers are replayed, large batches are streamed during
recovery, and journal values can be limited in size.

## Local changes

Do not edit the sources freely. `ci/import_lsm_engine.py` generates this
directory from a checkout of that revision, and its `check` command reports any
difference. It applies, in order:

1. Mechanical rules. The crate becomes a module, so `crate::` paths gain the
   module name and re-exports of `lsm-tree` become crate-private. The project's
   name is replaced in identifiers, comments, messages and test names, except in
   copyright headers. Doc examples are not compiled. Time limits
   in tests, which only end a hang, are 120 seconds. The origin's `tests/`
   become unit tests in `integration_tests/`, without three that cannot run here.
2. `ci/lsm_engine.patch`, the edits made by hand. Host-specific code moves to
   `src/platform_*/lsm_store.rs`, the crate-level lint settings give way to ours,
   and test helpers replace two development dependencies.

Nothing that reaches the disk is changed.

## Updating

Change the revision above, then run
`uv run --no-project ci/import_lsm_engine.py import <checkout>`. The script's
docstring says what to do when the patch no longer applies.
