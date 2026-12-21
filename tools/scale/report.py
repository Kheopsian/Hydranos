#!/usr/bin/env python3
"""Turn the ladder runs into data files and graphs.

Reads every ladder-<client>-<stamp>/ folder under --work, copies each tier's
raw files (result.json, samples.csv, tracker.csv, timeline.json, log analysis)
into one report folder, writes data.csv with every number, and draws the
charts as standalone SVG (standard library only, so nothing to install).

    python tools/scale/report.py --work D:\\hydranos-scale-work

Writes <work>/report-<stamp>/: index.html, data.csv, charts/*.svg, raw/<client>/<count>/.
Charts:
  scaling_*.svg     each metric against torrent count, one line per client, with a linear fit
  per_torrent_*.svg the same metrics divided by the count, flat if the growth is linear
  series_<client>_<count>.svg  CPU, working set and announce rate over the whole run
"""

import argparse
import csv
import glob
import html
import json
import os
import shutil
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import ladder  # noqa: E402  (row() turns result.json into the flat numbers)

COLORS = {"hydranos": "#1f77b4", "qbittorrent": "#ff7f0e", "transmission": "#2ca02c", "rtorrent": "#d62728"}
PHASE_FILL = {"first_start": "#eeeeee", "add": "#ffe9b3", "check": "#ffd27a", "steady": "#dcefff",
              "graceful_stop": "#f5d0d0", "graceful_start": "#f5d0d0", "kill_stop": "#f0b8b8",
              "kill_start": "#f0b8b8"}


# ---------------------------------------------------------------- SVG


def _num(v):
    try:
        return float(v)
    except (TypeError, ValueError):
        return None


def _nice(lo, hi, n=5):
    if hi <= lo:
        hi = lo + 1
    raw = (hi - lo) / n
    mag = 10 ** int(__import__("math").floor(__import__("math").log10(raw)))
    step = min((m * mag for m in (1, 2, 2.5, 5, 10) if m * mag >= raw), default=mag * 10)
    start = __import__("math").floor(lo / step) * step
    ticks = []
    t = start
    while t <= hi + step * 0.5:
        ticks.append(round(t, 6))
        t += step
    return ticks


