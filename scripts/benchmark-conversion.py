#!/usr/bin/env python3
"""Mide FFmpeg con el mismo clip y opciones de video de Tanatl sobre un temporal."""
import json
import os
from pathlib import Path
import platform
import resource
import statistics
import subprocess
import tempfile
import time


def limits():
    resource.setrlimit(resource.RLIMIT_AS, (1536 << 20, 1536 << 20))
    resource.setrlimit(resource.RLIMIT_FSIZE, (128 << 20, 128 << 20))


def main():
    with tempfile.TemporaryDirectory(prefix="tanatl-bench-") as tmp:
        source = Path(tmp) / "input.mp4"
        output = Path(tmp) / "output.mp4"
        ffmpeg = ["ffmpeg", "-v", "error", "-nostdin", "-n"]
        subprocess.run([*ffmpeg, "-f", "lavfi", "-i", "testsrc2=size=1280x720:rate=30:duration=4",
                        "-c:v", "libx264", "-threads", "1", "-preset", "ultrafast", source],
                       check=True, timeout=60, preexec_fn=limits)
        times = {threads: [] for threads in (1, 2, 4)}
        for order in [(1, 2, 4), (4, 1, 2), (2, 4, 1)]:
            for threads in order:
                start = time.monotonic()
                subprocess.run([*ffmpeg, "-threads", "1", "-i", source, "-filter_threads", "1",
                                "-vf", "scale=-2:720", "-c:v", "libx264", "-preset", "veryfast",
                                "-pix_fmt", "yuv420p", "-crf", "20", "-threads", str(threads),
                                "-movflags", "+faststart", output], check=True, timeout=60, preexec_fn=limits)
                times[threads].append(round(time.monotonic() - start, 3))
                probe = subprocess.check_output(["ffprobe", "-v", "error", "-show_entries", "stream=nb_frames,height",
                                                 "-of", "json", output], timeout=10)
                stream = json.loads(probe)["streams"][0]
                assert stream["height"] == 720 and stream["nb_frames"] == "120"
                output.unlink()
        print(json.dumps({
            "host": platform.node(), "kernel": platform.release(), "cpus": len(os.sched_getaffinity(0)),
            "ffmpeg": subprocess.check_output(["ffmpeg", "-version"], text=True).splitlines()[0],
            "filesystem": subprocess.check_output(["stat", "-f", "-c", "%T", tmp], text=True).strip(),
            "seconds": times, "medianSeconds": {n: statistics.median(v) for n, v in times.items()},
        }, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
