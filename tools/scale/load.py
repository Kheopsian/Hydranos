#!/usr/bin/env python3
"""Load test: each client takes the same torrents, one client at a time.

    python tools/scale/load.py --work /abs/workdir --count 10000 --image hydranos-bench:main-<sha>

Per client, on fresh volumes: start, add everything, wait for the checks
(add + check time), wait until every torrent has had a successful announce,
count the announces over one interval (observed against needed, N / 300 s),
read the private memory (anon + kernel + sock), stop gracefully (timed), start
again and time until the API answers AND lists every torrent. A stage that
fails or passes its cap is written down with how far it got; the client stays
in the table.

qBittorrent is told to skip the hash check (it checks about one torrent a
second); the others hash what they are given.

Writes <work>/load-<count>-<stamp>/{load.json,load.md} and a folder per client.
"""

import argparse
import json
import os
import statistics
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import quick  # noqa: E402
import run  # noqa: E402
import sample  # noqa: E402
import trackers  # noqa: E402

INTERVAL = 300
CHECK_CAP = 3600
ANNOUNCE_CAP = 1800  # from the end of the add
WINDOW = 330
READY_CAP = 3600
TRACKER_CAP = 0  # --tracker-cap: announces/s each tracker host accepts, 0 = no limit


def announces(path):
    """(time, info hash) of every successful announce but the stopped ones."""
    with open(path, "rb") as fh:
        for line in fh:
            try:
                x = json.loads(line)
            except ValueError:
                continue
            if (x.get("path", "").endswith("/announce") and 200 <= x.get("st", 0) < 300
                    and x.get("fault") != "failure" and x.get("ev") != "stopped"):
                yield x["ts"], x.get("ih")


def pushback(path):
    """Over the whole log: 429s received, announces that came before the
    Retry-After of an earlier 429 (same host and info hash; and, looser, same
    host from the same client address), accepted announces and their span."""
    n429 = viol = viol_host = ok = 0
    until, until_host = {}, {}
    first = last = None
    with open(path, "rb") as fh:
        for line in fh:
            try:
                x = json.loads(line)
            except ValueError:
                continue
            if not x.get("path", "").endswith("/announce") or x.get("ev") == "stopped":
                continue
            ts, h, ih, st = x["ts"], x.get("host"), x.get("ih"), x.get("st", 0)
            if until.get((h, ih), 0) > ts:
                viol += 1
            if until_host.get((h, x.get("ip")), 0) > ts:
                viol_host += 1
            if st == 429:
                n429 += 1
                try:
                    ra = float(x.get("ra") or 0)
                except ValueError:
                    ra = 0
                until[(h, ih)] = ts + ra
                until_host[(h, x.get("ip"))] = ts + ra
            elif 200 <= st < 300 and x.get("fault") != "failure":
                ok += 1
                first = ts if first is None else first
                last = ts
    span = (last - first) if first is not None else 0
    return {"http_429": n429, "violations": viol, "violations_host": viol_host, "accepted": ok,
            "accepted_span_s": round(span, 1), "accepted_per_s": round(ok / span, 2) if span > 0 else None}


def held(r):
    """How many torrents the client lists. Raises while the API is not up."""
    if r.svc == "hydranos":
        if not (r.startup() or {}).get("ready"):
            raise OSError("not ready")
        return r.total()
    return len(r.impl.rows())


def memory(r, seconds=30):
    t0 = time.time()
    time.sleep(seconds)
    out = {}
    for key in ("mem_private", "mem_anon", "mem_kernel", "mem_file"):
        xs = [x[key] for x in r.sampler.rows if x["ts"] >= t0 and isinstance(x.get(key), int)]
        out[key] = int(statistics.median(xs)) if xs else None
    return out