def line_chart(title, xlabel, ylabel, series, fit=False, width=760, height=420):
    """series: list of (label, color, [(x, y), ...]). Returns an SVG string."""
    pts = [(x, y) for _, _, s in series for x, y in s if x is not None and y is not None]
    if not pts:
        return "<svg xmlns='http://www.w3.org/2000/svg' width='%d' height='60'><text x='10' y='30'>%s: no data</text></svg>" % (
            width, html.escape(title))
    L, R, T, B = 70, 20, 40, 55
    xs = [p[0] for p in pts]
    ys = [p[1] for p in pts]
    xt = _nice(0, max(xs))
    yt = _nice(min(0, min(ys)), max(ys))
    x0, x1 = xt[0], xt[-1] or 1
    y0, y1 = yt[0], yt[-1] or 1

    def px(x):
        return L + (x - x0) / ((x1 - x0) or 1) * (width - L - R)

    def py(y):
        return height - B - (y - y0) / ((y1 - y0) or 1) * (height - T - B)

    out = ["<svg xmlns='http://www.w3.org/2000/svg' width='%d' height='%d' font-family='sans-serif' font-size='12'>"
           % (width, height), "<rect width='100%' height='100%' fill='white'/>",
           "<text x='%d' y='22' font-size='15' font-weight='bold'>%s</text>" % (L, html.escape(title))]
    for t in yt:
        out.append("<line x1='%d' x2='%d' y1='%.1f' y2='%.1f' stroke='#e5e5e5'/>" % (L, width - R, py(t), py(t)))
        out.append("<text x='%d' y='%.1f' text-anchor='end'>%g</text>" % (L - 6, py(t) + 4, t))
    for t in xt:
        out.append("<line x1='%.1f' x2='%.1f' y1='%d' y2='%d' stroke='#e5e5e5'/>" % (px(t), px(t), T, height - B))
        out.append("<text x='%.1f' y='%d' text-anchor='middle'>%g</text>" % (px(t), height - B + 16, t))
    out.append("<line x1='%d' x2='%d' y1='%d' y2='%d' stroke='#333'/>" % (L, L, T, height - B))
    out.append("<line x1='%d' x2='%d' y1='%d' y2='%d' stroke='#333'/>" % (L, width - R, height - B, height - B))
    out.append("<text x='%d' y='%d' text-anchor='middle'>%s</text>" % ((L + width - R) / 2, height - 12, html.escape(xlabel)))
    out.append("<text transform='translate(16,%d) rotate(-90)' text-anchor='middle'>%s</text>" % (
        (T + height - B) / 2, html.escape(ylabel)))
    legend_y = T + 6
    for label, color, s in series:
        s = sorted((x, y) for x, y in s if x is not None and y is not None)
        if not s:
            continue
        d = " ".join("%.1f,%.1f" % (px(x), py(y)) for x, y in s)
        out.append("<polyline points='%s' fill='none' stroke='%s' stroke-width='2'/>" % (d, color))
        for x, y in s:
            out.append("<circle cx='%.1f' cy='%.1f' r='3.5' fill='%s'/>" % (px(x), py(y), color))
        if fit and len(s) >= 2:
            n = len(s)
            mx = sum(x for x, _ in s) / n
            my = sum(y for _, y in s) / n
            den = sum((x - mx) ** 2 for x, _ in s) or 1
            b = sum((x - mx) * (y - my) for x, y in s) / den
            a = my - b * mx
            fx0, fx1 = s[0][0], s[-1][0]
            out.append("<line x1='%.1f' y1='%.1f' x2='%.1f' y2='%.1f' stroke='%s' stroke-dasharray='5,4' opacity='0.6'/>" % (
                px(fx0), py(a + b * fx0), px(fx1), py(a + b * fx1), color))
        out.append("<rect x='%d' y='%d' width='12' height='12' fill='%s'/>" % (width - R - 170, legend_y - 9, color))
        out.append("<text x='%d' y='%d'>%s</text>" % (width - R - 154, legend_y + 1, html.escape(label)))
        legend_y += 18
    out.append("</svg>")
    return "\n".join(out)


