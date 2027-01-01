"""Compile the native Wasm proofs on Linux; execute them on each native host.

The six-host proofs used to compile Wasmtime, Tauri and the Component tools on
every runner, holding 10x-billed Apple and 2x-billed Windows hardware for the
whole cold build. The work is now split three ways:

``guests``  builds the target-independent Wasm guests once, on Linux.
``build``   compiles every native proof binary for one target on a Linux runner
            (through Soldr's cross toolchain for Apple and Windows) and packs
            them with a manifest.
``run``     unpacks one target's bundle on that native host and executes the
            proofs. It never invokes Soldr, Cargo or a compiler.
"""

from __future__ import annotations

import argparse
import io
import json
import os
import platform
import queue
import re
import shlex
import shutil
import subprocess
import sys
import tarfile
import threading
import time
from collections.abc import Callable, Iterator, Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import TypedDict, cast

import tomllib

try:
    from ci import _env
    from ci._env import EnvKey
except ImportError:  # run as a script: ci/ is sys.path[0]
    import _env
    from _env import EnvKey

REPO = Path(__file__).resolve().parent.parent
THREADS = "wasm32-wasip1-threads"
UNKNOWN = "wasm32-unknown-unknown"
# WebKitGTK must link the runner's own ABI, so Linux targets build natively.
LINUX_TARGETS = ("x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu")
TARGETS = LINUX_TARGETS + (
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc",
    "aarch64-pc-windows-msvc",
)

COMPILER_TEST = "wasm::compiler_dispatch::tests::compiler_actual_guest_spawns_drains_hashes_persists_and_waits"
COMPONENT_TESTS = ("wasm::component_compiler::tests::actual_guest_spawns_drains_hashes_waits_and_closes",)
COMPONENT_ENCODER_OUTPUT = (
    "validated component: {bytes} bytes; two kernel imports; not executed\n"
    "Wasmtime 45 component compilation passed; not instantiated or executed\n"
)
THREADED_TEST = "supplied_threaded_artifact_admits_and_executes_the_public_profile"
# Without --module the default CLI builds and admits its own guest through
# Soldr, which compiles. CI's screenshot-cli-guest-build job runs it on Linux;
# the native hosts skip it and run every other screenshot proof.
GUEST_BUILDING_SCREENSHOT_TEST = "wasm_tauri_screenshot::default_screenshot_cli_uses_containment_and_commits_output"
PARENT_DEATH_TEST = "wasm_worker_containment::failure_proof::d4_parent_death_kills_exact_worker"


# Two `cargo test --no-run` feature graphs yield every proof executable.
#
# `all` is the graph the full test suite and the test archive already build,
# so on a builder that has run them it costs nothing: `--all-features` in the
# `linux` job, and the target graph (every feature but the host-only ones; see
# ci/target_features.py) that the per-target `build` job exports as
# KERNAL_TARGET_FEATURES.
# `production` is the one graph whose distinctness is the proof: the
# containment proofs run the worker binary a production build ships, without
# `wasm-sketch-worker-test-support` hooks or `tauri-webview`, and the
# admission proof shows a guest cannot reach the webview when the webview is
# not compiled in at all.
def build_graphs(target_features: str | None = None) -> dict[str, tuple[str, ...]]:
    features = _env.get_str(EnvKey.KERNAL_TARGET_FEATURES) if target_features is None else target_features
    all_features = ("--features", features) if features else ("--all-features",)
    return {
        "all": (*all_features, "--lib", "--test", "integration"),
        "production": (
            "--features",
            "wasm-sketch-worker",
            "--test",
            "integration",
        ),
    }


TARGET_FEATURES = _env.get_str(EnvKey.KERNAL_TARGET_FEATURES)
ALL_FEATURES = ("--features", TARGET_FEATURES) if TARGET_FEATURES else ("--all-features",)
GRAPHS = build_graphs(TARGET_FEATURES)


@dataclass(frozen=True)
class Role:
    """One proof harness, and the binaries it drives, from one feature graph."""

    name: str
    graph: str
    test_target: str
    bins: tuple[str, ...] = ()


@dataclass(frozen=True)
class CargoArtifact:
    """Typed subset of one Cargo `--message-format=json` compiler-artifact line."""

    target_name: str
    target_kinds: tuple[str, ...]
    profile_test: bool
    executable: str | None
    filenames: tuple[str, ...]

    # stringly: edge
    @classmethod
    def from_json(cls, raw: Mapping[str, object]) -> CargoArtifact | None:
        if raw.get("reason") != "compiler-artifact":
            return None
        target = raw.get("target")
        profile = raw.get("profile")
        if not isinstance(target, Mapping) or not isinstance(profile, Mapping):
            return None
        kinds_raw = target.get("kind")
        kinds = tuple(str(k) for k in kinds_raw) if isinstance(kinds_raw, list) else ()
        filenames_raw = raw.get("filenames")
        filenames = tuple(str(f) for f in filenames_raw) if isinstance(filenames_raw, list) else ()
        exe_raw = raw.get("executable")
        return cls(
            target_name=str(target.get("name", "")),
            target_kinds=kinds,
            profile_test=profile.get("test") is True,
            executable=exe_raw if isinstance(exe_raw, str) and exe_raw else None,
            filenames=filenames,
        )


