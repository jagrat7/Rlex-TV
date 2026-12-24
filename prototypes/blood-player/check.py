#!/usr/bin/python3
"""PROTOTYPE: does the Blood player work here? Drives its real window, the way a person would.

  check.py wayland          on the hidden desktop of scripts/verify/rlex
  check.py x11              on $DISPLAY, with a window manager; needs xdotool
  check.py windows          on the desktop it's started from

Needs ffmpeg. Sound is checked where PULSE_SERVER is set, by recording the default output.
Screenshots land in target/blood-player/check-<where>.
"""

import argparse
import array
import json
import os
import subprocess
import sys
import time
from pathlib import Path

sys.dont_write_bytecode = True
OUT = Path(__file__).resolve().parents[2] / "target/blood-player"
RED, CYAN = (255, 0, 0), (0, 255, 255)


def output(*command, **more):
    return subprocess.run(command, check=True, stdout=subprocess.PIPE, **more).stdout


class Wayland:
    def __init__(self):
        import bench
        self.v = bench.V
        app_env = self.v.app_env
        self.v.app_env = lambda **more: app_env(**more) | GPU
        self.v.up(argparse.Namespace(empty=True))
        state = self.v.state()
        os.kill(state["app"], 15)
        self.v.until(lambda: not self.v.alive(state["app"]), 10, "Rlex to quit")
        self.env = state["env"]
        self.app_env = self.env | {k: os.environ[k] for k in ("PULSE_SERVER",) if k in os.environ}

    def sway(self, *command):
        return json.loads(output("swaymsg", "-r", *command, env=self.env))

    def rect(self):
        def leaves(node):
            children = node["nodes"] + node["floating_nodes"]
            return [leaf for c in children for leaf in leaves(c)] or ([node] if node.get("pid") else [])
        r = leaves(self.sway("-t", "get_tree"))[0]["rect"]
        return r["x"], r["y"], r["width"], r["height"]

    def resize(self, w, h):
        self.sway(f"floating enable, resize set {w} {h}")

    def key(self, name):
        self.v.key(argparse.Namespace(combo=name))

    def grab(self, path):
        output("grim", path, env=self.env)

    def close(self):
        self.v.down(None)


class X11:
    env = app_env = None

    def window(self):
        return output("xdotool", "search", "--onlyvisible", "--name", "^Blood player$", text=True).split()[0]

    def rect(self):
        fields = output("xdotool", "getwindowgeometry", "--shell", self.window(), text=True).split()
        g = {k: int(v) for k, v in (f.split("=") for f in fields)}
        return g["X"], g["Y"], g["WIDTH"], g["HEIGHT"]

    def resize(self, w, h):
        output("xdotool", "windowsize", self.window(), str(w), str(h))

    def key(self, name):
        output("xdotool", "windowfocus", "--sync", self.window(), "key", name)

    def grab(self, path):
        size = output("xdotool", "getdisplaygeometry", text=True).split()
        output("ffmpeg", "-v", "error", "-y", "-f", "x11grab", "-draw_mouse", "0", "-video_size", "x".join(size),
               "-i", os.environ["DISPLAY"], "-frames:v", "1", path)

    def close(self):
        pass


class Windows:
    env = app_env = None
    KEYS = {"space": 0x20, "Right": 0x27, "Escape": 0x1B, "f": 0x46}

    def __init__(self):
        import ctypes
        from ctypes import wintypes
        self.c, self.types, self.user = ctypes, wintypes, ctypes.windll.user32
        self.user.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
        self.user.FindWindowW.restype = wintypes.HWND

    def window(self):
        found = self.user.FindWindowW(None, "Blood player")
        if not found:
            raise IndexError("no window")
        return self.types.HWND(found)

    def rect(self):
        r, at = self.types.RECT(), self.types.POINT()
        self.user.GetClientRect(self.window(), self.c.byref(r))
        self.user.ClientToScreen(self.window(), self.c.byref(at))
        return at.x, at.y, r.right, r.bottom

    def resize(self, w, h):
        outer = self.types.RECT()
        self.user.GetWindowRect(self.window(), self.c.byref(outer))
        _, _, inner_w, inner_h = self.rect()
        self.user.MoveWindow(self.window(), 20, 20, w + outer.right - outer.left - inner_w,
                             h + outer.bottom - outer.top - inner_h, True)

    def key(self, name):
        self.user.SetForegroundWindow(self.window())
        time.sleep(0.2)
        self.user.keybd_event(self.KEYS[name], 0, 0, 0)
        self.user.keybd_event(self.KEYS[name], 0, 2, 0)

    def grab(self, path):
        output("ffmpeg", "-v", "error", "-y", "-f", "gdigrab", "-draw_mouse", "0", "-i", "desktop", "-frames:v", "1", path)

    def close(self):
        pass


