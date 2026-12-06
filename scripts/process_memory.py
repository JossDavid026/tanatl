"""Linux process-tree measurements for the Tanatl benchmark tools."""
from pathlib import Path

import psutil


def sample_tree(app):
    totals = {"rss": 0, "pss": 0, "uss": 0}
    groups = {}
    cpu = {}
    for child in [app, *app.children(recursive=True)]:
        try:
            name = child.name()
            group = "main" if child.pid == app.pid else (
                "webkit" if "webkit" in name.lower() else "helpers")
            rss = child.memory_info().rss
            # Kernel rollups include shared mappings proportionally in PSS.
            # A protected process makes the corresponding total unavailable.
            try:
                fields = dict(line.split(":", 1) for line in
                              Path(f"/proc/{child.pid}/smaps_rollup").read_text().splitlines()[1:])
                kib = lambda key: int(fields[key].split()[0])
                pss = kib("Pss") * 1024
                uss = sum(kib(k) for k in ("Private_Clean", "Private_Dirty", "Private_Hugetlb")) * 1024
            except (OSError, KeyError):
                pss = uss = None
            times = child.cpu_times()
            cpu[(child.pid, child.create_time())] = times.user + times.system
        except (psutil.AccessDenied, psutil.NoSuchProcess):
            continue
        group_mem = groups.setdefault(group, {"rss": 0, "pss": 0, "uss": 0})
        for key, value in (("rss", rss), ("pss", pss), ("uss", uss)):
            for bucket in (group_mem, totals):
                if value is None or bucket[key] is None:
                    bucket[key] = None
                else:
                    bucket[key] += value
    return totals, groups, cpu


def mib(n):
    return None if n is None else round(n / 1048576, 1)