def stages(a, r, n, res):
    """Fills res as it goes, so what was reached survives a failure."""
    res["stage"] = "start"
    r.down()
    r.trk.up()
    r.dc("run", "--rm", "loader", capture=True)
    r.prepare_config()
    t = time.time()
    r.dc("up", "-d", r.svc, capture=True)
    r.cid = r.dc.container(r.svc)
    r.sampler = sample.Sampler(r.cid, os.path.join(r.dir, "samples.csv"), None, None, 2.0)
    r.sampler.start()
    run.wait_for(r.startup, 180, 0.5, "%s to answer" % r.svc)
    if r.svc == "hydranos":
        r.wait_ready(300)
    res["empty_start_s"] = round(time.time() - t, 1)
    r.setup()
    r.record_settings()
    res["settings"] = r.r.get("settings")
    if r.svc == "hydranos":
        res["version"] = "%s (%s)" % (r.r.get("hydranos_version"), a.image)
    else:
        res["version"] = r.impl.ready()[1]
    res["image"] = run.docker_out("inspect", "-f", "{{.Config.Image}}", r.cid)

    res["stage"] = "add"
    t_add = time.time()
    step = {}
    quick.SKIP_CHECK_FROM = 1
    took = quick.add(r, r.manifest["torrents"], step)
    res["skip_checking"] = bool(step.get("skip_checking"))
    res["add_s"] = round(time.time() - t_add, 1)
    res["added"] = took

    res["stage"] = "check"
    quiet = 0
    while quiet < 3:
        checking, total = r.progress()
        quiet = quiet + 1 if checking == 0 and total >= n else 0
        res["checking"], res["held"] = checking, total
        if time.time() - t_add > CHECK_CAP:
            raise RuntimeError("checks not done after %d s (%d checking, %d held)" % (CHECK_CAP, checking, total))
        time.sleep(3)
    res["add_check_s"] = round(time.time() - t_add, 1)

    res["stage"] = "announce"
    announced = quick.Announced(r.trk.log_host)
    want = {x["info_hash"] for x in r.manifest["torrents"]}
    end = time.time() + ANNOUNCE_CAP
    while want - announced.poll() and time.time() < end:
        time.sleep(5)
    res["announced"] = len(want & announced.ok)
    first = {}
    for ts, ih in announces(r.trk.log_host):
        first.setdefault(ih, ts)
    if first:  # from the first to the last torrent's first announce, one clock
        res["first_announces_span_s"] = round(max(first.values()) - min(first.values()), 1)
    res["all_announced_after_add_s"] = round(time.time() - t_add, 1) if res["announced"] >= n else None

    res["stage"] = "steady"
    before = sum(1 for _ in announces(r.trk.log_host))
    t = time.time()
    time.sleep(WINDOW - 30)
    res["mem"] = memory(r, 30)
    count = sum(1 for _ in announces(r.trk.log_host)) - before
    res["announces_per_s"] = round(count / (time.time() - t), 1)
    res["announces_needed_per_s"] = round(n / INTERVAL, 1)
    states = {}
    for k, v in r.states().items():
        if v:
            states[k] = v
    res["states"] = states
    res.update({"tracker_" + k: v for k, v in pushback(r.trk.log_host).items()})

    res["stage"] = "stop"
    r.sampler.stop()
    del r.sampler
    t = time.time()
    r.dc("stop", "-t", "150", r.svc, capture=True)
    res["graceful_stop_s"] = round(time.time() - t, 1)
    res["exit_code"] = run.docker_out("inspect", "-f", "{{.State.ExitCode}}", r.cid)

    res["stage"] = "restart"
    t = time.time()
    r.dc("start", r.svc, capture=True)
    seen, api = 0, None
    while True:
        try:
            seen = held(r)
            api = api if api is not None else round(time.time() - t, 1)
        except (Exception, SystemExit):
            pass
        if seen >= n:
            break
        if time.time() - t > READY_CAP:
            raise RuntimeError("after restart: %d of %d listed after %d s" % (seen, n, READY_CAP))
        time.sleep(0.5)
    res["restart_ready_s"] = round(time.time() - t, 1)
    res["restart_first_answer_s"] = api
    res["checking_after_restart"] = r.progress()[0]
    quiet = 0
    while quiet < 3:  # a client that lost its resume data is not done when it lists them
        checking = r.progress()[0]
        quiet = quiet + 1 if checking == 0 else 0
        if time.time() - t > READY_CAP:
            raise RuntimeError("after restart: still checking %d after %d s" % (checking, READY_CAP))
        time.sleep(1)
    res["restart_checked_s"] = round(time.time() - t, 1)
    res["stage"] = "done"


def one(a, client, out, manifest):
    work = os.path.join(out, client)
    ns = quick.namespace(a, client, work)
    ns.interval, ns.check_timeout = INTERVAL, CHECK_CAP
    if TRACKER_CAP:
        ns.tracker_config = json.dumps({h: {"rate_cap": TRACKER_CAP} for h in trackers.HOSTS})
    cls = run.Run if client == "hydranos" else run.ClientRun
    r = cls(ns, 1, os.path.join(work, "run"), manifest)
    r.dc.project = run.PROJECT + "-" + client
    quick.override(r, "10.233.%d.0/24" % quick.CLIENTS.index(client))
    res = {"client": client, "error": None}
    t = time.time()
    try:
        stages(a, r, len(manifest["torrents"]), res)
    except (Exception, SystemExit) as e:
        res["error"] = "at %s: %s" % (res.get("stage"), str(e)[:600])
        run.log("%s FAILED %s" % (client, res["error"]))
    finally:
        res["wall_s"] = round(time.time() - t)
        if hasattr(r, "sampler"):
            res.setdefault("mem", memory(r, 6))
            r.sampler.stop()
        logs = r.dc("logs", "--no-color", r.svc, capture=True, check=False)
        with open(os.path.join(r.dir, "daemon.log"), "w", encoding="utf-8") as fh:
            fh.write(logs.stdout[-5_000_000:])
        res["restarts_or_oom"] = run.docker_out("ps", "-a", "--filter", "label=com.docker.compose.project=" + r.dc.project,
                                                "--format", "{{.Names}} {{.Status}}")
        if r.trk.tail:
            r.trk.tail.stop()
        r.down()
    return res