def clip(name, seconds):
    path = OUT / f"check-{name}.mkv"
    if not path.exists():
        output("ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=1280x720:r=30", "-f", "lavfi", "-i", "sine",
               "-t", str(seconds), "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p", "-c:a", "aac", str(path))
    return path


class Check:
    def __init__(self, where):
        self.shots = OUT / f"check-{where}"
        self.shots.mkdir(parents=True, exist_ok=True)
        self.binary = OUT / ("blood-player.exe" if where == "windows" else "blood-player")
        self.desk = {"wayland": Wayland, "x11": X11, "windows": Windows}[where]()
        self.failed = False

    def say(self, ok, what):
        self.failed |= not ok
        print(("ok    " if ok else "FAIL  ") + what, flush=True)

    def play(self, path):
        self.app = subprocess.Popen([str(self.binary), str(path)], env=self.desk.app_env)
        for _ in range(100):
            time.sleep(0.2)
            if self.app.poll() is not None:
                return False
            try:
                self.desk.rect()
                time.sleep(4)
                return self.app.poll() is None
            except (IndexError, subprocess.CalledProcessError):
                pass
        return False

    def picture(self, name):
        """What the window shows, as RGB."""
        path = self.shots / f"{name}.png"
        self.desk.grab(str(path))
        x, y, w, h = self.desk.rect()
        return w, h, output("ffmpeg", "-v", "error", "-i", str(path), "-vf", f"crop={w}:{h}:{x}:{y}:exact=1",
                            "-f", "rawvideo", "-pix_fmt", "rgb24", "-")

    def fills(self, picture):
        """The test pattern is red on the left and cyan on the right."""
        w, h, rgb = picture

        def near(x, colour):
            at = 3 * (h // 3 * w + x)
            return all(abs(a - b) < 60 for a, b in zip(rgb[at:at + 3], colour))
        return near(8, RED) and near(w - 8, CYAN)

    def loudness(self):
        raw = subprocess.Popen(["parec", "-d", "@DEFAULT_MONITOR@", "--format=s16le", "--channels=1"], stdout=subprocess.PIPE)
        time.sleep(2)
        raw.terminate()
        sound = array.array("h", raw.communicate()[0][:88200])
        return max(map(abs, sound), default=0)

    def quit(self, what):
        self.desk.key("Escape")
        try:
            code = self.app.wait(10)
        except subprocess.TimeoutExpired:
            code = "none, still running"
        self.say(code == 0, f"{what} (exit code {code})")

    def run(self):
        if not self.play(clip("long", 60)):
            return self.say(False, f"a window opens (exit code {self.app.poll()})")
        self.say(True, "a window opens")
        first = self.picture("1-playing")
        time.sleep(0.5)
        self.say(self.fills(first), "the picture fills it, in the right colours")
        self.say(first != self.picture("2-later"), "the picture moves")
        if "PULSE_SERVER" in os.environ:
            self.say((loud := self.loudness()) > 1000, f"sound plays (peak {loud})")
        self.desk.key("space")
        time.sleep(1)
        paused = self.picture("3-paused")
        time.sleep(1)
        self.say(paused == self.picture("3-still-paused"), "Space pauses")
        if "PULSE_SERVER" in os.environ:
            self.say((loud := self.loudness()) < 10, f"and the sound stops (peak {loud})")
        self.desk.key("Right")
        time.sleep(1.5)
        self.say(paused != self.picture("4-skipped"), "Right skips")
        self.desk.key("space")
        self.desk.resize(960, 540)
        time.sleep(1.5)
        small = self.picture("5-resized")
        self.say(small[:2] == (960, 540) and self.fills(small), f"the picture follows a resize ({small[0]}x{small[1]})")
        self.desk.key("f")
        time.sleep(2)
        full = self.picture("6-full-screen")
        self.say(full[0] > 960 and full[1] > 540, f"F fills the screen ({full[0]}x{full[1]})")
        self.desk.key("f")
        time.sleep(2)
        back = self.picture("7-window-again")
        self.say(back[:2] == (960, 540), f"and again goes back ({back[0]}x{back[1]})")
        self.quit("Escape quits")

        self.say(self.play(clip("short", 3)), "a short video plays")
        time.sleep(3)
        self.say(self.app.poll() is None, "it's still open once the video ends")
        self.quit("and quits")

        broken = OUT / "check-broken.mkv"
        broken.write_text("not a video")
        self.say(self.play(broken), "a broken file doesn't crash it")
        self.quit("and quits")


GPU = {}


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("where", choices=["wayland", "x11", "windows"])
    parser.add_argument("--driver", help="wayland: the Vulkan driver file to use")
    args = parser.parse_args()
    if args.driver:
        GPU["VK_DRIVER_FILES"] = args.driver
    check = Check(args.where)
    try:
        check.run()
    finally:
        if check.app.poll() is None:
            check.app.kill()
        check.desk.close()
    sys.exit(check.failed)


if __name__ == "__main__":
    main()
