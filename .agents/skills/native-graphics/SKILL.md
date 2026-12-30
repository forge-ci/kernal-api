---
name: native-graphics
description: Diagnose desktop DPI and input bugs or benchmark kernal-api graphics with the Hermes Slim native app, including live X11, Wayland, Windows and macOS checks.
---

# Native graphics verification

Identify the exact kernal-api revision the consumer builds. A local renderer edit has no effect on a pinned Git dependency until the consumer points to it. Keep an isolated HERMES_HOME and work within the approved checkouts. Run Rust commands through Soldr.

## DPI

Trace requested logical size, actual framebuffer pixels, pixels per point, mouse coordinates and damage bounds together. Preserve signed coordinates. Check transitions where backing width and height stay equal but scale changes. Inspect cache keys on both software and GL paths.

- From kernal-api on Linux run `timeout --kill-after=5 240 soldr cargo test --locked --lib --features gfx-gl,gfx-bench native_dpi`. Exercise one-axis Wayland configure requests, integer buffer scales and damage in physical pixels. Use a real compositor for output transitions.
- For live X11 use `timeout --kill-after=5 100 uv run --no-project python .agents/skills/native-graphics/scripts/check_x11.py "$DESKTOP_NATIVE"` with the absolute apps/desktop-native directory and its built release binary. Requires Xvfb and xrdb. The script owns a private display. Keep a client connected while setting Xft.dpi or the server can reset the resource database.
- On Windows and macOS select the existing macOS x86_64 tests workflow's native-dpi job via manual dispatch or run `soldr cargo test --locked --lib --features gfx-egui native_dpi -- --include-ignored --test-threads=1` on the corresponding host. Nightly and release use this filter. Cross-compiling confirms types only. For manual testing move a live window between monitors, test first click and focus, and check client bounds after each transition.

## Performance

Build the consumer with `soldr cargo build --release --features frame-bench`. From apps/desktop-native run `timeout --kill-after=5 120 env LIBGL_ALWAYS_SOFTWARE=1 python3 e2e/bench.py release` for CPU or remove the software override for GL and verify the selected backend. Preserve workload pacing, resolution, configure requests and completion fences. Compare three runs per revision on the same display. Report per-workload p50, p95, p99, FPS and CPU usage at both scales. A geometric mean can hide resize regressions.

Run CPU correctness separately with KERNAL_VERIFY_DAMAGE=1. Compare deterministic screenshot bytes, then run the full E2E suite with the consumer's isolated interpreter. The benchmark specifies its own scale and cannot prove desktop DPI discovery. A blocked X11 input loop after an upload warrants checking shared-buffer ownership and XSync before reusing a slot.
