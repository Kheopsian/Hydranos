#!/usr/bin/env python3
"""Quick tier: a short memory curve for the four clients, side by side.

For each client, one "growing" container takes the torrents of one catalogue a
step at a time, and an idle "twin" with no torrent, started at the same moment,
runs beside it. The figure of a step is growing minus twin at the same uptime,
so what a daemon gains by only being up is taken out; the twin's own value is
reported next to it. Memory is anon + kernel + sock, as everywhere here.

A step: add the next torrents, wait until nothing is checking, until every
torrent has had a successful announce in the tracker's log, and until the
memory rises less than 1% in 20 s (at least 20 s, at most 120 s); then take the
median of 30 s. A step that misses a gate is marked invalid.

    python tools/scale/quick.py --work /abs/workdir --image hydranos-bench:main-<sha>

Writes <work>/quick-<stamp>/{curve.json,curve.csv,curve.html} and one folder
per client. No CPU or time figure comes from this tier. Development only.
"""

import argparse
import concurrent.futures
import csv
import json
import os
import statistics
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import clients  # noqa: E402
import report  # noqa: E402
import run  # noqa: E402
import sample  # noqa: E402
import trackers  # noqa: E402

CLIENTS = ["hydranos", "qbittorrent", "transmission", "rtorrent"]
STEPS = "0,1,2,3,4,5,10,15,20,30,50,1000"
# Host ports; client number k gets +10k, its twin another +5.
PORTS = {"TRACKER_PORT": 16969, "TRACKER_API_PORT": 17970, "HYDRANOS_PORT": 18199,
         "HYDRANOS_RACE_PORT": 26171, "HYDRANOS_HOARD_PORT": 26172,
         "QBIT_PORT": 28080, "TRANSMISSION_PORT": 29091, "RTORRENT_PORT": 25000}
# qBittorrent checks about one torrent a second: from this step size on it is
# told to skip the check, and the step says so.
SKIP_CHECK_FROM = 500
ANNOUNCE_TIMEOUT = 300
CHECK_TIMEOUT = 600
SETTLE_MIN, SETTLE_MAX, SETTLE_WINDOW, MEASURE = 20, 120, 20, 30
LABEL = "dev only, not for publication"


class Announced:
    """Info hashes with a successful announce, followed from the nginx log."""

    def __init__(self, path):
        self.path = path
        self.pos = 0
        self.buf = b""
        self.ok = set()

    def poll(self):
        with open(self.path, "rb") as fh:
            fh.seek(self.pos)
            data = fh.read()
        self.pos += len(data)
        lines = (self.buf + data).split(b"\n")
        self.buf = lines.pop()
        for line in lines:
            try:
                x = json.loads(line)
            except ValueError:
                continue
            if (x.get("path", "").endswith("/announce") and 200 <= x.get("st", 0) < 300
                    and x.get("fault") != "failure" and x.get("ev") != "stopped"):
                self.ok.add(trackers.unquote_hex(x.get("ih")))
        return self.ok


def namespace(a, client, work):
    return argparse.Namespace(
        work=work, client=client, seed=a.seed, tracker="torrust", tracker_profile="clean", tracker_config=None,
        interval=1800, warmup=0, steady=0, outage_at=0, outage_for=0, settle=0, cpus="4", mem="4g", avg_kib=a.avg_kib,
        image=a.image, hydranos_port=int(os.environ["HYDRANOS_PORT"]), tracker_port=int(os.environ["TRACKER_PORT"]),
        tracker_api_port=int(os.environ["TRACKER_API_PORT"]), sample_every=2.0, batch=500, add_concurrency=4,
        check_timeout=CHECK_TIMEOUT, keep=False)


def make(a, client, work, name, manifest, twin):
    ns = namespace(a, client, work)
    env = {}
    if twin:
        env = {k: str(int(os.environ[k]) + 5) for k in PORTS}
        ns.hydranos_port = int(env["HYDRANOS_PORT"])
    cls = run.Run if client == "hydranos" else run.ClientRun
    r = cls(ns, 1, os.path.join(work, name), manifest)
    r.dc.env.update(env)
    if twin:
        r.dc.project = run.PROJECT + "-twin"
        if client != "hydranos":
            r.impl = clients.for_name(client, port=int(env[clients.PORT_VARS[client]]))
    return r


