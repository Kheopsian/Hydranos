#!/usr/bin/env python3
"""Run tools/scale/run.py at several torrent counts, one after another, and
collect one table: the scale ladder (100 to 1000 torrents by default), or
other counts with --counts.

Each count is a full run.py run, with its own catalogue, fresh volumes and
results directory, so nothing carries over between tiers. The ladder stops
at the first tier that fails, and keeps what finished.

    python tools/scale/ladder.py --work /path/to/scale-work --image hydranos-bench:main-<sha>
    python tools/scale/ladder.py --work /path/to/scale-work --client qbittorrent --counts 10000
    python tools/scale/ladder.py --work /path/to/scale-work --counts 0,1,2,3,4,5,10,15,20,30,50

Writes <work>/ladder-<client>-<stamp>/ladder.md and ladder.json.
"""

import argparse
import glob
import json
import os
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
RUN = os.path.join(HERE, "run.py")


def dig(d, path):
    for k in path.split("."):
        if not isinstance(d, dict):
            return None
        d = d.get(k)
    return d


def row(res):
    """The numbers one tier contributes to the table, from its run-1 result.json."""
    st = res.get("steady") or {}
    tot = (res.get("by_kind") or {})
    # Clean torrents and cross-seeds are the ones that should be seeding (README).
    good = {}
    for k in ("clean", "cross_seed"):
        for s, n in (tot.get(k) or {}).items():
            good[s] = good.get(s, 0) + n
    seeding_clean = good.get("seeding", 0)
    n_clean = sum(good.values()) if good else None
    faulty = {k: v for k, v in tot.items() if k.startswith("fault_")}
    return {
        "add_s": res.get("add_s"),
        "add_per_s": res.get("add_per_s"),
        "add_mode": res.get("add_mode"),
        "checks_done_after_add_s": res.get("checks_done_after_add_s"),
        "first_start_ready_s": res.get("first_start_ready_s"),
        "payload_load_s": res.get("payload_load_s"),
        "mem_working_set_after_checks": dig(res, "mem_after_check.working_set"),
        "mem_private_after_checks": dig(res, "mem_after_check.private"),
        "steady_mem_private_median": st.get("mem_private_median"),
        "steady_mem_file_median": st.get("mem_file_median"),
        "steady_mem_working_set_median": st.get("mem_working_set_median"),
        "steady_mem_working_set_max": st.get("mem_working_set_max"),
        "steady_cpu_cores_mean": st.get("cpu_cores_mean"),
        "steady_tracker_rate_per_s": dig(st, "tracker.all_per_s"),
        "announce_needed_per_s": st.get("announce_needed_per_s"),
        "graceful_stop_s": dig(res, "graceful_restart.stop_s"),
        "graceful_ready_s": dig(res, "graceful_restart.ready_s"),
        "kill_ready_s": dig(res, "kill_restart.ready_s"),
        "clean_seeding": "%s of %s" % (seeding_clean, n_clean) if n_clean is not None else None,
        "faulty_states": faulty,
        "log_violations": dig(res, "log_analysis.violations_total"),
        "announce_check": {True: "ok", False: "FAILED"}.get((res.get("announce_check") or {}).get("ok")),
        "client_version": res.get("client_version") or res.get("hydranos_version"),
        "harness": res.get("harness"),
        "image_id": res.get("image_id"),
        "params": res.get("params"),
        "error": res.get("error"),
    }


