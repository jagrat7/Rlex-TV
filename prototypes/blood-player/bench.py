#!/usr/bin/python3
"""PROTOTYPE: Rlex's player against the Blood one, on the hidden desktop of scripts/verify/rlex.

  cargo build --release && prototypes/blood-player/build.sh && prototypes/blood-player/bench.py

Each run opens a fresh desktop and plays the same 60 fps clip, filling the window, on the Intel
GPU (BENCH_DRIVER names another Vulkan driver file, BENCH_FILM another video). CPU and memory come from /proc. Frames are the window's commits to the compositor, counted in
a run of their own (WAYLAND_DEBUG) so the logging doesn't weigh on the CPU figures.
"""

import argparse
import importlib.util
import json
import os
import re
import shutil
import statistics
import subprocess
import sys
import time
from importlib.machinery import SourceFileLoader
from pathlib import Path

sys.dont_write_bytecode = True
os.environ["RLEX_VERIFY"] = "blood-bench"
REPO = Path(__file__).resolve().parents[2]
OUT = REPO / "target/blood-player"
loader = SourceFileLoader("verify", str(REPO / "scripts/verify/rlex"))
V = importlib.util.module_from_spec(importlib.util.spec_from_loader("verify", loader))
loader.exec_module(V)
V.BIN = REPO / "target/release/rlex"
V.build = lambda: None
FIXTURES = V.fixtures
EPISODE = V.RUN / "library/TV/Zorbl Quux/Season 1/Zorbl.Quux.S01E01.mkv"
DRIVERS = sorted(Path("/usr/share/vulkan/icd.d").glob("intel_icd*.json"))
GPU = {"VK_DRIVER_FILES": os.environ.get("BENCH_DRIVER", ":".join(map(str, DRIVERS)))}
SETTLE_SECONDS = 10
SIZES = {"1080p": (1920, 1080), "4K": (3840, 2160)}


def clip(name):
    if film := os.environ.get("BENCH_FILM"):
        return Path(film)
    path = OUT / f"{name}.mkv"
    if not path.exists():
        w, h = SIZES[name]
        part = path.with_suffix(".part.mkv")
        subprocess.run(
            ["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", f"testsrc2=s={w}x{h}:r=60", "-f", "lavfi", "-i",
             "sine", "-t", "90", "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p", "-c:a", "aac",
             str(part)], check=True)
        part.rename(path)
    return path