def override(r, subnet):
    """Give the project its subnet: eight projects at once exhaust Docker's
    default address pools on a machine that already has a few dozen networks."""
    path = os.path.join(r.dir, "compose.subnet.yml")
    with open(path, "w", encoding="utf-8") as fh:
        fh.write("services:\n  loader:\n    network_mode: none\n"
                 "networks:\n  scale:\n    ipam:\n      config: [{subnet: %s}]\n" % subnet)
    r.dc.files.append(path)


def boot(r):
    r.dc("up", "-d", "--force-recreate", r.svc, capture=True)
    r.cid = r.dc.container(r.svc)
    r.started = time.time()
    run.wait_for(r.startup, 45, 0.5, "%s to answer" % r.svc)


def start(pool, g, t):
    """Both daemons at the same moment. rTorrent sometimes segfaults on start,
    so a pair where one does not answer is started again, both together.
    Returns the number of attempts."""
    for attempt in (1, 2, 3):
        try:
            list(pool.map(boot, (g, t)))
            break
        except SystemExit as e:
            run.log("start attempt %d failed: %s" % (attempt, str(e)[:200]))
            if attempt == 3:
                raise
    for r in (g, t):
        r.sampler = sample.Sampler(r.cid, os.path.join(r.dir, "samples.csv"), None, None, 2.0)
        r.sampler.start()
        if r.svc == "hydranos":
            r.wait_ready(300)
        r.setup()
        r.record_settings()
    return attempt


def since(r, t):
    return [x for x in r.sampler.rows if x["ts"] >= t and isinstance(x.get("mem_private"), int)]


def median_of(r, t0, t1, key="mem_private"):
    xs = [x[key] for x in since(r, t0) if x["ts"] <= t1 and isinstance(x.get(key), int)]
    return int(statistics.median(xs)) if xs else None


def settle(r):
    """Until the memory rose less than 1% over the last 20 s. (settled, seconds)"""
    t0 = time.time()
    while True:
        time.sleep(2)
        now = time.time()
        el = now - t0
        if el >= SETTLE_MIN:
            old = median_of(r, now - SETTLE_WINDOW - 6, now - SETTLE_WINDOW)
            new = median_of(r, now - 6, now)
            if old and new and (new - old) / old < 0.01:
                return True, round(el)
        if el >= SETTLE_MAX:
            return False, round(el)


def add(g, torrents, step):
    """Adds the slice; returns how many the client took."""
    full = g.manifest
    g.manifest = dict(full, torrents=torrents)
    try:
        if g.svc == "qbittorrent" and len(torrents) >= SKIP_CHECK_FROM:
            blobs = []
            for t in torrents:
                with open(os.path.join(g.a.work, "catalogue", t["file"]), "rb") as fh:
                    blobs.append((os.path.basename(t["file"]), fh.read()))
            tally = g.impl.add_all(blobs, g.a.batch, skip_checking=True)
            step["skip_checking"] = True
        else:
            g.add_all()
            tally = g.r["add_results"]
    finally:
        g.manifest = full
    return tally["added"] + tally["present"]


def one_step(g, t, announced, n, prev):
    step = {"count": n, "invalid": []}
    ts = g.manifest["torrents"]
    if n > prev:
        took = add(g, ts[prev:n], step)
        if took != n - prev:
            step["invalid"].append("added %d of %d" % (took, n - prev))
    # checks: three quiet polls in a row. The twin gets the same requests.
    quiet, end = 0, time.time() + CHECK_TIMEOUT
    while quiet < 3:
        checking, total = g.progress()
        t.progress()
        quiet = quiet + 1 if checking == 0 and total >= n else 0
        if time.time() > end:
            step["invalid"].append("checks not done (%d checking, %d held)" % (checking, total))
            break
        time.sleep(2)
    want = {x["info_hash"] for x in ts[:n]}
    end = time.time() + ANNOUNCE_TIMEOUT
    while want - announced.poll():
        if time.time() > end:
            step["invalid"].append("%d of %d torrents without a 2xx announce" % (len(want - announced.ok), n))
            break
        time.sleep(2)
    states = g.states()
    t.states()
    step["states"] = states
    if n and states.get("seeding", 0) != n:
        step["invalid"].append("states %s" % states)
    # from here on nothing asks either daemon anything
    ok, step["settle_s"] = settle(g)
    if not ok:
        step["invalid"].append("memory still rising after %d s" % SETTLE_MAX)
    t0 = time.time()
    time.sleep(MEASURE)
    t1 = time.time()
    for key, field in (("mem_private", ""), ("mem_anon", "_anon")):
        step["growing" + field] = median_of(g, t0, t1, key)
        step["twin" + field] = median_of(t, t0, t1, key)
    if step["growing"] is None or step["twin"] is None:
        step["invalid"].append("no memory sample")
        step["delta"] = None
    else:
        step["delta"] = step["growing"] - step["twin"]
    step["uptime_s"] = round(t1 - g.started)
    step["uptime_skew_s"] = round(g.started - t.started, 1)
    return step


