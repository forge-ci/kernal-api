"""Check Hermes logical sizing and actual button presses on a private X server."""

import argparse
import json
import os
import select
import subprocess
import sys
import tempfile
import time
from contextlib import closing
from pathlib import Path


def schedule(DurationSeconds, TimerCondition):
    deadline = time.monotonic() + DurationSeconds
    for _ in range(200):
        if time.monotonic() >= deadline:
            break
        select.select([], [], [], 0.05)
        try:
            result = TimerCondition()
        except (FileNotFoundError, json.JSONDecodeError):
            continue
        if result:
            return result
    raise TimeoutError("No matching Hermes window state")


def set_dpi(env, dpi, binding="."):
    subprocess.run(
        ["timeout", "--kill-after=5", "6", "xrdb", "-nocpp", "-load", "-"],
        input=f"Xft{binding}dpi: {dpi}\n",
        text=True,
        env=env,
        check=True,
    )


def check_hover(display, window, state, env, scale):
    # The same physical point is Messaging at 1.5× and Memory at 1×.
    # Moving outside before switching must leave both rows unhighlighted.
    def point(x, y):
        display.move(window.x + x, window.y + y)

    def image(key, factor):
        rect = state()["hit"][key]
        return display.screenshot(window).crop(*(round(v * factor) for v in rect))

    bottom = schedule(4, lambda: state()["hit"].get("nav.settings"))[1]

    def density(factor):
        # Settings follows the bottom of the logical window.
        rect = state()["hit"].get("nav.settings")
        return rect and abs(rect[1] - bottom - window.height * (1 / factor - 1 / scale)) < 2

    point(470, 70)
    schedule(4, lambda: density(scale))
    baseline = image("nav.messaging", scale)
    point(100, 252)
    schedule(4, lambda: baseline.differing(image("nav.messaging", scale)) > 100)
    point(window.width + 60, 100)
    schedule(4, lambda: baseline.differing(image("nav.messaging", scale)) == 0)
    set_dpi(env, 96)
    schedule(4, lambda: density(1))
    outside = image("nav.memory", 1)
    point(100, 252)
    schedule(4, lambda: outside.differing(image("nav.memory", 1)) > 100)
    point(470, 70)
    schedule(4, lambda: outside.differing(image("nav.memory", 1)) == 0)
    set_dpi(env, 144)
    schedule(4, lambda: density(scale))


def check_window(display, env, app, home, dpi):
    dump = home / "state.json"

    def state():
        return json.loads(dump.read_text(encoding="utf-8"))

    args = [
        "timeout",
        "--kill-after=5",
        "25",
        str(app / "target/release/hermes-desktop"),
        "--size",
        "1024x700",
        "--fixture",
        str(app / "fixtures/landing.json"),
        "--dump-state",
        str(dump),
    ]
    process = subprocess.Popen(args, cwd=home, env=dict(env, HERMES_HOME=str(home)))
    try:
        window = display.find_window(timeout=8)
        scale = dpi / 96
        expected = (round(1024 * scale), round(700 * scale))
        if (window.width, window.height) != expected:
            raise AssertionError(f"{dpi} DPI expected {expected}, got {window}")
        display.focus(window.id)

        def click(widget, factor):
            x, y, width, height = schedule(4, lambda: state()["hit"].get(widget))
            display.click(
                window.x + round((x + width / 2) * factor), window.y + round((y + height / 2) * factor), hold=0.08
            )
            schedule(4, lambda: widget in (state().get("press") or {}).get("widgets", []))

        if dpi == 144:
            check_hover(display, window, state, env, scale)
        click("nav.capabilities", scale)
        set_dpi(env, 96)
        click("nav.chat", 1)
        print(f"{dpi} DPI {expected} and live switch to 96 DPI passed")
    finally:
        process.terminate()
        process.wait(timeout=6)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("desktop_native", type=Path)
    app = parser.parse_args().desktop_native.resolve(strict=True)
    sys.path.insert(0, str(app / "e2e"))
    import x11

    with x11.Xvfb.start(2304, 1500) as server, closing(x11.Display(server.display)) as display:
        env = dict(os.environ, DISPLAY=server.display, LIBGL_ALWAYS_SOFTWARE="1")
        env.pop("WAYLAND_DISPLAY", None)
        for dpi in (120, 144, 192):
            with tempfile.TemporaryDirectory(dir=app / "target") as home:
                set_dpi(env, dpi, "*" if dpi == 144 else ".")
                check_window(display, env, app, Path(home), dpi)


if __name__ == "__main__":
    main()