def ticks(pid):
    fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    return (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")


def intel(pid):
    """Seconds the Intel GPU has spent drawing for this process."""
    clients = {}
    for fd in Path(f"/proc/{pid}/fdinfo").iterdir():
        try:
            text = fd.read_text()
        except OSError:
            continue
        if (client := re.search(r"drm-client-id:\s*(\d+)", text)) and (ns := re.search(r"drm-engine-render:\s*(\d+)", text)):
            clients[client[1]] = int(ns[1])
    return sum(clients.values()) / 1e9


def load(pid, seconds):
    """Percent of one CPU core, and of the GPU."""
    before, start = (ticks(pid), intel(pid)), time.monotonic()
    time.sleep(seconds)
    after, took = (ticks(pid), intel(pid)), time.monotonic() - start
    return [100 * (b - a) / took for a, b in zip(before, after)]


def memory(pid):
    return int(re.search(r"^Pss:\s+(\d+)", Path(f"/proc/{pid}/smaps_rollup").read_text(), re.M)[1]) / 1024


def commits(log, start):
    """When the busiest surface showed a new picture, in ms."""
    times, attached = {}, set()
    with open(log, errors="replace") as lines:
        lines.seek(start)
        for line in lines:
            if m := re.search(r"\[\s*(?:(\d+):(\d+):)?([\d.]+)\].*wl_surface[#@](\d+)\.(attach|commit)\(", line):
                clock, surface, call = float(m[3]), m[4], m[5]
                # libwayland 1.26 logs the time of day, older ones milliseconds.
                at = (int(m[1]) * 3600 + int(m[2]) * 60 + clock) * 1000 if m[1] else clock
                if call == "attach":
                    attached.add(surface)
                elif surface in attached:
                    attached.discard(surface)
                    times.setdefault(surface, []).append(at)
    return max(times.values(), key=len, default=[])


def run(app, size, frames, seconds):
    if V.RUN.exists():
        V.die(f"{V.RUN} already exists: another benchmark is running, or one was cut short")
    V.WIDTH, V.HEIGHT = SIZES[size]
    source = clip(size)

    def fixtures(port):
        FIXTURES(port)
        shutil.copy(source, EPISODE)

    V.fixtures = fixtures
    extra = GPU | ({"WAYLAND_DEBUG": "client"} if frames else {})
    app_env = V.app_env
    V.app_env = lambda **more: app_env(**more) | GPU
    result = {"app": app, "size": size}
    try:
        V.up(argparse.Namespace(empty=False))
        st = V.state()
        os.kill(st["app"], 15)
        V.until(lambda: not V.alive(st["app"]), 10, "Rlex to quit")
        log = V.RUN / "app.log"
        if app == "blood":
            pid = subprocess.Popen([str(OUT / "blood-player"), str(EPISODE)], env=st["env"] | extra,
                                   stdout=open(log, "a"), stderr=subprocess.STDOUT, start_new_session=True).pid
        else:
            V.STATE.write_text(json.dumps(st | {"env": st["env"] | extra}))
            V.launch()
            pid = V.state()["app"]
            V.STATE.write_text(json.dumps(V.state() | {"env": st["env"]}))
            click = lambda name, nth=None: V.click(argparse.Namespace(name=name, nth=nth, role=None, has=False))
            click("My Library")
            click("Zorbl Quux")
            time.sleep(3)
            result |= {"idle_cpu": load(pid, 5)[0], "idle_memory": memory(pid)}
            click("Play", 1)
            V.wait(argparse.Namespace(text="Pause", gone=False, timeout=20))
        time.sleep(SETTLE_SECONDS)
        if frames:
            start = log.stat().st_size
            time.sleep(seconds)
            at = commits(log, start)
            gaps = sorted(b - a for a, b in zip(at, at[1:]))
            result |= {"fps": 1000 * len(gaps) / (at[-1] - at[0]), "worst_gap": gaps[int(len(gaps) * .99)],
                       "late": sum(g > 25 for g in gaps) / len(gaps) * 100}
        else:
            result |= dict(zip(("cpu", "gpu"), load(pid, seconds))) | {"memory": memory(pid)}
        if not frames:
            subprocess.run(["grim", str(OUT / f"{app}-{size}.png")], env=st["env"], check=True)
    finally:
        V.app_env = app_env
        if V.RUN.exists():
            V.down(None)
    print(json.dumps(result), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--seconds", type=float, default=20)
    parser.add_argument("--sizes", nargs="+", choices=SIZES, default=list(SIZES))
    parser.add_argument("--one", nargs=3, help=argparse.SUPPRESS)
    args = parser.parse_args()
    if not DRIVERS:
        V.die("no Intel Vulkan driver in /usr/share/vulkan/icd.d")
    if args.one:
        app, size, kind = args.one
        return run(app, size, kind == "frames", args.seconds)
    results = []
    for size in args.sizes:
        for i in range(args.runs):
            for app in ("rlex", "blood") if i % 2 == 0 else ("blood", "rlex"):
                for kind in ("load", "frames"):
                    # A process each: the accessibility library stays with the first desktop it saw.
                    done = subprocess.run([__file__, "--seconds", str(args.seconds), "--one", app, size, kind],
                                          stdout=subprocess.PIPE, text=True, check=True)
                    print(line := done.stdout.splitlines()[-1], flush=True)
                    results.append(json.loads(line))
    (OUT / "results.json").write_text(json.dumps(results, indent=1))
    print("\nmedian (lowest–highest)")
    for size in args.sizes:
        for app in ("rlex", "blood"):
            mine = [r for r in results if (r["app"], r["size"]) == (app, size)]
            for key in ("fps", "late", "worst_gap", "cpu", "gpu", "memory", "idle_cpu", "idle_memory"):
                if got := [r[key] for r in mine if key in r]:
                    print(f"{size:6}{app:6}{key:12}{statistics.median(got):8.1f} ({min(got):.1f}–{max(got):.1f})")


if __name__ == "__main__":
    main()
