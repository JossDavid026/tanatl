#!/usr/bin/env python3
"""Measure native Wayland windows with fresh profiles and a shared mixed-file fixture."""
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


from process_memory import sample_tree, mib


def measure(name, binary, directory, profile, settle_seconds=0):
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
            app = psutil.Process(win["pid"])
            _, _, start_cpu = sample_tree(app)
            start_work = time.monotonic()
            peak = 0
            for _ in range(8):
                stats, _, _ = sample_tree(app)
                peak = max(peak, stats["rss"])
                time.sleep(0.5)
            _, _, first_cpu = sample_tree(app)
            work_elapsed = time.monotonic() - start_work
            work_cpu = sum(max(0, value-start_cpu.get(pid, 0)) for pid, value in first_cpu.items())
            if settle_seconds:
                time.sleep(settle_seconds)
                _, _, first_cpu = sample_tree(app)
            start_idle = time.monotonic()
            time.sleep(2)
            stats, groups, last_cpu = sample_tree(app)
            elapsed = time.monotonic() - start_idle
            cpu = sum(max(0, value-first_cpu.get(pid, 0)) for pid, value in last_cpu.items())
            if name == "tanatl":
                # A mapped explorer can still be showing HOME after a startup error.
                sessions = list((profile / "config").glob("*/session.json"))
                if len(sessions) != 1:
                    raise RuntimeError("Tanatl no guardó la sesión de la carpeta de prueba.")
                session = json.loads(sessions[0].read_text())
                active = session["tabs"][session["panes"][0]]
                if active["path"] != str(directory):
                    raise RuntimeError("Tanatl abrió una carpeta distinta del escenario medido.")
            return {"window_s": round(mapped, 3),
                    **{f"tree_{k}_mib": mib(v) for k, v in stats.items()},
                    "sampled_peak_rss_mib": mib(max(stats["rss"], peak)),
                    "cpu_first_4s_pct": round(100 * work_cpu / work_elapsed, 1),
                    "cpu_last_2s_pct": round(cpu * 100 / elapsed, 1),
                    "groups_mib": {role: {k: mib(v) for k, v in metrics.items()}
                                   for role, metrics in groups.items()}}
        finally:
            try:
                os.killpg(proc.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            proc.wait(timeout=10)


def populate(directory, count, video):
    from smoke import png, pdf
    templates = {"png": png(), "pdf": pdf(), "mp4": video, "txt": b"Tanatl\n"}
    for i in range(count):
        kind = {0: "png", 1: "pdf", 2: "mp4"}.get(i % 64, "txt")
        (directory / f"elemento-{i:06}.{kind}").write_bytes(templates[kind])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tanatl", default="src-tauri/target/release/tanatl")
    parser.add_argument("--thunar", default="thunar")
    parser.add_argument("--dolphin", default="dolphin")
    parser.add_argument("--apps", nargs="+", choices=("tanatl", "thunar", "dolphin"),
                        default=["tanatl", "thunar", "dolphin"])
    parser.add_argument("--entries", type=int, default=12000)
    parser.add_argument("--sizes", nargs="+", type=int)
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--settle-seconds", type=int, default=0,
                        help="Espera adicional sin interacción antes de medir los dos últimos segundos de CPU.")
    parser.add_argument("--json", type=Path)
    options = parser.parse_args()
    programs = {name: shutil.which(getattr(options, name)) for name in options.apps}
    sizes = options.sizes or [options.entries]
    if not all(programs.values()) or min(sizes) < 1 or options.runs < 1 or options.settle_seconds < 0:
        parser.error("Comprueba los ejecutables, los tamaños y el número de repeticiones.")
    reports = []
    with tempfile.TemporaryDirectory(prefix="tanatl-benchmark-") as tmp:
        base = Path(tmp)
        clip = base / "fixture.mp4"
        subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i",
                        "color=c=blue:s=32x32:r=2", "-t", "1", str(clip)], check=True)
        for size in sizes:
            with tempfile.TemporaryDirectory(dir=base) as scenario:
                folder = Path(scenario) / "Archivos"
                folder.mkdir()
                populate(folder, size, clip.read_bytes())
                results = {key: [] for key in programs}
                apps = list(programs)
                for run in range(options.runs):
                    for name in apps:
                        sample = measure(name, programs[name], folder, Path(scenario) / f"{name}-{run}",
                                         options.settle_seconds)
                        results[name].append(sample)
                        print(size, name, sample, flush=True)
                    apps = apps[1:] + apps[:1]
                medians = {key: {k: statistics.median(sample[k] for sample in values)
                                  for k in values[0] if all(isinstance(v[k], (float, int)) for v in values)}
                           for key, values in results.items()}
                report = {"entries": size, "samples": results, "medians": medians}
                if options.settle_seconds:
                    report["settle_seconds"] = options.settle_seconds
                reports.append(report)
                if options.json:
                    options.json.write_text(json.dumps(reports, indent=2) + "\n")
    print(json.dumps(reports, ensure_ascii=False))


if __name__ == "__main__":
    main()
