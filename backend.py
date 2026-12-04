#!/usr/bin/python3
"""Fixed commands used by tiny-dfr's private stdin/stdout control pipe."""
import json
import os
import pwd
import re
import shlex
import shutil
import subprocess
import sys
from pathlib import Path

STATE = Path("/var/lib/neon-core-v4/state.json")
SYSTEM_PATH = "/usr/bin:/usr/sbin"
SCREEN_DEVICES = ("apple-panel-bl", "gmux_backlight", "intel_backlight", "acpi_video0")


def run(*args):
    binary = shutil.which(args[0], path=SYSTEM_PATH)
    if not binary:
        raise OSError(f"{args[0]} is missing")
    return subprocess.check_output(
        [binary, *args[1:]], text=True, timeout=1.5,
        stderr=subprocess.DEVNULL, env={"PATH": SYSTEM_PATH, "LC_ALL": "C"}
    ).strip()


def user_command(user, *args):
    runtime = f"/run/user/{user.pw_uid}"
    return run("runuser", "-u", user.pw_name, "--", "/usr/bin/env", "-i",
               f"PATH={SYSTEM_PATH}", "LC_ALL=C", f"XDG_RUNTIME_DIR={runtime}",
               f"DBUS_SESSION_BUS_ADDRESS=unix:path={runtime}/bus", *args)


def volume(user, percent):
    sink = "@DEFAULT_AUDIO_SINK@"
    if percent is not None:
        user_command(user, "wpctl", "set-volume", sink, f"{percent}%")
    result = user_command(user, "wpctl", "get-volume", sink)
    match = re.match(r"Volume:\s+(\d+(?:\.\d+)?)", result)
    if not match:
        raise ValueError("Unrecognized PipeWire volume")
    return min(100, round(float(match[1]) * 100))


def brightness_device(kind):
    if kind == "screen":
        folder = Path("/sys/class/backlight")
        for name in SCREEN_DEVICES:
            for device in sorted(folder.glob(name + "*")):
                if (device / "max_brightness").is_file():
                    return "backlight", device
    else:
        devices = sorted(Path("/sys/class/leds").glob("*:kbd_backlight"))
        if len(devices) == 1:
            return "leds", devices[0]
    raise OSError(f"No unambiguous {kind} brightness device")


def brightness(user, kind, percent):
    subsystem, device = brightness_device(kind)
    maximum = int((device / "max_brightness").read_text())
    if maximum <= 0:
        raise ValueError("Invalid maximum brightness")
    if percent is not None:
        minimum = 1 if kind == "screen" else 0
        level = max(minimum, round(maximum * percent / 100))
        session = run("loginctl", "show-user", str(user.pw_uid), "-p", "Display", "--value")
        if not session:
            raise ValueError("No graphical session")
        reply = shlex.split(run("busctl", "--system", "call", "org.freedesktop.login1",
                                "/org/freedesktop/login1", "org.freedesktop.login1.Manager",
                                "GetSession", "s", session))
        if len(reply) != 2 or reply[0] != "o" or not reply[1].startswith("/org/freedesktop/login1/session/"):
            raise ValueError("Invalid logind session path")
        user_command(user, "busctl", "--system", "call", "org.freedesktop.login1", reply[1],
                     "org.freedesktop.login1.Session", "SetBrightness", "ssu",
                     subsystem, device.name, str(level))
    current = int((device / "brightness").read_text())
    return max(0, min(100, round(current * 100 / maximum)))


def request(user, line):
    kind, value = line.split()
    if kind not in {"volume", "screen", "keyboard"}:
        raise ValueError("Unsupported control")
    percent = None if value == "?" else int(value)
    if percent is not None and not (0 <= percent <= 100):
        raise ValueError("Invalid percentage")
    if kind == "volume":
        return volume(user, percent)
    if kind == "screen" and percent is not None:
        percent = max(5, percent)
    return brightness(user, kind, percent)


def main():
    uid = json.loads(STATE.read_text())["uid"]
    user = pwd.getpwuid(uid)
    if user.pw_uid == 0:
        raise ValueError("Expected a graphical user account")
    for line in sys.stdin:
        try:
            result = request(user, line)
        except (OSError, ValueError, subprocess.SubprocessError):
            result = "-"
        print(result, flush=True)


if __name__ == "__main__":
    main()