@dataclass(frozen=True)
class RoleManifest:
    """Relative paths inside a proof bundle for one role."""

    test: str
    bins: tuple[tuple[str, str], ...]

    def to_json(self) -> dict[str, object]:
        return {"test": self.test, "bins": dict(self.bins)}

    @classmethod
    def from_json(cls, raw: Mapping[str, object]) -> RoleManifest:
        bins_raw = raw.get("bins")
        bins = tuple((str(k), str(v)) for k, v in bins_raw.items()) if isinstance(bins_raw, Mapping) else ()
        return cls(test=str(raw["test"]), bins=bins)


@dataclass(frozen=True)
class ProofManifest:
    """Typed proof bundle manifest written by `build` and read by `unpack`."""

    target: str
    roles: dict[str, RoleManifest]
    component_tools: str

    def to_json(self) -> dict[str, object]:
        return {
            "target": self.target,
            "roles": {name: role.to_json() for name, role in self.roles.items()},
            "component_tools": self.component_tools,
        }

    @classmethod
    def from_json(cls, raw: Mapping[str, object]) -> ProofManifest:
        raw_roles = raw.get("roles")
        roles: dict[str, RoleManifest] = {}
        if isinstance(raw_roles, Mapping):
            for name, entry in raw_roles.items():
                if isinstance(entry, Mapping):
                    roles[str(name)] = RoleManifest.from_json(entry)
        return cls(
            target=str(raw.get("target", "")),
            roles=roles,
            component_tools=str(raw.get("component_tools", "")),
        )


ROLES = (
    # The library harness also runs the threaded artifact admission test.
    Role("compiler-host", "all", "kernal_api"),
    Role("component-host", "all", "kernal_api"),
    Role("screenshot", "all", "integration", ("kernal-wasm-worker", "kernal-api-wasm-tauri")),
    Role("screenshot-admission", "production", "integration"),
    Role("worker-containment", "production", "integration", ("kernal-wasm-worker",)),
    Role("worker-containment-support", "all", "integration", ("kernal-wasm-worker",)),
)

GUESTS = {
    "compiler": "compiler-guest.admitted.wasm",
    "component-core": "component-core.wasm",
    "threaded": "threaded-smoke.admitted.wasm",
    "screenshot": "screenshot.admitted.wasm",
    "screenshot-trap": "screenshot-trap.admitted.wasm",
    "screenshot-block": "screenshot-block.admitted.wasm",
}
MANIFEST = "manifest.json"
# Per-invocation bounds, each well under the step's 30 minutes. Healthy runs
# (41714637441 attempt 3): the display suite takes 174s on aarch64 Linux, and
# the whole step takes 3.5-5.2 min on every host.
DISPLAY_SUITE_DEADLINE = 600
PROOF_DEADLINE = 300
RESULT = re.compile(r"^test result: ok\. (\d+) passed; 0 failed;", re.MULTILINE)


def capture(arguments: Sequence[object], *, env: dict[str, str] | None = None, cwd: Path = REPO) -> str:
    """Run a command and return its stdout; stderr streams to the log."""
    argv = [str(argument) for argument in arguments]
    print("Running: " + shlex.join(argv), flush=True)
    try:
        return subprocess.run(
            argv,
            cwd=cwd,
            env=env,
            check=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            stdout=subprocess.PIPE,
        ).stdout
    except subprocess.CalledProcessError as error:
        print(error.stdout or "", end="", flush=True)
        raise


class ProofDeadlineExceeded(RuntimeError):
    """A proof outlived its bound; the message names the test and the portal."""

    def __init__(self, message: str, output: str = "") -> None:
        super().__init__(message)
        self.output = output


# Serial libtest prints a prefix before execution. Parallel libtest normally
# prints the name at completion, after any uncaptured diagnostics.
RUNNING_TEST = re.compile(r"^test (\S+) \.\.\. ", re.MULTILINE)
COMPLETED_TEST = re.compile(r"(?:ok|FAILED|ignored)\b")
FAILED_PORTAL = re.compile(r"Activated service '(org\.freedesktop\.[\w.]*portal[\w.]*)' failed")