def table(rows):
    cols = ["count", "add_s", "add_per_s", "checks_done_after_add_s", "mem_private_after_checks",
            "steady_mem_private_median", "steady_mem_file_median", "steady_mem_working_set_median", "steady_cpu_cores_mean", "steady_tracker_rate_per_s",
            "graceful_stop_s", "graceful_ready_s", "kill_ready_s", "clean_seeding", "announce_check", "log_violations"]
    out = ["| " + " | ".join(cols) + " |", "|" + "---|" * len(cols)]
    for r in rows:
        out.append("| " + " | ".join("" if r.get(c) is None else str(r[c]) for c in cols) + " |")
    return "\n".join(out)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--work", required=True)
    ap.add_argument("--image", help="Hydranos image to test (client hydranos only)")
    ap.add_argument("--client", default="hydranos", choices=["hydranos", "qbittorrent", "transmission", "rtorrent"])
    ap.add_argument("--counts", default="100,200,300,500,1000")
    ap.add_argument("--avg-kib", type=int, default=20,
                    help="mean payload per torrent; 20 keeps 300k near 6 GB of payload (default 20)")
    ap.add_argument("--interval", type=int, default=300,
                    help="announce interval the tracker advertises (default 300, the shortest qBittorrent keeps to)")
    ap.add_argument("--warmup", type=int, default=60,
                    help="seconds between the checks and the measured window (default 60; above about 6000 "
                         "torrents Hydranos needs 1800 to have announced them all)")
    ap.add_argument("--steady", type=int, default=330,
                    help="measured seconds per tier, at least one interval (default 330)")
    ap.add_argument("--tracker-profile", default="clean", choices=["default", "clean"],
                    help="clean (default): no injected faults, so the curve has no random noise")
    ap.add_argument("--outage-at", type=int, default=120, help="outage starts this many s into steady state")
    ap.add_argument("--outage-for", type=int, default=0, help="outage length, s (default 0: none)")
    ap.add_argument("--settle", type=int, default=30, help="seconds after each restart before the next step")
    ap.add_argument("--check-timeout", type=int, default=28800,
                    help="seconds to wait for hash checks (default 8 h: qBittorrent hashes ~1.5 torrents/s)")
    ap.add_argument("--cpus", default="4")
    ap.add_argument("--mem", default="4g")
    ap.add_argument("--curve", action="store_true",
                    help="memory curve only: 30 s warm-up, 60 s measured, no restarts (CPU is not meaningful)")
    a = ap.parse_args()
    if a.curve:
        a.warmup, a.steady = 30, 60
    elif a.steady < a.interval:
        raise SystemExit("--steady must be at least --interval, or the announces cannot be checked")
    work = os.path.abspath(a.work)
    stamp = time.strftime("%Y%m%d-%H%M%S")
    out = os.path.join(work, "ladder-%s-%s" % (a.client, stamp))
    os.makedirs(out, exist_ok=True)
    rows, log = [], []
    for c in [int(x) for x in a.counts.split(",") if x.strip()]:
        cmd = [sys.executable, RUN, "--work", work, "--count", str(c), "--avg-kib", str(a.avg_kib),
               "--steady", str(a.steady), "--interval", str(a.interval), "--warmup", str(a.warmup),
               "--tracker-profile", a.tracker_profile, "--client", a.client, "--runs", "1",
               "--cpus", a.cpus, "--mem", a.mem, "--check-timeout", str(a.check_timeout),
               "--outage-at", str(a.outage_at), "--outage-for", str(a.outage_for), "--settle", str(a.settle)]
        if a.curve:
            cmd += ["--no-restart"]
        if a.client == "hydranos" and a.image:
            cmd += ["--image", a.image]
        before = set(glob.glob(os.path.join(work, "results", "*")))
        t0 = time.time()
        rc = subprocess.run(cmd).returncode
        new = sorted(set(glob.glob(os.path.join(work, "results", "*"))) - before)
        rdir = new[-1] if new else None
        entry = {"count": c, "rc": rc, "seconds": round(time.time() - t0), "results": rdir}
        res_path = os.path.join(rdir or "", "run-1", "result.json")
        if rc == 0 and os.path.exists(res_path):
            with open(res_path, encoding="utf-8") as fh:
                res = json.load(fh)
            rows.append(dict(row(res), count=c))
            entry["row"] = rows[-1]
        else:
            entry["row"] = {"count": c, "error": "run.py exit %s" % rc}
            rows.append(entry["row"])
        log.append(entry)
        with open(os.path.join(out, "ladder.json"), "w", encoding="utf-8") as fh:
            json.dump({"client": a.client, "args": vars(a), "tiers": log}, fh, indent=1)
        with open(os.path.join(out, "ladder.md"), "w", encoding="utf-8") as fh:
            fh.write("# %s, ladder\n\n%s\n" % (a.client, table(rows)))
        if rc != 0:
            print("tier %d failed (exit %s), stopping; what finished is in %s" % (c, rc, out), flush=True)
            break
    print(open(os.path.join(out, "ladder.md"), encoding="utf-8").read(), flush=True)
    print("written: %s" % os.path.join(out, "ladder.md"))


if __name__ == "__main__":
    main()
