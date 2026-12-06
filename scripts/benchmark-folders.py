#!/usr/bin/env python3
"""Compare first mapped Wayland window and process-tree RSS after six seconds under Hyprland."""
import argparse
import json
import os
from pathlib import Path
import shutil
import signal
import statistics
import subprocess
import tempfile
import time

import psutil


def measure(binary, directory, profile):
    profile.mkdir()
    runtime = profile / "runtime"
    runtime.mkdir(mode=0o700)
    # Each test D-Bus session owns its AT-SPI and GVfs sockets. Share only the
    # Wayland display with the compositor.
    display = Path(os.environ["XDG_RUNTIME_DIR"]) / os.environ["WAYLAND_DISPLAY"]
    env = dict(os.environ, HOME=str(profile), XDG_RUNTIME_DIR=str(runtime),
               WAYLAND_DISPLAY=str(display), XDG_CONFIG_HOME=str(profile / "config"),
               XDG_CACHE_HOME=str(profile / "cache"), XDG_DATA_HOME=str(profile / "data"),
               GDK_BACKEND="wayland", QT_QPA_PLATFORM="wayland")
    started = time.monotonic()
    with (profile / "process.log").open("wb") as log:
        proc = subprocess.Popen(["dbus-run-session", "--", binary, str(directory)], env=env,
                                start_new_session=True, stdout=log, stderr=log)
        try:
            process = psutil.Process(proc.pid)
            while time.monotonic() - started < 25:
                children = {p.pid for p in process.children(recursive=True)}
                windows = json.loads(subprocess.check_output(["hyprctl", "-j", "clients"]))
                win = next((w for w in windows if w["pid"] in children and w["mapped"]
                            and not w["xwayland"] and Path(binary).name.lower() in w["class"].lower()), None)
                if win:
                    break
                if proc.poll() is not None:
                    raise RuntimeError(log.name + " · el programa terminó sin ventana")
                time.sleep(.025)
            else:
                raise RuntimeError(log.name + " · no apareció la ventana")
            mapped = time.monotonic() - started
            time.sleep(6)
            app = psutil.Process(win["pid"])
            kib = 0
            for child in [app, *app.children(recursive=True)]:
                try:
                    kib += child.memory_info().rss // 1024
                except psutil.NoSuchProcess:
                    continue
            return {"window_s": round(mapped, 3), "tree_rss_mib": round(kib / 1024, 1)}
        finally:
            try:
                os.killpg(proc.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            proc.wait(timeout=10)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tanatl", default="src-tauri/target/release/tanatl")
    parser.add_argument("--thunar", default="thunar")
    parser.add_argument("--dolphin", default="dolphin")
    parser.add_argument("--entries", type=int, default=12000)
    parser.add_argument("--runs", type=int, default=3)
    options = parser.parse_args()
    programs = {key: shutil.which(str(value)) for key, value in vars(options).items()
                if key in ("tanatl", "thunar", "dolphin")}
    if not all(programs.values()):
        parser.error("Se necesitan los tres ejecutables")
    results = {key: [] for key in programs}
    with tempfile.TemporaryDirectory(prefix="tanatl-benchmark-") as temp:
        base = Path(temp)
        directory = base / "Archivos"
        directory.mkdir()
        for index in range(options.entries):
            (directory / f"elemento-{index:05}.txt").touch()
        apps = list(programs)
        for run in range(options.runs):
            for key in apps:
                sample = measure(programs[key], directory, base / f"{key}-{run}")
                results[key].append(sample)
                print(key, sample, flush=True)
            apps = apps[1:] + apps[:1]
    medians = {key: {metric: statistics.median(r[metric] for r in samples)
                     for metric in samples[0]} for key, samples in results.items()}
    print(json.dumps({"entries": options.entries, "runs": options.runs, "medians": medians}))


if __name__ == "__main__":
    main()