def deadline_message(what: str, deadline: float, output: str) -> str:
    tests = list(RUNNING_TEST.finditer(output))
    running = "without an identifiable active test"
    if tests and not COMPLETED_TEST.match(output, tests[-1].end()):
        running = f"while `{tests[-1][1]}` was running"
    portals = sorted(set(FAILED_PORTAL.findall(output)))
    portal = (
        f"; the session bus failed to activate {', '.join(portals)}, so the webview was waiting on a"
        " desktop portal that never came up"
        if portals
        else "; no desktop-portal activation failure was logged"
    )
    return f"{what} exceeded its {deadline:g}s deadline {running}{portal}. Killed its process group."


# POSIX: each proof leads its own session, so a deadline kills its whole tree.
PROCESS_GROUPS = os.name == "posix"


HANG_DUMP_ENV = EnvKey.KERNAL_API_HANG_DUMP.value
HANG_DUMP_BUDGET = 600


def dump_hang(pid: int, what: str) -> None:
    """Dump every thread of a stuck proof tree before it is killed (#617).

    Runs the program named by KERNAL_API_HANG_DUMP (CI: ci/hang_dump.py) on the
    proof's session leader. Diagnostic only: a failure is printed, never raised.
    """
    program = _env.get(EnvKey.KERNAL_API_HANG_DUMP)
    if not program:
        return
    label = re.sub(r"[^A-Za-z0-9]+", "-", what).strip("-")
    try:
        subprocess.run([program, str(pid), label], check=False, timeout=HANG_DUMP_BUDGET, stdout=sys.stderr)
    except (OSError, subprocess.TimeoutExpired) as error:
        print(f"hang dump for {what} failed: {error}", file=sys.stderr, flush=True)


# Quarantine for #617: hosted aarch64 Linux intermittently wedges WebKit startup
# under xvfb. With KERNAL_API_QUARANTINE_617=1 (set by ci.yml on that target
# only) a display proof that fails *only* by hanging is reported as a skipped
# proof with a warning instead of failing the step; any other failure still
# fails. To un-quarantine, delete the env line in ci.yml's screenshot step and
# this block once #617 is fixed.
QUARANTINE_ENV = EnvKey.KERNAL_API_QUARANTINE_617.value
QUARANTINE_TARGETS = ("aarch64-unknown-linux-gnu",)
# The runner's typed deadline line, its budget error, its deadline exit status
# (DEADLINE_EXIT in examples/wasm-tauri-screenshot/runner.rs), the contained
# worker's forced reap at its deadline (run 46201797837) and the test's stall
# guard, and the fixture that never saw WebKit's request: each says the
# run hung, and nothing else.
HANG_MARKERS = re.compile(
    r"kernal-screenshot-runner deadline-elapsed|DeadlineElapsed|runner failed: exit status: 124"
    r"|terminal=forced-containment-deadline-exceeded|screenshot runner produced no output for"
    r"|screenshot fixture never received a native request"
)
# libtest's closing `failures:` block lists each failed test on an indented line.
FAILURES_BLOCK = re.compile(r"^failures:\n((?:    \S+\n)+)", re.MULTILINE)


def quarantined(native_target: str) -> bool:
    if _env.get(EnvKey.KERNAL_API_QUARANTINE_617) != "1":
        return False
    if native_target not in QUARANTINE_TARGETS:
        raise ValueError(f"{QUARANTINE_ENV} is only allowed on {', '.join(QUARANTINE_TARGETS)}, not {native_target}")
    return True


def failed_tests(output: str) -> list[str]:
    blocks = FAILURES_BLOCK.findall(output)
    return blocks[-1].split() if blocks else []


def only_hangs(output: str) -> bool:
    """True when every failed test's own output (under --nocapture) names a hang."""
    failed = failed_tests(output)
    if not failed:
        return False
    starts = [match.start() for match in RUNNING_TEST.finditer(output)] + [len(output)]
    for test in failed:
        begin = output.find(f"test {test} ... ")
        if begin < 0:
            return False
        segment = output[begin : min(start for start in starts if start > begin)]
        if segment.startswith(f"test {test} ... FAILED") or not HANG_MARKERS.search(segment):
            return False
    return True


def report_quarantined(what: str, detail: str) -> None:
    message = f"#617 quarantine: {what} hung on aarch64 Linux and is reported as skipped, not failed: {detail}"
    print(f"::warning title=#617 quarantined hang::{message}", flush=True)
    summary = _env.get(EnvKey.GITHUB_STEP_SUMMARY)
    if summary:
        with open(summary, "a", encoding="utf-8") as handle:
            handle.write(f"- SKIPPED (quarantined, #617): {message}\n")


