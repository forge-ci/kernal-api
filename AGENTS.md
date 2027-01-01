# Agent instructions

- Ordinary PRs run minimal CI; the `ci-test` PR label adds extended tests, and
  `ci-full` runs the complete platform matrix. Merge-queue runs and pushes to
  `main` run the Linux-only `test` tier and Dylints; the full matrix (hosted
  macOS) and Full coverage run only on an exact-SHA dispatch or `ci-full`. Apply
  `ci-full` to platform-, target-, ABI-, or toolchain-sensitive PRs. A release
  must pass full CI on its exact candidate SHA before any tag or publication;
  use the explicit release workflow, never a direct tag or version-bump trigger.
  See the [fleet CI contract](https://github.com/zackees/soldr/issues/3345).
- Route Rust toolchain commands through `soldr`, for example
  `soldr cargo test --all-features` and `soldr lint`.
- **Linting (`soldr lint` only, `GEN-039`/`GATE-020`):** ALL Rust, Python, and
  shell linting MUST run exclusively through `soldr lint` (declared in
  `[workspace.metadata.soldr.lint]`) — never invoke standalone `ruff`,
  `pyrighter`, `shellcheck`, `cargo clippy`, or `cargo fmt`. Warm lint SLA
  is `< 120s` (`~12s` target), backed by client-side `zccache fp` fingerprint
  caching (`< 1s` on unchanged inputs):
  - Full local lint (cached in `.cache/soldr-lint-fp.json`):
    `uv run --no-project python ci/soldr_lint_cached.py` (pass `--no-cache` to
    bypass `zccache fp`, or run `soldr lint --host-only --check --locked --all-features`).
  - Python-only local lint (cached in `.cache/soldr-py-lint-fp.json`):
    `uv run --no-project python ci/py_lint.py` (pass `--no-cache` to bypass, or
    run `soldr lint python --check`).
- Route Python tools through `uv run --no-project`; never invoke `python` or
  `python3` directly. Build packages with `uv build --clear` so a prior
  namespace-reservation artifact cannot enter a release directory.
- Rust 1.95.0 is the MSRV. Builds, Clippy, Dylint and tests use the nightly in
  `rust-toolchain.toml`, which must equal every `dylints/*/rust-toolchain.toml`.
  Unstable features are rejected, and the release workflow compiles the crate on
  the MSRV. Python support starts at 3.10.
- Support Linux, macOS, and Windows on x86-64 and ARM64.
- Keep heavyweight facilities feature-gated. `default = []` must remain a
  useful async process/host HAL without profiling dependencies.
- Add an integration test as a module of an existing category in `tests/`, not
  as a new top-level file. Every top-level `tests/*.rs` is its own linked
  binary that statically links this crate's whole graph -- Wasmtime, Cranelift,
  Tauri and all -- so one per file costs about 180 MB and a full link each.
  Sixty of them made a 1.7 GB test archive; the nine categories
  (`tests/<category>/main.rs` declaring each file as a module) make it 619 MB
  and eleven links. Test IDs are `<category>::<module>::<test>`, so a
  `--exact` filter or a test that re-execs itself by name carries the module
  prefix. A file keeps its own `#![cfg(feature = "...")]`, which is what lets a
  category compile under any feature subset; do not reach for
  `required-features` on the category target. A new top-level test file needs a
  stated reason. Today: `wasm_tauri_screenshot` and `wasm_worker_containment`,
  which `ci/native_proof.py` ships to native hosts by target name, and
  `allocator_heap_profile`, which starts the process-global heap profiler while
  another test asserts it is dormant. Process-global, one-way state is the
  standing reason a test earns its own binary -- sharing one made those two
  order-dependent, and nextest hid it by running every test in its own process
  while `cargo test` failed. This mirrors soldr#2934.
- Follow the target graph in [ARCHITECTURE.md](ARCHITECTURE.md): applications
  depend on `kernal-api`, which privately depends on `running-process`. Phase 1
  has landed; the dependency is mandatory and asserted by
  `tests/facade_policy.rs`, so do not add it a second time. Never introduce the
  reverse dependency.
- Keep the public API 100% `kernal-api`-owned (single-namespace WASM contract).
  Future WASM / `no_std` guests will bind exclusively to `kernal-api` — not even
  the Rust standard library — so every public type, trait, error, and function
  must be owned by `kernal-api`. Treat `running-process`, Tokio, `tracing`,
  `interprocess`, archive codecs, and every other dependency crate the same way:
  never publicly re-export, alias, or name a backend type in a public position,
  and never add new `pub use std::` / `core::` / `alloc::` re-exports. There are
  **no exceptions**: no "opt-in interoperability re-export" features, no
  `pub use { ..., crate }` groups, no `pub use ... as ...` renames (renaming
  changes only the spelling, not the backend type a client receives), and no
  `#[allow(kernal_api_boundary)]` / `#![allow(kernal_api_boundary)]`
  suppressions anywhere in `src/`. `tests/source_policy/facade_policy.rs` and
  the `kernal_api_boundary` Dylint enforce this.
- A wait with a bounded `_within` / `_for` form ships with that form (#433).
  When you add one, add the unbounded form to `UNBOUNDED_WAITS` in
  `dylints/kernal_api_boundary/src/lib.rs` and update
  `docs/wait-inventory.md` in the same PR. The deny-level
  `kernal_api_unbounded_wait` lint then rejects client calls to the unbounded
  form.
- Do not add a second allocator, pprof schema, Tokio Console stack, crash
  handler, or OS HAL behind a runtime fallback. This crate is the canonical
  owner.
- Keep the broker implementation in `running-process`. Hoist the generic
  broker-daemon pattern only after client migrations stabilize, without
  changing application payloads or adding round trips.
- Treat one supported API and one compilation unit as separate choices. Add
  private crates or release amalgamation only when measured Soldr/Cargo timings
  justify them; do not add speculative traits without multiple real backends.
- First-party clients pin an exact pre-1.0 release. Local path patches are
  migration-only and must not reach a release branch.
- `0.0.0` is an unusable registry reservation and must never be restored as a
  dependency fallback or published from this source branch.
- Keep host-platform selection structured: the one `std::cfg_select!` root in
  `src/lib.rs` selects a private concrete platform tree
  (`src/platform_{win,linux,macos}{.rs,/**}`), and only root-level
  `use platform_imp::...;` lines in `src/lib.rs` bridge it to the crate root.
  Everything else -- the rest of `src/`, binaries, every file under `tests/`,
  examples, and client crates -- is neutral: no host `cfg`, no `platform_imp`
  or concrete-tree name, no `std::os`/native OS API, test code included.
  Native tests live beside the implementation inside the tree; tests in
  `tests/` assert through the public facade on every host. Host-neutral
  feature, test and docs configuration stays legal; the rule is about
  selecting a host implementation. Guest/WASM target selection is a separate
  concern with its own root selector, and a requested build target (a
  Linux-hosted Windows cross-build, a parsed target triple) is data, not host
  selection.
- Prefer duplication over a selector in the neutral facade. Every `cfg`
  selector the platform Dylint names -- `target_os`, `target_arch`, `unix`,
  `windows`, `target_env`, and the rest -- belongs in a concrete tree, even
  when the three copies would be byte-identical and the selection is not about
  the OS at all. `platform::host::cpu_compatibility_features` is the worked
  example: an x86 `cfg` pair in `src/platform/host.rs` would have been one
  copy instead of three, and it still moved into `platform_linux`,
  `platform_macos` and `platform_win`, with the neutral leaf re-exporting the
  bridged name. Three identical copies are cheaper to own than one exception
  to the boundary.
- Read [docs/platform-boundary.md](docs/platform-boundary.md) before changing
  a platform capability; it is the one detailed guide (allowed locations,
  examples, adding a capability). The `kernal_api_platform_boundary` Dylint
  enforces it on this crate itself, cfg-elided modules included, and must
  pass: run
  `soldr rustup run nightly-2026-11-13 cargo test --manifest-path dylints/kernal_api_platform_boundary/Cargo.toml --lib`
  (a seconds-long source scan of every enforced package) and
  `soldr cargo dylint --all --workspace -- --all-features --all-targets`.
  The existing debt is an exact, shrink-only baseline
  (`dylints/kernal_api_platform_boundary/src/baseline.txt`); a new violation
  fails CI, and a fixed one must delete its baseline line. Never add a line.
- Warnings are errors. The root manifest denies `warnings` for the workspace,
  and every standalone package denies it in its own `[lints.rust]` table;
  `ci/test_deny_warnings.py` fails if a package lacks one. Fix a warning, or
  `#[allow]` it at the narrowest item with a reason; never relax the table.

- Publish a clean committed tree with `./push`. Prooft validates the host
  lint and compile-only lanes in `ci.toml` and attests their source tree.
  Tests and native execution proofs run in CI. Full-mode artifacts still
  build where their test jobs consume them. The aarch64 Linux target needs
  the hosted native WebKitGTK environment. An attestation only skips the
  matching checks after the base trust policy accepts it.

## CI runs forge-ci first (RUN-007)

The forge-ci Dell fleet is the primary CI platform; GitHub-hosted runners are
only the fallback. Heavy jobs (build, test, Clippy, Dylint, compiling lint)
take their runner from a Signal-lease selector step in the `pool` job of
`.github/workflows/ci.yml` (`forge-ci/ci.yml/actions/pool-select` with
`source: lease`, one distinct `lease-job` per job) and use
`runs-on: ${{ fromJSON(needs.pool.outputs.lease_<job>) }}`. Never give a heavy
job a bare `fromJSON(vars.FORGE_POOL_LABELS)` / `[self-hosted, forge-pool]`
`runs-on`: that is gh-runner's legacy JIT path (no lease, `internal` trust,
read-only tenant caches, no repo-cache snapshot). Caching guards that exist to
protect hosted runners must exempt forge-routed jobs explicitly. Fleet rule:
forge-ci/ci.yml RUN-007 (docs/policy-general.md).

## Design principles (fleet directives, zackees/ci.yml#163)

Agent and review guidance from zackees/ci.yml `docs/policy-rust.md` ("Design principles, narrowed"). Not enforced by ci-lint; no rule ID.

1. **Search before you add.** Before adding a resolver, detector, predicate, guard or path helper, `rg` for an existing one. Reuse it, or say in the PR why it does not fit.
2. **Conflicting implementations get a research issue, not an inline winner.** If the same concept is implemented more than once with observably different behaviour and fixing it needs a design decision, file `research: N conflicting implementations of X -- which is canonical?` listing every copy (`file:line`) and what the difference does to real input; cross-reference it and carry on with your task. Copies that behave identically are a refactor, not an issue.
3. **Keep behaviour changes and refactors apart.** Separate commits, preferably separate PRs, never one mixed diff.
4. **Refactor first only when you would grow a giant function.** If a fix would add more than 50 lines to a function already over 200 lines, extract first in a separate behaviour-preserving change with characterization tests written first (RED -> GREEN). Otherwise fix it where it belongs; no unrequested restructures.
5. **Function and file size follow the complexity ratchet (`RUST-018`).** New functions stay under clippy's `too_many_lines` (100) and `cognitive_complexity` (25). A function carrying an `#[expect]` must not grow; delete the `expect` once it is back under. Never split a file with `include!` fragments to dodge a length ceiling. Before splitting a hot file, check `git branch -a --contains` for in-flight branches -- a split is a rename and conflicts destructively.
6. **Fail fast, and delete before you abstract.** Reject invalid input at the boundary with a typed error; never fall back silently to a degraded path. Prefer deleting code to adding a layer. No new trait until there are two real implementations (a test double does not count).
7. **Existing boundaries beat generic DRY.** Platform modules, Dylint-enforced layering, crate boundaries and documented deliberate copies win over removing duplication. Do not copy code across a crate boundary to get around it -- say the boundary hurts. An undocumented copy is a finding under 2; a documented one is not.