def client_main(a):
    client = a.client
    work = os.path.join(a.out, client)
    with open(os.path.join(work, "catalogue", "manifest.json"), encoding="utf-8") as fh:
        manifest = json.load(fh)
    g = make(a, client, work, "growing", manifest, False)
    t = make(a, client, work, "twin", manifest, True)
    out = {"client": client, "steps": [], "error": None}

    def save():
        with open(os.path.join(work, "client.json"), "w", encoding="utf-8") as fh:
            json.dump(out, fh, indent=1)

    k = CLIENTS.index(client)
    override(g, "10.231.%d.0/24" % (2 * k))
    override(t, "10.231.%d.0/24" % (2 * k + 1))
    pool = concurrent.futures.ThreadPoolExecutor(2)
    try:
        g.down()
        t.down()
        g.trk.up()
        g.dc("run", "--rm", "loader", capture=True)
        g.prepare_config()
        t.prepare_config()
        out["start_attempts"] = start(pool, g, t)
        out.update(settings=g.r.get("settings"), version=g.r.get("client_version") or g.r.get("hydranos_version"),
                   image=run.docker_out("inspect", "-f", "{{.Config.Image}}", g.cid))
        announced = Announced(g.trk.log_host)
        prev = 0
        for n in [int(x) for x in a.steps.split(",")]:
            try:
                step = one_step(g, t, announced, n, prev)
            except (Exception, SystemExit) as e:
                step = {"count": n, "invalid": ["step failed: %s" % str(e)[:200]], "delta": None}
            prev = n
            out["steps"].append(step)
            save()
            run.log("%s: %d torrents: delta %s, twin %s, %s" % (
                client, n, step.get("delta"), step.get("twin"), step["invalid"] or "ok"))
    except (Exception, SystemExit) as e:
        out["error"] = str(e)[:500]
        run.log("%s: FAILED %s" % (client, out["error"]))
    finally:
        for r in (g, t):
            if hasattr(r, "sampler"):
                r.sampler.stop()
                logs = r.dc("logs", "--no-color", r.svc, capture=True, check=False)
                with open(os.path.join(r.dir, "daemon.log"), "w", encoding="utf-8") as fh:
                    fh.write(logs.stdout)
        if g.trk.tail:
            g.trk.tail.stop()
        if not a.keep:
            g.down()
            t.down()
        save()


def summary(c):
    """The table row of one client."""
    valid = [s for s in c["steps"] if not s["invalid"]]
    low = [(s["count"], s["delta"]) for s in valid if s["count"] <= 50]
    slope = first = None
    if len(low) >= 3:
        mx = statistics.fmean(x for x, _ in low)
        my = statistics.fmean(y for _, y in low)
        den = sum((x - mx) ** 2 for x, _ in low)
        if den:
            slope = sum((x - mx) * (y - my) for x, y in low) / den
            first = my - slope * mx
    big = next((s for s in c["steps"] if s["count"] >= 1000), None)
    twins = [s["twin"] for s in c["steps"] if s.get("twin")]
    return {
        "client": c["client"],
        "baseline_mib": round(twins[0] / 2 ** 20, 1) if twins else None,
        "twin_end_mib": round(twins[-1] / 2 ** 20, 1) if twins else None,
        "kib_per_torrent_0_50": None if slope is None else round(slope / 1024, 1),
        "fit_intercept_mib": None if first is None else round(first / 2 ** 20, 1),
        "kib_per_torrent_1000": (round(big["delta"] / big["count"] / 1024, 1)
                                 if big and big.get("delta") is not None else None),
        "1000_valid": bool(big and not big["invalid"]),
        "invalid_steps": {s["count"]: "; ".join(s["invalid"]) for s in c["steps"] if s["invalid"]},
        "error": c["error"],
    }