def display_proof(run: Callable[[], str], what: str, soft_fail: bool) -> str | None:
    """Run a display proof; under the #617 quarantine a pure hang is a skip."""
    try:
        return run()
    except ProofDeadlineExceeded as error:
        # A later hang must not hide a failure already printed by libtest.
        if not soft_fail or re.search(r"^(?:test \S+ \.\.\. )?FAILED$", error.output, re.MULTILINE):
            raise
        report_quarantined(what, str(error))
    except subprocess.CalledProcessError as error:
        if not soft_fail or not only_hangs(error.output or ""):
            raise
        failed = ", ".join(failed_tests(error.output))
        report_quarantined(what, f"runner deadline elapsed in {failed}")
    return None


def _kill_tree(process: subprocess.Popen[bytes]) -> None:
    if PROCESS_GROUPS:
        try:
            os.killpg(process.pid, 9)
        except ProcessLookupError:
            pass
    else:
        process.kill()
    process.wait()


def stream(
    arguments: Sequence[object],
    *,
    env: dict[str, str] | None = None,
    cwd: Path = REPO,
    deadline: float | None = None,
    what: str = "proof",
) -> str:
    """Run a proof, echoing its combined output live, and return that output.

    With ``deadline`` the whole process group is killed once it is exceeded and
    ProofDeadlineExceeded names the running test. A runner writes its trace to
    files, so without this a wedged webview spends the step budget silently.
    """
    argv = [str(argument) for argument in arguments]
    print("Running: " + shlex.join(argv), flush=True)
    process = subprocess.Popen(  # pylint: disable=consider-using-with
        argv,
        cwd=cwd,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        start_new_session=PROCESS_GROUPS,
    )
    assert process.stdout is not None
    chunks: queue.Queue[bytes] = queue.Queue()

    def pump() -> None:
        pipe = process.stdout
        assert pipe is not None
        if isinstance(pipe, io.BufferedReader):
            while chunk := pipe.read1(65536):
                chunks.put(chunk)
        else:
            while chunk := pipe.read(65536):
                chunks.put(chunk)
        chunks.put(b"")

    reader = threading.Thread(target=pump, daemon=True)
    reader.start()
    end = None if deadline is None else time.monotonic() + deadline
    received: list[bytes] = []
    while True:
        remaining = None if end is None else end - time.monotonic()
        try:
            if remaining is not None and remaining <= 0:
                raise queue.Empty
            chunk = chunks.get(timeout=remaining)
        except queue.Empty:
            dump_hang(process.pid, what)
            _kill_tree(process)
            reader.join(timeout=5)
            process.stdout.close()
            output = b"".join(received).decode(errors="replace")
            message = deadline_message(what, deadline or 0, output)
            print(f"\n##[error]{message}", flush=True)
            raise ProofDeadlineExceeded(message, output) from None
        if not chunk:
            break
        received.append(chunk)
        sys.stdout.write(chunk.decode(errors="replace"))
        sys.stdout.flush()
    reader.join()
    process.stdout.close()
    output = b"".join(received).decode(errors="replace")
    if process.wait():
        raise subprocess.CalledProcessError(process.returncode, argv, output)
    return output


def artifacts(messages: str) -> Iterator[CargoArtifact]:
    # Soldr and build scripts may interleave human-readable lines.
    for line in messages.splitlines():
        if line.startswith("{"):
            raw = json.loads(line)
            if isinstance(raw, Mapping):
                parsed = CargoArtifact.from_json(raw)
                if parsed is not None:
                    yield parsed


def select_executable(messages: str, name: str, *, test: bool, kind: str | None = None) -> Path:
    found = [
        Path(artifact.executable)
        for artifact in artifacts(messages)
        if artifact.target_name == name
        and artifact.profile_test == test
        and artifact.executable is not None
        and (kind is None or kind in artifact.target_kinds)
    ]
    if len(found) != 1 or not found[0].is_absolute():
        raise ValueError(f"expected exactly one absolute executable for {name}")
    return found[0]


def artifact_file(messages: str, name: str, suffix: str) -> Path:
    found = [
        Path(filename)
        for artifact in artifacts(messages)
        if artifact.target_name == name
        for filename in artifact.filenames
        if filename.endswith(suffix)
    ]
    if len(found) != 1 or not found[0].is_absolute():
        raise ValueError(f"expected exactly one absolute {suffix} artifact for {name}")
    return found[0]


def rust_host() -> str:
    for line in capture(["soldr", "rustc", "-vV"]).splitlines():
        if line.startswith("host: "):
            return line[len("host: ") :].strip()
    raise ValueError("soldr rustc -vV did not report a host")


