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


def set_dpi(env, dpi):
    subprocess.run(
        ["timeout", "--kill-after=5", "6", "xrdb", "-nocpp", "-load", "-"],
        input=f"Xft.dpi: {dpi}\n",
        text=True,
        env=env,
        check=True,
    )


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
                set_dpi(env, dpi)
                check_window(display, env, app, Path(home), dpi)


if __name__ == "__main__":
    main()