def series_chart(title, client, tier, samples, tracker_rows, width=900):
    """CPU, working set and announce rate over the whole run, phases shaded."""
    h = 300
    L, R = 70, 20
    blocks = []

    def panel(ytitle, pts, color, ymax=None):
        s = sorted(pts)
        if not s:
            return ""
        xs = [x for x, _ in s]
        ys = [y for _, y in s]
        xt = _nice(0, max(xs))
        yt = _nice(0, max(ymax or max(ys), 1e-9))
        x1, y1 = xt[-1] or 1, yt[-1] or 1
        W, H, T, B = width, 200, 22, 30

        def px(x):
            return L + x / x1 * (W - L - R)

        def py(y):
            return H - B - y / y1 * (H - T - B)
        g = ["<svg xmlns='http://www.w3.org/2000/svg' width='%d' height='%d' font-family='sans-serif' font-size='11'>" % (W, H),
             "<rect width='100%' height='100%' fill='white'/>",
             "<text x='%d' y='15' font-weight='bold'>%s</text>" % (L, html.escape(ytitle))]
        for t in yt:
            g.append("<line x1='%d' x2='%d' y1='%.1f' y2='%.1f' stroke='#e5e5e5'/>" % (L, W - R, py(t), py(t)))
            g.append("<text x='%d' y='%.1f' text-anchor='end'>%g</text>" % (L - 5, py(t) + 4, t))
        for t in xt:
            g.append("<text x='%.1f' y='%d' text-anchor='middle'>%g</text>" % (px(t), H - 12, t))
        g.append("<polyline points='%s' fill='none' stroke='%s' stroke-width='1.5'/>" % (
            " ".join("%.1f,%.1f" % (px(x), py(y)) for x, y in s), color))
        g.append("<line x1='%d' x2='%d' y1='%d' y2='%d' stroke='#333'/></svg>" % (L, L, T, H - B))
        return "\n".join(g)

    # phase bands from the samples' phase column
    rows = [r for r in samples if _num(r.get("elapsed_s")) is not None]
    cpu = [(_num(r["elapsed_s"]), _num(r.get("cpu_cores"))) for r in rows if _num(r.get("cpu_cores")) is not None]
    mem = [(_num(r["elapsed_s"]), (_num(r.get("mem_working_set")) or 0) / 2 ** 20)
           for r in rows if _num(r.get("mem_working_set")) is not None]
    trk = {}
    for r in tracker_rows:
        t = _num(r.get("elapsed_s"))
        v = _num(r.get("announces_per_s"))
        if t is None or v is None:
            continue
        k = int(t // 5) * 5
        trk[k] = trk.get(k, 0) + v
    ann = sorted(trk.items())
    bands = []
    cur, start = None, None
    for r in rows:
        ph = r.get("phase")
        t = _num(r["elapsed_s"])
        if ph != cur:
            if cur is not None:
                bands.append((cur, start, t))
            cur, start = ph, t
    if cur is not None and rows:
        bands.append((cur, start, _num(rows[-1]["elapsed_s"])))
    xmax = max([x for x, _ in cpu] or [1])
    body = []
    for label, pts, color, ytitle in (
        ("cpu", cpu, "#1f77b4", "CPU, cores"),
        ("mem", mem, "#2ca02c", "working set, MiB"),
        ("ann", ann, "#9467bd", "announces/s (all tracker hosts)"),
    ):
        p = panel(ytitle, pts, color)
        if p:
            body.append(p)
    head = ["<svg xmlns='http://www.w3.org/2000/svg' width='%d' height='%d' font-family='sans-serif'>" % (width, 30),
            "<text x='%d' y='20' font-size='15' font-weight='bold'>%s</text></svg>" % (L, html.escape(title))]
    legend = []
    for ph, a, b in bands:
        legend.append(ph or "?")
    return {"head": "".join(head), "panels": body, "bands": bands, "xmax": xmax}


def write_series_svg(path, title, client, tier, samples, tracker_rows):
    """One SVG holding the three panels stacked, phases labelled on the CPU panel."""
    sc = series_chart(title, client, tier, samples, tracker_rows)
    parts = [sc["head"]] + sc["panels"]
    total_h = 30 + 200 * len(sc["panels"])
    lines = ["<svg xmlns='http://www.w3.org/2000/svg' width='900' height='%d' font-family='sans-serif'>" % total_h,
             "<rect width='100%' height='100%' fill='white'/>",
             "<text x='70' y='20' font-size='15' font-weight='bold'>%s</text>" % html.escape(title)]
    for i, p in enumerate(sc["panels"]):
        # a nested svg per panel, offset down the page
        lines.append("<g transform='translate(0,%d)'>%s</g>" % (30 + 200 * i, p.replace(
            "<svg xmlns='http://www.w3.org/2000/svg' width='900' height='200' font-family='sans-serif' font-size='11'>", "<svg x='0' y='0' width='900' height='200' font-family='sans-serif' font-size='11'>", 1)))
    lines.append("</svg>")
    with open(path, "w", encoding="utf-8") as fh:
        fh.write("\n".join(lines))
    return sc["bands"]


# ---------------------------------------------------------------- data


def collect(work, only=None):
    """Every tier of every ladder, as flat rows plus the paths of its files.
    `only`: folder names to take (default: all ladder folders under work)."""
    rows = []
    for ldir in sorted(glob.glob(os.path.join(work, "ladder-*"))):
        if only and os.path.basename(ldir) not in only:
            continue
        jpath = os.path.join(ldir, "ladder.json")
        if not os.path.exists(jpath):
            continue
        with open(jpath, encoding="utf-8") as fh:
            lad = json.load(fh)
        client = lad.get("client", "?")
        for tier in lad.get("tiers", []):
            rdir = tier.get("results")
            if not rdir:
                continue
            run = os.path.join(rdir, "run-1")
            res_path = os.path.join(run, "result.json")
            row = dict(tier.get("row") or {})
            row.update({"client": client, "count": tier.get("count"), "rc": tier.get("rc"),
                        "run_seconds": tier.get("seconds"), "run_dir": run})
            if os.path.exists(res_path):
                with open(res_path, encoding="utf-8") as fh:
                    res = json.load(fh)
                row.update(ladder.row(res))
                row["count"] = tier.get("count")
            rows.append(row)
    return rows


def copy_raw(rows, out):
    for r in rows:
        src = r.get("run_dir")
        if not src or not os.path.isdir(src):
            continue
        dst = os.path.join(out, "raw", r["client"], str(r["count"]))
        os.makedirs(dst, exist_ok=True)
        for name in ("result.json", "samples.csv", "tracker.csv", "timeline.json", "log-analysis.md",
                     "log-analysis.json"):
            p = os.path.join(src, name)
            if os.path.exists(p):
                shutil.copy2(p, dst)
        for name in os.listdir(src):
            if name.endswith(".log"):
                shutil.copy2(os.path.join(src, name), dst)


def write_csv(path, rows):
    cols = ["client", "count", "rc", "run_seconds", "add_s", "add_per_s", "add_mode", "checks_done_after_add_s",
            "first_start_ready_s", "payload_load_s", "mem_working_set_after_checks",
            "steady_mem_working_set_median", "steady_mem_working_set_max", "steady_cpu_cores_mean",
            "steady_tracker_rate_per_s", "announce_needed_per_s", "graceful_stop_s", "graceful_ready_s",
            "kill_ready_s", "clean_seeding", "faulty_states", "log_violations", "client_version", "error"]
    with open(path, "w", encoding="utf-8", newline="") as fh:
        w = csv.DictWriter(fh, fieldnames=cols, extrasaction="ignore")
        w.writeheader()
        for r in sorted(rows, key=lambda r: (r["client"], r["count"] or 0)):
            w.writerow({k: ("" if r.get(k) is None else json.dumps(r[k]) if isinstance(r.get(k), dict) else r.get(k))
                        for k in cols})


def per_client(rows, key, scale=1.0):
    out = {}
    for r in rows:
        v = _num(r.get(key))
        if v is None or r.get("count") is None:
            continue
        out.setdefault(r["client"], []).append((float(r["count"]), v * scale))
    return out


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--work", required=True)
    ap.add_argument("--ladder", action="append",
                    help="ladder folder name to include (repeatable); default: every ladder-* folder")
    a = ap.parse_args()
    work = os.path.abspath(a.work)
    stamp = time.strftime("%Y%m%d-%H%M%S")
    out = os.path.join(work, "report-" + stamp)
    os.makedirs(os.path.join(out, "charts"), exist_ok=True)
    rows = collect(work, set(a.ladder) if a.ladder else None)
    if not rows:
        raise SystemExit("no ladder results under %s" % work)
    copy_raw(rows, out)
    write_csv(os.path.join(out, "data.csv"), rows)
    charts = os.path.join(out, "charts")
    specs = [
        ("scaling_add_and_checks", "Add and hash-check time vs torrents", "torrents", "seconds",
         [("add all (s)", "add_s"), ("add + checks done (s)", "checks_done_after_add_s"),
          ("graceful restart to ready (s)", "graceful_ready_s"), ("kill -9 restart to ready (s)", "kill_ready_s")]),
        ("scaling_memory", "Working-set memory vs torrents", "torrents", "bytes (MiB)",
         [("working set after checks (MiB)", "mem_working_set_after_checks", 1 / 2 ** 20),
          ("steady working set median (MiB)", "steady_mem_working_set_median", 1 / 2 ** 20)]),
        ("scaling_cpu", "CPU vs torrents, steady state", "torrents", "cores",
         [("steady CPU mean (cores)", "steady_cpu_cores_mean")]),
        ("scaling_tracker", "Announces vs torrents, steady state", "torrents", "announces/s",
         [("steady tracker rate (/s)", "steady_tracker_rate_per_s"), ("needed for the interval (/s)", "announce_needed_per_s")]),
    ]
    index = ["<!doctype html><meta charset='utf-8'><title>Scale ladder</title>",
             "<style>body{font-family:sans-serif;max-width:960px;margin:24px auto;padding:0 16px}"
             "table{border-collapse:collapse;font-size:13px}td,th{border:1px solid #ccc;padding:3px 6px}"
             "svg{max-width:100%;height:auto}</style>",
             "<h1>Hydranos and the other clients: scale ladder</h1>",
             "<p>Generated %s from <code>%s</code>. One row per client and torrent count. "
             "Charts draw a dashed least-squares line; a linear system has points on it.</p>" % (
                 time.strftime("%Y-%m-%d %H:%M"), html.escape(work))]
    for fname, title, xl, yl, cols in specs:
        lines = []
        for label, key, *scale in cols:
            s = scale[0] if scale else 1.0
            for client, pts in per_client(rows, key, s).items():
                lines.append((client + " · " + label, COLORS.get(client, "#333"), pts))
        svg = line_chart(title, xl, yl, lines, fit=True)
        with open(os.path.join(charts, fname + ".svg"), "w", encoding="utf-8") as fh:
            fh.write(svg)
        index.append("<h2>%s</h2>%s" % (html.escape(title), svg))
    # per torrent: flat means linear
    per = []
    for label, key, scale in (("working set per torrent (KiB)", "mem_working_set_after_checks", 1 / 1024),
                              ("steady CPU per 1000 torrents (cores)", "steady_cpu_cores_mean", 1000.0),
                              ("add + checks per torrent (ms)", "checks_done_after_add_s", 1000.0)):
        series = []
        for client, pts in per_client(rows, key).items():
            series.append((client + " · " + label, COLORS.get(client, "#333"),
                           [(x, (y * scale) / x) if key != "steady_cpu_cores_mean" else (x, y * scale / x)
                            for x, y in pts if x]))
        svg = line_chart("Per torrent: " + label, "torrents", label, series)
        slug = "per_torrent_" + key
        with open(os.path.join(charts, slug + ".svg"), "w", encoding="utf-8") as fh:
            fh.write(svg)
        index.append("<h2>Per torrent: %s</h2>%s" % (html.escape(label), svg))
    # time series for each tier that has samples
    index.append("<h2>Time series per run</h2>")
    for r in rows:
        run = r.get("run_dir")
        if not run or not os.path.exists(os.path.join(run, "samples.csv")):
            continue
        with open(os.path.join(run, "samples.csv"), encoding="utf-8") as fh:
            samples = list(csv.DictReader(fh))
        trk = []
        tp = os.path.join(run, "tracker.csv")
        if os.path.exists(tp):
            with open(tp, encoding="utf-8") as fh:
                trk = list(csv.DictReader(fh))
        name = "series_%s_%s.svg" % (r["client"], r["count"])
        title = "%s, %s torrents: CPU, working set, announces" % (r["client"], r["count"])
        write_series_svg(os.path.join(charts, name), title, r["client"], r["count"], samples, trk)
        index.append("<h3>%s</h3><img src='charts/%s' alt='%s'>" % (html.escape(title), name, html.escape(title)))
    # the table
    cols = ["client", "count", "add_s", "checks_done_after_add_s", "mem_working_set_after_checks",
            "steady_mem_working_set_median", "steady_cpu_cores_mean", "steady_tracker_rate_per_s",
            "graceful_ready_s", "kill_ready_s", "clean_seeding", "error"]
    index.append("<h2>All numbers</h2><table><tr>%s</tr>" % "".join("<th>%s</th>" % c for c in cols))
    for r in sorted(rows, key=lambda r: (r["client"], r["count"] or 0)):
        index.append("<tr>%s</tr>" % "".join("<td>%s</td>" % html.escape("" if r.get(c) is None else str(r.get(c)))
                                             for c in cols))
    index.append("</table><p>Raw files per tier are in <code>raw/&lt;client&gt;/&lt;count&gt;/</code>; "
                 "every number is in <code>data.csv</code>.</p>")
    with open(os.path.join(out, "index.html"), "w", encoding="utf-8") as fh:
        fh.write("\n".join(index))
    print("report: %s" % os.path.join(out, "index.html"))


if __name__ == "__main__":
    main()