def write_outputs(out, data, meta):
    rows = [summary(c) for c in data]
    with open(os.path.join(out, "curve.json"), "w", encoding="utf-8") as fh:
        json.dump({"label": LABEL, "meta": meta, "summary": rows, "clients": data}, fh, indent=1)
    cols = ["client", "count", "growing", "twin", "delta", "growing_anon", "twin_anon", "uptime_s", "settle_s",
            "skip_checking", "invalid"]
    with open(os.path.join(out, "curve.csv"), "w", encoding="utf-8", newline="") as fh:
        w = csv.DictWriter(fh, cols, extrasaction="ignore")
        w.writeheader()
        for c in data:
            for s in c["steps"]:
                w.writerow(dict(s, client=c["client"], invalid="; ".join(s["invalid"])))
    charts = []
    for title, top in (("0 to 50 torrents", 50), ("all steps", None)):
        series = [(c["client"], report.COLORS[c["client"]],
                   [(s["count"], s["delta"] / 2 ** 20) for s in c["steps"]
                    if not s["invalid"] and (top is None or s["count"] <= top)]) for c in data]
        charts.append(report.line_chart("Memory over the idle twin, %s (%s)" % (title, LABEL), "torrents",
                                        "MiB (anon + kernel + sock)", series))
    keys = ["client", "baseline_mib", "twin_end_mib", "kib_per_torrent_0_50", "fit_intercept_mib",
            "kib_per_torrent_1000", "1000_valid", "invalid_steps", "error"]
    table = "<table border=1 cellpadding=4><tr>%s</tr>%s</table>" % (
        "".join("<th>%s</th>" % k for k in keys),
        "".join("<tr>%s</tr>" % "".join("<td>%s</td>" % report.html.escape(str(r[k])) for k in keys) for r in rows))
    with open(os.path.join(out, "curve.html"), "w", encoding="utf-8") as fh:
        fh.write("<!DOCTYPE html><meta charset=utf-8><title>quick curve (%s)</title><h1>%s</h1><p>%s</p>%s%s" % (
            LABEL, LABEL.upper(), report.html.escape(json.dumps(meta)), table, "".join(charts)))
    for r in rows:
        print(json.dumps(r))


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--work", required=True, help="work directory, outside the repo")
    ap.add_argument("--image", help="Hydranos image")
    ap.add_argument("--clients", default=",".join(CLIENTS))
    ap.add_argument("--steps", default=STEPS)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--avg-kib", type=int, default=20)
    ap.add_argument("--keep", action="store_true")
    ap.add_argument("--client", help=argparse.SUPPRESS)  # one client's process
    ap.add_argument("--out", help=argparse.SUPPRESS)
    a = ap.parse_args()
    if a.client:
        return client_main(a)
    steps = [int(x) for x in a.steps.split(",")]
    if steps != sorted(set(steps)):
        raise SystemExit("--steps must rise")
    out = os.path.join(os.path.abspath(a.work), "quick-" + time.strftime("%Y%m%d-%H%M%S"))
    names = a.clients.split(",")
    for name in names:
        # no injected faults: every torrent must end up seeding and announced
        subprocess.run([sys.executable, os.path.join(HERE, "catalogue.py"), "generate",
                        "--out", os.path.join(out, name, "catalogue"), "--count", str(steps[-1]),
                        "--seed", str(a.seed), "--avg-kib", str(a.avg_kib), "--faulty-share", "0",
                        "--no-payload"], check=True, stdout=subprocess.DEVNULL)
    t0 = time.time()
    procs = []
    for name in names:
        k = CLIENTS.index(name)
        env = dict(os.environ, SCALE_PROJECT="hydranos-scale-quick-" + name,
                   **{v: str(p + 10 * k) for v, p in PORTS.items()})
        cmd = [sys.executable, os.path.abspath(__file__), "--work", a.work, "--client", name, "--out", out,
               "--steps", a.steps, "--seed", str(a.seed), "--avg-kib", str(a.avg_kib)]
        cmd += ["--image", a.image] if a.image else []
        cmd += ["--keep"] if a.keep else []
        log = open(os.path.join(out, name, "quick.log"), "w", encoding="utf-8")
        procs.append((name, subprocess.Popen(cmd, env=env, stdout=log, stderr=subprocess.STDOUT)))
        print("%s: log in %s" % (name, log.name), flush=True)
    for name, p in procs:
        p.wait()
    data = []
    for name in names:
        path = os.path.join(out, name, "client.json")
        if os.path.exists(path):
            with open(path, encoding="utf-8") as fh:
                data.append(json.load(fh))
        else:
            data.append({"client": name, "steps": [], "error": "no result, see quick.log"})
    meta = {"wall_s": round(time.time() - t0), "steps": a.steps, "harness": run.harness_version(),
            "images": {c["client"]: c.get("image") for c in data}}
    write_outputs(out, data, meta)
    print("wall %d s; written to %s" % (meta["wall_s"], out))


if __name__ == "__main__":
    main()