# stringly: edge
def host_triple(system: str, machine: str, *, processor_identifier: str = "", translated: bool = False) -> str:
    """The Rust triple of the hardware, not of a possibly emulated interpreter."""
    machine = machine.lower()
    if system == "Windows" and processor_identifier.upper().startswith("ARM"):
        machine = "arm64"
    if system == "Darwin" and translated:
        machine = "arm64"
    arch = {"x86_64": "x86_64", "amd64": "x86_64", "arm64": "aarch64", "aarch64": "aarch64"}.get(machine)
    suffix = {"Linux": "unknown-linux-gnu", "Darwin": "apple-darwin", "Windows": "pc-windows-msvc"}.get(system)
    if arch is None or suffix is None:
        raise ValueError(f"unsupported proof host {system}/{machine}")
    return f"{arch}-{suffix}"


# stringly: edge
def detect_host_triple() -> str:
    system = platform.system()
    translated = False
    if system == "Darwin":
        probe = subprocess.run(
            ["sysctl", "-n", "sysctl.proc_translated"],
            text=True,
            encoding="utf-8",
            errors="replace",
            capture_output=True,
            check=False,
        )
        translated = probe.stdout.strip() == "1"
    return host_triple(
        system,
        platform.machine(),
        processor_identifier=_env.get_str(EnvKey.PROCESSOR_IDENTIFIER),
        translated=translated,
    )


def pack(staging: Path, archive: Path) -> None:
    archive.parent.mkdir(parents=True, exist_ok=True)
    with tarfile.open(archive, "w") as tar:
        for path in sorted(staging.rglob("*")):
            if path.is_file():
                tar.add(path, arcname=path.relative_to(staging).as_posix())


def stage(executable: Path, bundle: Path, role: str) -> str:
    destination = bundle / role / executable.name
    if destination.exists():
        raise ValueError(f"{role} would stage {executable.name} twice")
    destination.parent.mkdir(parents=True, exist_ok=True)
    # Copy immediately: the next feature graph rewrites Cargo's uplifted bins.
    shutil.copy2(executable, destination)
    return destination.relative_to(bundle).as_posix()


def build(target: str, archive: Path, work: Path) -> None:
    if target not in TARGETS:
        raise ValueError(f"unsupported proof target {target}")
    host = rust_host()
    cross = target != host
    if cross and target in LINUX_TARGETS:
        raise ValueError(f"{target} must build on its own architecture, not {host}")
    target_arguments = ["--target", target] if cross else []
    bundle = work / "bundle"
    if bundle.exists():
        raise ValueError("bundle staging directory already exists; refusing stale binaries")
    roles: dict[str, RoleManifest] = {}
    staged: dict[tuple[str, Path], str] = {}

    def stage_once(graph: str, executable: Path) -> str:
        # Roles sharing a graph share its executables; ship each one once.
        key = (graph, executable)
        if key not in staged:
            staged[key] = stage(executable, bundle, graph)
        return staged[key]

    for graph, cargo in GRAPHS.items():
        messages = capture(
            ["soldr", "cargo", "test", "--locked", "--no-run", "--message-format=json", *target_arguments, *cargo]
        )
        for role in (role for role in ROLES if role.graph == graph):
            roles[role.name] = RoleManifest(
                test=stage_once(graph, select_executable(messages, role.test_target, test=True)),
                bins=tuple(
                    (binary, stage_once(graph, select_executable(messages, binary, test=False, kind="bin")))
                    for binary in role.bins
                ),
            )
    tools = capture(
        [
            "soldr",
            "cargo",
            "build",
            "--locked",
            "--release",
            "--message-format=json",
            "--features",
            "engine-probe",
            *target_arguments,
        ],
        cwd=REPO / "benchmarks/wasm-sketch/component-tools",
    )
    manifest = ProofManifest(
        target=target,
        roles=roles,
        component_tools=stage(
            select_executable(tools, "kernal-component-tools", test=False), bundle, "component-tools"
        ),
    )
    (bundle / MANIFEST).write_text(json.dumps(manifest.to_json(), indent=2) + "\n", encoding="utf-8")
    pack(bundle, archive)


def ensure_wasm_target(target: str, toolchain: str | None = None) -> None:
    """Materialize a Wasm target through the shared rustup repair helper."""
    capture([sys.executable, "ci/rust_target.py", *([toolchain] if toolchain else []), target])


PackageTable = TypedDict("PackageTable", {"rust-version": str})


class GuestManifest(TypedDict):
    package: PackageTable


def threaded_guest_toolchain() -> str:
    """The rustc that builds the threaded guest: its own ``rust-version``.

    ``threaded-rust-v1`` admits one exact link shape, pinned by
    tests/fixtures/threaded_rust_artifact_manifest_v1.txt. The root's nightly
    emits a different one, so this guest does not follow the root pin.
    """
    text = (REPO / "guests" / "threaded-smoke" / "Cargo.toml").read_text(encoding="utf-8")
    return cast(GuestManifest, tomllib.loads(text))["package"]["rust-version"]