ROWS = [("version", "version"), ("add_s", "add, s"), ("add_check_s", "add + check, s"),
        ("skip_checking", "check skipped"), ("announced", "torrents announced"),
        ("all_announced_after_add_s", "all announced, s after add start"),
        ("announces_per_s", "announces/s observed"), ("announces_needed_per_s", "announces/s needed"),
        ("ram", "RAM after load, private MiB"), ("graceful_stop_s", "graceful stop, s"),
        ("restart_ready_s", "restart to API + all listed, s"), ("checking_after_restart", "rechecking after restart"),
        ("restart_checked_s", "restart until no check runs, s"),
        ("tracker_http_429", "429s received"), ("tracker_violations", "announces before Retry-After (same torrent)"),
        ("tracker_violations_host", "announces before Retry-After (same host, any torrent)"),
        ("tracker_accepted_per_s", "accepted announces/s, whole run"),
        ("wall_s", "wall time, s"), ("error", "failure")]


def table(results, n):
    def cell(r, k):
        if k == "ram":
            v = (r.get("mem") or {}).get("mem_private")
            return "-" if v is None else "%.0f" % (v / 2 ** 20)
        v = r.get(k)
        return "-" if v is None else str(v)
    out = ["# %d torrents, one client at a time%s (dev only, single run)" % (n, (", each tracker host capped at %g announces/s" % TRACKER_CAP) if TRACKER_CAP else ""), "",
           "| | " + " | ".join(r["client"] for r in results) + " |", "|---" * (len(results) + 1) + "|"]
    for k, label in ROWS:
        out.append("| %s | %s |" % (label, " | ".join(cell(r, k) for r in results)))
    return "\n".join(out) + "\n"


def main():
    global TRACKER_CAP, ANNOUNCE_CAP
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--work", required=True)
    ap.add_argument("--image", required=True, help="Hydranos image")
    ap.add_argument("--count", type=int, default=10000)
    ap.add_argument("--clients", default=",".join(quick.CLIENTS))
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--tracker-cap", type=float, default=0,
                    help="announces/s each tracker host accepts (nginx limit_req, 429 + Retry-After); 0 = none")
    ap.add_argument("--announce-cap", type=int, default=ANNOUNCE_CAP, help="seconds to wait for every first announce")
    ap.add_argument("--avg-kib", type=int, default=20)
    a = ap.parse_args()
    TRACKER_CAP, ANNOUNCE_CAP = a.tracker_cap, a.announce_cap
    for var, port in quick.PORTS.items():
        os.environ.setdefault(var, str(port))
    out = os.path.join(os.path.abspath(a.work), "load-%s%d-%s" % ("capped-" if a.tracker_cap else "", a.count, time.strftime("%Y%m%d-%H%M%S")))
    t0 = time.time()
    results = []
    for client in a.clients.split(","):
        cat = os.path.join(out, client, "catalogue")
        subprocess.run([sys.executable, os.path.join(HERE, "catalogue.py"), "generate", "--out", cat, "--count",
                        str(a.count), "--seed", str(a.seed), "--avg-kib", str(a.avg_kib), "--faulty-share", "0",
                        "--no-payload"], check=True, stdout=subprocess.DEVNULL)
        with open(os.path.join(cat, "manifest.json"), encoding="utf-8") as fh:
            manifest = json.load(fh)
        run.log("== %s" % client)
        results.append(one(a, client, out, manifest))
        meta = {"count": a.count, "wall_s": round(time.time() - t0), "harness": run.harness_version(),
                "interval_s": INTERVAL, "tracker_cap_per_host": a.tracker_cap,
                "announce_cap_s": a.announce_cap}
        with open(os.path.join(out, "load.json"), "w", encoding="utf-8") as fh:
            json.dump({"meta": meta, "clients": results}, fh, indent=1)
        with open(os.path.join(out, "load.md"), "w", encoding="utf-8") as fh:
            fh.write(table(results, a.count))
        run.log(json.dumps({k: results[-1].get(k) for k, _ in ROWS if k != "ram"}))
    print(open(os.path.join(out, "load.md"), encoding="utf-8").read())
    print("wall %d s; written to %s" % (time.time() - t0, out))


if __name__ == "__main__":
    main()