def embed_threaded_metadata(built: Path, admitted: Path) -> None:
    # Keep Cargo's output pristine; only the admitted copy carries metadata.
    shutil.copyfile(built, admitted)
    capture(
        [
            "soldr",
            "cargo",
            "run",
            "--locked",
            "--manifest-path",
            "tools/wasm-abi-generator/Cargo.toml",
            "--",
            "--embed-threaded-metadata",
            admitted,
        ]
    )


def guests(out: Path, work: Path) -> None:
    if out.exists() and any(out.iterdir()):
        raise ValueError("guest output directory is not empty; refusing stale guests")
    out.mkdir(parents=True, exist_ok=True)
    for target in (THREADS, UNKNOWN):
        ensure_wasm_target(target)
    threaded_toolchain = threaded_guest_toolchain()
    capture(["soldr", "rustup", "toolchain", "install", threaded_toolchain, "--profile", "minimal"])
    ensure_wasm_target(THREADS, threaded_toolchain)
    guest_env = _env.child_env({EnvKey.SOLDR_LINKER: "default"})
    compiler = capture(
        [
            "soldr",
            "cargo",
            "build",
            "--locked",
            "--manifest-path",
            "benchmarks/wasm-sketch/compiler-guest/Cargo.toml",
            "--features",
            "guest-proof",
            "--bin",
            "kernal-compiler-guest-proof",
            "--target",
            THREADS,
            "--release",
            "--target-dir",
            work / "compiler-guest",
            "--message-format=json",
        ],
        env=guest_env,
    )
    embed_threaded_metadata(
        select_executable(compiler, "kernal-compiler-guest-proof", test=False), out / GUESTS["compiler"]
    )
    component = capture(
        [
            "soldr",
            "cargo",
            "build",
            "--locked",
            "--manifest-path",
            "benchmarks/wasm-sketch/component-guest/Cargo.toml",
            "--features",
            "compiler-proof",
            "--target",
            UNKNOWN,
            "--release",
            "--target-dir",
            work / "component-guest",
            "--message-format=json",
        ],
        env=guest_env,
    )
    shutil.copyfile(artifact_file(component, "kernal_component_probe", ".wasm"), out / GUESTS["component-core"])
    threaded = capture(
        [
            "soldr",
            "cargo",
            f"+{threaded_toolchain}",
            "build",
            "--locked",
            "--manifest-path",
            "Cargo.toml",
            "--target",
            THREADS,
            "--release",
            "--target-dir",
            work / "threaded-smoke",
            "--message-format=json",
        ],
        env=guest_env,
        cwd=REPO / "guests" / "threaded-smoke",
    )
    embed_threaded_metadata(
        select_executable(threaded, "kernal-api-threaded-smoke", test=False), out / GUESTS["threaded"]
    )
    screenshot_env = _env.child_env({EnvKey.CARGO_TARGET_DIR: str(work / "screenshot")})
    for key, flags in (
        ("screenshot", []),
        ("screenshot-trap", ["--trap-after-capture"]),
        ("screenshot-block", ["--block-after-capture"]),
    ):
        printed = (
            capture([sys.executable, "examples/wasm-tauri-screenshot/build_guest.py", *flags], env=screenshot_env)
            .strip()
            .splitlines()
        )
        admitted = Path(printed[-1]) if printed else Path()
        if not admitted.is_absolute() or not admitted.is_file():
            raise ValueError(f"{key} guest build did not print an admitted artifact")
        shutil.copyfile(admitted, out / GUESTS[key])


def unpack(native_target: str, bundle_archive: Path, guest_dir: Path, work: Path) -> tuple[Path, ProofManifest]:
    host = detect_host_triple()
    if host != native_target:
        raise ValueError(f"this runner is {host}, not native {native_target}")
    if work.exists() and any(work.iterdir()):
        raise ValueError("work directory is not empty; refusing stale proof state")
    root = work / "bundle"
    root.mkdir(parents=True)
    with tarfile.open(bundle_archive) as tar:
        if hasattr(tarfile, "data_filter"):
            tar.extractall(root, filter="data")
        else:
            tar.extractall(root)
    raw_manifest = json.loads((root / MANIFEST).read_text(encoding="utf-8"))
    if not isinstance(raw_manifest, Mapping):
        raise ValueError("proof bundle manifest must be a JSON object")
    manifest = ProofManifest.from_json(raw_manifest)
    if manifest.target != native_target:
        raise ValueError(f"bundle was built for {manifest.target}, not {native_target}")
    for name in GUESTS.values():
        if not (guest_dir / name).is_file():
            raise ValueError(f"missing guest artifact {name}")
    return root, manifest


def role_test(root: Path, manifest: ProofManifest, role: str) -> Path:
    return root / manifest.roles[role].test


def role_env(root: Path, manifest: ProofManifest, role: str, base: dict[str, str]) -> dict[str, str]:
    # The tests read `NEXTEST_BIN_EXE_*` at run time because `CARGO_BIN_EXE_*`
    # is a compile-time path on the Linux builder.
    extra = {f"NEXTEST_BIN_EXE_{binary}": str(root / relative) for binary, relative in manifest.roles[role].bins}
    return _env.child_env(extra=extra, base=base)


def require_passed(output: str, what: str, *, exactly: int | None = None) -> None:
    passed = sum(int(count) for count in RESULT.findall(output))
    if exactly is not None and passed != exactly:
        raise ValueError(f"{what} did not execute exactly once" if exactly == 1 else f"{what} ran {passed} tests")
    if passed == 0:
        raise ValueError(f"{what} executed no tests")


def require_listed(harness: Path, test: str, *, ignored: bool, env: dict[str, str] | None = None) -> None:
    # A test filter that matches nothing still succeeds; prove registration.
    listing = capture([harness, "--list", *(["--ignored"] if ignored else [])], env=env)
    if f"{test}: test" not in listing.splitlines():
        raise ValueError(f"{test} is missing from the native test harness")


# stringly: edge
def with_display(arguments: Sequence[object], env: dict[str, str]) -> list[object]:
    if platform.system() != "Linux":
        return list(arguments)
    # xvfb-run is a /bin/sh script, and dash drops environment variables whose
    # names are not shell identifiers -- every NEXTEST_BIN_EXE_<name-with-dash>
    # (PR #271's first run). Hand them to `env` as arguments after the wrapper.
    assignments = [f"{name}={value}" for name, value in sorted(env.items()) if name.startswith("NEXTEST_BIN_EXE_")]
    # xvfb-run goes outside so the session bus inherits DISPLAY: inside it,
    # every activated xdg-desktop-portal-gtk died "cannot open display: ".
    return ["xvfb-run", "-a", "dbus-run-session", "--", "env", *assignments, *arguments]


def run_compiler(root: Path, manifest: ProofManifest, guest_dir: Path, work: Path, native_target: str) -> None:
    del native_target  # the suites share one signature; only the screenshot suite quarantines
    harness = role_test(root, manifest, "compiler-host")
    require_listed(harness, COMPILER_TEST, ignored=True)
    output = stream(
        [harness, COMPILER_TEST, "--exact", "--ignored", "--nocapture"],
        env=_env.child_env({EnvKey.KERNAL_COMPILER_GUEST_WASM: str(guest_dir / GUESTS["compiler"])}),
    )
    require_passed(output, "the compiler cache proof", exactly=1)

    component = work / "compiler-policy.component.wasm"
    if component.exists():
        raise ValueError("component proof output already exists; refusing a stale artifact")
    encoding = capture([root / manifest.component_tools, guest_dir / GUESTS["component-core"], component])
    if encoding != COMPONENT_ENCODER_OUTPUT.format(bytes=component.stat().st_size):
        raise ValueError("Component encoder did not structurally validate and engine-compile the artifact")
    component_harness = role_test(root, manifest, "component-host")
    for test in COMPONENT_TESTS:
        require_listed(component_harness, test, ignored=True)
        output = stream(
            [component_harness, test, "--exact", "--ignored", "--nocapture"],
            env=_env.child_env({EnvKey.KERNAL_COMPONENT_COMPILER_WASM: str(component)}),
        )
        require_passed(output, f"Component compiler proof {test}", exactly=1)


def run_screenshot(root: Path, manifest: ProofManifest, guest_dir: Path, work: Path, native_target: str) -> None:
    soft_fail = quarantined(native_target)
    # #617 needs serial libtest prefixes to attribute --nocapture diagnostics
    # to each failed display test. Parallel completion lines arrive too late.
    # Both Windows architectures rejected concurrent WebView2 captures
    # (run 52774055049, exit 97). Only the native batch shares the display.
    exclusive_capture = soft_fail or native_target.endswith("-pc-windows-msvc")
    serial_display = ["--test-threads=1"]
    base = _env.child_env(
        {
            EnvKey.KERNAL_API_SCREENSHOT_ARTIFACT_WASM: str(guest_dir / GUESTS["screenshot"]),
            EnvKey.KERNAL_API_SCREENSHOT_TRAP_ARTIFACT_WASM: str(guest_dir / GUESTS["screenshot-trap"]),
            EnvKey.KERNAL_API_SCREENSHOT_BLOCK_ARTIFACT_WASM: str(guest_dir / GUESTS["screenshot-block"]),
            EnvKey.KERNAL_API_THREADED_ARTIFACT_WASM: str(guest_dir / GUESTS["threaded"]),
        }
    )
    screenshot = role_test(root, manifest, "screenshot")
    screenshot_env = role_env(root, manifest, "screenshot", base)
    stream(
        [screenshot, "wasm_tauri_screenshot::"],
        env=screenshot_env,
        deadline=PROOF_DEADLINE,
        what="the screenshot unit tests",
    )
    output = display_proof(
        lambda: stream(
            with_display(
                [
                    screenshot,
                    "wasm_tauri_screenshot::",
                    "--ignored",
                    "--nocapture",
                    *(serial_display if exclusive_capture else []),
                    "--skip",
                    GUEST_BUILDING_SCREENSHOT_TEST,
                ],
                screenshot_env,
            ),
            env=screenshot_env,
            deadline=DISPLAY_SUITE_DEADLINE,
            what="the native screenshot proof",
        ),
        "the native screenshot proof",
        soft_fail,
    )
    if output is not None:
        require_passed(output, "the native screenshot proof")
    # The host-only graph admits the same guests without the worker binary.
    # `--nocapture` matches every other proof invocation: without it libtest
    # buffers the harness output, so a hung test dies into the step's timeout
    # with zero lines logged (run 35702323046 lost 27 minutes that way).
    admission_env = role_env(root, manifest, "screenshot-admission", base)
    display_proof(
        lambda: stream(
            with_display(
                [
                    role_test(root, manifest, "screenshot-admission"),
                    "wasm_tauri_screenshot::",
                    "--ignored",
                    "--nocapture",
                    *(serial_display if soft_fail else []),
                ],
                admission_env,
            ),
            env=admission_env,
            deadline=PROOF_DEADLINE,
            what="the screenshot admission proof",
        ),
        "the screenshot admission proof",
        soft_fail,
    )

    output = stream([role_test(root, manifest, "compiler-host"), THREADED_TEST], env=base)
    require_passed(output, "the threaded artifact admission proof", exactly=1)
    output = stream(
        [
            role_test(root, manifest, "worker-containment"),
            "wasm_worker_containment::cargo_built_threaded_guest_",
            "--ignored",
        ],
        env=role_env(root, manifest, "worker-containment", base),
    )
    require_passed(output, "threaded worker containment")
    support = role_test(root, manifest, "worker-containment-support")
    support_env = role_env(root, manifest, "worker-containment-support", base)
    output = stream(
        [support, "wasm_worker_containment::cargo_built_threaded_guest_forced_output_cleanup", "--ignored"],
        env=support_env,
    )
    require_passed(output, "forced output cleanup")
    # An external process-lifecycle proof: the worker must die with its parent.
    require_listed(support, PARENT_DEATH_TEST, ignored=False, env=support_env)
    output = stream([support, PARENT_DEATH_TEST, "--exact"], env=support_env)
    require_passed(output, "parent-death containment", exactly=1)


SUITES = {"compiler": run_compiler, "screenshot": run_screenshot}


def run_suite(suite: str, native_target: str, bundle_archive: Path, guest_dir: Path, work: Path) -> None:
    root, manifest = unpack(native_target, bundle_archive, guest_dir, work)
    SUITES[suite](root, manifest, guest_dir, work, native_target)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    guest_parser = commands.add_parser("guests")
    guest_parser.add_argument("--out", type=Path, required=True)
    guest_parser.add_argument("--work", type=Path, required=True)
    build_parser = commands.add_parser("build")
    build_parser.add_argument("--target", required=True, choices=TARGETS)
    build_parser.add_argument("--archive", type=Path, required=True)
    build_parser.add_argument("--work", type=Path, required=True)
    target_parser = commands.add_parser(
        "wasm-target",
        help="Materialize a Wasm target, verifying it on disk rather than trusting rustup",
    )
    target_parser.add_argument("target", nargs="?", default=THREADS)
    run_parser = commands.add_parser("run")
    run_parser.add_argument("suite", choices=tuple(SUITES))
    run_parser.add_argument("--native-target", required=True, choices=TARGETS)
    run_parser.add_argument("--bundle", type=Path, required=True)
    run_parser.add_argument("--guests", type=Path, required=True)
    run_parser.add_argument("--work", type=Path, required=True)
    args = parser.parse_args()
    for name in ("out", "work", "archive", "bundle", "guests"):
        value = getattr(args, name, None)
        if value is not None and not value.is_absolute():
            parser.error(f"--{name} must be absolute caller-owned storage")
    if args.command == "guests":
        guests(args.out, args.work)
    elif args.command == "wasm-target":
        ensure_wasm_target(args.target)
    elif args.command == "build":
        build(args.target, args.archive, args.work)
    else:
        run_suite(args.suite, args.native_target, args.bundle, args.guests, args.work)


if __name__ == "__main__":
    main()
