#!/usr/bin/env python3
"""Turn the ladder runs into data files and graphs.

Reads every ladder-<client>-<stamp>/ folder under --work, copies each tier's
raw files (result.json, samples.csv, tracker.csv, timeline.json, log analysis)
into one report folder, writes data.csv with every number, and draws the
charts as standalone SVG (standard library only, so nothing to install).

    python tools/scale/report.py --work /path/to/scale-work

Writes <work>/report-<stamp>/: index.html, data.csv, projection.csv, charts/*.svg,
raw/<client>/<count>/.
Charts:
  scaling_*.svg     each metric against torrent count, one line per client, with a linear fit
  per_torrent_*.svg the same metrics divided by the count, flat if the growth is linear
  series_<client>_<count>.svg  CPU, private memory and announce rate over the whole run
  projected_*.svg   memory, CPU and check time extended to 1k, 3k and 100k torrents from a
                    straight line per client. PROJECTIONS, not measurements (see --fit-max)
Only tiers made with this checkout's harness (client settings included), with
the same run parameters and, for Hydranos, one image are drawn: those of the
newest such tier. --all-versions draws everything and says so on the page.
Where several ladders ran the same client and count, the newest successful run
wins; failed tiers are listed at the end of index.html. CPU figures above the
run's cap are sampling errors and are left blank (the raw files keep them).
"""

import argparse
import csv
import glob
import html
import json
import math
import os
import shutil
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import ladder  # noqa: E402  (row() turns result.json into the flat numbers)
import run as run_harness  # noqa: E402  (the harness version)

COLORS = {"hydranos": "#1f77b4", "qbittorrent": "#ff7f0e", "transmission": "#2ca02c", "rtorrent": "#d62728"}
PHASE_FILL = {"warmup": "#eef6ff", "first_start": "#eeeeee", "add": "#ffe9b3", "check": "#ffd27a", "steady": "#dcefff",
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

    # the legend sits under the plot, one line per series, so it covers nothing
    drawn = sum(1 for _, _, s in series if any(x is not None and y is not None for x, y in s))
    out = ["<svg xmlns='http://www.w3.org/2000/svg' width='%d' height='%d' font-family='sans-serif' font-size='12'>"
           % (width, height + 18 * drawn), "<rect width='100%' height='100%' fill='white'/>",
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
    legend_y = height + 6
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
        out.append("<rect x='%d' y='%d' width='12' height='12' fill='%s'/>" % (L, legend_y - 9, color))
        out.append("<text x='%d' y='%d'>%s</text>" % (L + 16, legend_y + 1, html.escape(label)))
        legend_y += 18
    out.append("</svg>")
    return "\n".join(out)


def write_series_svg(path, title, samples, tracker_rows, cpus, width=900):
    """CPU, private memory and announce rate over the whole run, one SVG: three
    panels on the same time axis, the run's phases shaded behind them."""
    rows = [r for r in samples if _num(r.get("elapsed_s")) is not None]
    cpu = [(_num(r["elapsed_s"]), v) for r in rows
           for v in [possible_cpu(r.get("cpu_cores"), cpus)] if v is not None]
    mem = [(_num(r["elapsed_s"]), _num(r["mem_private"]) / 2 ** 20)
           for r in rows if _num(r.get("mem_private")) is not None]
    trk = {}
    for r in tracker_rows:
        t, v = _num(r.get("elapsed_s")), _num(r.get("announces_per_s"))
        if t is not None and v is not None:
            k = int(t // 5) * 5
            trk[k] = trk.get(k, 0) + v
    bands = []  # [phase, start, end]
    for r in rows:
        t = _num(r["elapsed_s"])
        if not bands or bands[-1][0] != r.get("phase"):
            if bands:
                bands[-1][2] = t
            bands.append([r.get("phase"), t, t])
        bands[-1][2] = t
    panels = [(ytitle, sorted(pts), color) for ytitle, pts, color in (
        ("CPU, cores", cpu, "#1f77b4"),
        ("private memory, MiB", mem, "#2ca02c"),
        ("announces/s (all tracker hosts)", list(trk.items()), "#9467bd")) if pts]
    L, R, H, T, B, head = 70, 20, 200, 22, 30, 30
    xt = _nice(0, max([p[0] for _, pts, _ in panels for p in pts] or [1]))
    x1 = xt[-1] or 1

    def px(x):
        return L + x / x1 * (width - L - R)

    out = ["<svg xmlns='http://www.w3.org/2000/svg' width='%d' height='%d' font-family='sans-serif' font-size='11'>"
           % (width, head + H * len(panels)), "<rect width='100%' height='100%' fill='white'/>",
           "<text x='%d' y='20' font-size='15' font-weight='bold'>%s</text>" % (L, html.escape(title))]
    for i, (ytitle, pts, color) in enumerate(panels):
        top = head + H * i
        yt = _nice(0, max(max(y for _, y in pts), 1e-9))
        y1 = yt[-1] or 1

        def py(y):
            return top + H - B - y / y1 * (H - T - B)

        for phase, start, end in bands:
            out.append("<rect x='%.1f' y='%d' width='%.1f' height='%d' fill='%s'><title>%s</title></rect>" % (
                px(start), top + T, max(0.0, px(end) - px(start)), H - T - B,
                PHASE_FILL.get(phase, "#f4f4f4"), html.escape(phase or "?")))
            # names on the first panel only, and only where they have room
            if i == 0 and px(end) - px(start) > 6 * len(phase or ""):
                out.append("<text x='%.1f' y='%d' fill='#555' font-size='10'>%s</text>" % (
                    px(start) + 2, top + T + 11, html.escape(phase or "")))
        out.append("<text x='%d' y='%d' font-weight='bold'>%s</text>" % (L, top + 15, html.escape(ytitle)))
        for t in yt:
            out.append("<line x1='%d' x2='%d' y1='%.1f' y2='%.1f' stroke='#ddd'/>" % (L, width - R, py(t), py(t)))
            out.append("<text x='%d' y='%.1f' text-anchor='end'>%g</text>" % (L - 5, py(t) + 4, t))
        for t in xt:
            out.append("<text x='%.1f' y='%d' text-anchor='middle'>%g</text>" % (px(t), top + H - 12, t))
        out.append("<polyline points='%s' fill='none' stroke='%s' stroke-width='1.5'/>" % (
            " ".join("%.1f,%.1f" % (px(x), py(y)) for x, y in pts), color))
        out.append("<line x1='%d' x2='%d' y1='%d' y2='%d' stroke='#333'/>" % (L, L, top + T, top + H - B))
    out.append("</svg>")
    with open(path, "w", encoding="utf-8") as fh:
        fh.write("\n".join(out))


# ---------------------------------------------------------------- data


def possible_cpu(value, cpus):
    """A CPU figure, or None when it is above the run's cap. Runs sampled
    before sample.py read /proc/uptime report millions of cores on images
    whose `date` has no %N (rTorrent); their other figures are sound."""
    v = _num(value)
    return v if v is not None and v <= cpus * 1.1 else None


def comparable(found, harness):
    """Splits (stamp, row) pairs into those that can share a chart and those
    that cannot: another harness, other run parameters than the newest tier's,
    or another Hydranos image than the newest Hydranos tier's."""
    left_out, same = [], []
    for stamp, row in sorted(found, key=lambda x: x[0], reverse=True):
        if row.get("harness") != harness:
            left_out.append((row["ladder"], row["count"], "made with another harness version (%s, now %s)"
                             % (row.get("harness") or "unrecorded", harness)))
        else:
            same.append((stamp, row))
    params = same[0][1].get("params") if same else None
    image = next((r.get("image_id") for _, r in same if r["client"] == "hydranos"), None)
    kept = []
    for stamp, row in same:
        if row.get("params") != params:
            left_out.append((row["ladder"], row["count"], "other run parameters than the newest tier"))
        elif row["client"] == "hydranos" and row.get("image_id") != image:
            left_out.append((row["ladder"], row["count"], "another Hydranos image than the newest tier"))
        else:
            kept.append((stamp, row))
    return kept, left_out


def collect(work, only=None, all_versions=False):
    """One row per client and torrent count: the newest tier that succeeded
    among the ladders. `only`: folder names to take (default: all ladder
    folders under work). Returns (rows, the tiers left out and why)."""
    newest, found, left_out = {}, [], []
    for ldir in sorted(glob.glob(os.path.join(work, "ladder-*"))):
        name = os.path.basename(ldir)
        if only and name not in only:
            continue
        jpath = os.path.join(ldir, "ladder.json")
        if not os.path.exists(jpath):
            left_out.append((name, None, "no ladder.json"))
            continue
        with open(jpath, encoding="utf-8") as fh:
            lad = json.load(fh)
        client = lad.get("client", "?")
        cpus = _num((lad.get("args") or {}).get("cpus")) or 4.0
        for tier in lad.get("tiers", []):
            count = tier.get("count")
            run = os.path.join(tier.get("results") or "", "run-1")
            res_path = os.path.join(run, "result.json")
            if tier.get("rc") != 0 or not tier.get("results") or not os.path.exists(res_path):
                left_out.append((name, count, "failed (exit %s)" % tier.get("rc")))
                continue
            with open(res_path, encoding="utf-8") as fh:
                res = json.load(fh)
            row = ladder.row(res)
            if row.get("announce_check") == "FAILED":
                left_out.append((name, count, "announce check failed: " + str(res["announce_check"]["why"])))
                continue
            row["steady_cpu_cores_mean"] = possible_cpu(row["steady_cpu_cores_mean"], cpus)
            row.update({"client": client, "count": count, "rc": 0, "run_seconds": tier.get("seconds"),
                        "run_dir": run, "cpus": cpus, "mem": (lad.get("args") or {}).get("mem"), "ladder": name})
            # results folders are named by their start time
            stamp = os.path.basename(tier["results"].replace("\\", "/"))
            found.append((stamp, row))
    if not all_versions:
        found, other = comparable(found, run_harness.harness_version())
        left_out += other
    for stamp, row in found:
        key = (row["client"], row["count"])
        old = newest.get(key)
        if old:
            drop = old[1] if stamp > old[0] else row
            left_out.append((drop["ladder"], row["count"], "a newer run of this tier exists"))
        if not old or stamp > old[0]:
            newest[key] = (stamp, row)
    return [row for _, row in newest.values()], left_out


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
            "first_start_ready_s", "payload_load_s", "mem_private_after_checks", "steady_mem_private_median",
            "steady_mem_file_median", "mem_working_set_after_checks", "steady_mem_working_set_median", "steady_mem_working_set_max", "steady_cpu_cores_mean",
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


# ---------------------------------------------------------------- projection


TARGETS = (1000, 3000, 100000)
MIN_POINTS = 3  # distinct torrent counts needed before a line is extended
PROJECTIONS = (
    # file, title, unit, result key, scale, run cap the value can be held against
    ("projected_memory", "steady private memory", "MiB", "steady_mem_private_median", 1 / 2 ** 20, "mem"),
    ("projected_cpu", "steady CPU", "cores", "steady_cpu_cores_mean", 1.0, "cpus"),
    ("projected_check", "add + hash checks", "seconds", "checks_done_after_add_s", 1.0, None),
)


def fit_line(pts):
    """Least squares y = a + b*x."""
    n = len(pts)
    mx = sum(x for x, _ in pts) / n
    my = sum(y for _, y in pts) / n
    den = sum((x - mx) ** 2 for x, _ in pts)
    b = sum((x - mx) * (y - my) for x, y in pts) / den
    return my - b * mx, b


def project(points, fit_max):
    """One client's projection. The basis is the measured counts from 1 to
    fit_max: count 0 is left out (the first torrents add a step that is not
    per-torrent growth) and larger tiers are held out, to show the error."""
    basis = sorted((x, y) for x, y in points if 0 < x <= fit_max)
    out = {"points": sorted(points), "basis": [int(x) for x, _ in basis], "line": None, "why": None}
    if len(set(out["basis"])) < MIN_POINTS:
        out["why"] = "fewer than %d measured counts from 1 to %d" % (MIN_POINTS, fit_max)
        return out
    a, b = fit_line(basis)
    if b < 0:
        out["why"] = "the value does not grow over the fitted counts, so there is no trend to extend"
        return out
    out["line"] = (a, b)
    return out


def projection_rows(client, p, fit_max):
    """The targets, and every measured count that was held out of the fit."""
    measured = dict(p["points"])
    counts = sorted(set(TARGETS) | {int(x) for x in measured if x > fit_max})
    rows = []
    for n in counts:
        if p["line"] is None:
            break
        a, b = p["line"]
        proj = a + b * n
        real = measured.get(float(n))
        rows.append({"client": client, "count": n, "projected": proj, "measured": real,
                     "measured_in_fit": real is not None and n <= fit_max,
                     "error_pct": 100.0 * (proj - real) / real if real else None,
                     "beyond": n / max(p["basis"])})
    return rows


def _count_label(n):
    return "%gk" % (n / 1000) if n >= 1000 else "%g" % n


def log_chart(title, ylabel, fits, fit_max, width=860, height=440):
    """Log-log chart. Filled dots are measurements; dashed lines and hollow
    squares are projections. fits: list of (client, color, project() result)."""
    xs = [x for _, _, p in fits for x, y in p["points"] if x > 0 and y > 0] + list(TARGETS)
    ys = [y for _, _, p in fits for x, y in p["points"] if x > 0 and y > 0]
    for _, _, p in fits:
        if p["line"]:
            ys += [y for y in (p["line"][0] + p["line"][1] * n for n in TARGETS) if y > 0]
    if not ys:
        return "<svg xmlns='http://www.w3.org/2000/svg' width='%d' height='60'><text x='10' y='30'>%s: no data</text></svg>" % (
            width, html.escape(title))
    L, R, T, B = 80, 30, 62, 55
    x0, x1 = 0, math.ceil(math.log10(max(xs)))
    y0, y1 = math.floor(math.log10(min(ys))), math.ceil(math.log10(max(ys)))
    y1 = max(y1, y0 + 1)

    def px(x):
        return L + (math.log10(x) - x0) / (x1 - x0) * (width - L - R)

    def py(y):
        return height - B - (math.log10(y) - y0) / (y1 - y0) * (height - T - B)

    out = ["<svg xmlns='http://www.w3.org/2000/svg' width='%d' height='%d' font-family='sans-serif' font-size='12'>"
           % (width, height + 34 * len(fits)), "<rect width='100%' height='100%' fill='white'/>",
           "<text x='%d' y='22' font-size='15' font-weight='bold'>%s</text>" % (L, html.escape(title)),
           "<text x='%d' y='40' fill='#a00'>Dashed lines and hollow squares are PROJECTED, not measured. "
           "Filled dots are measured.</text>" % L,
           "<text x='%d' y='55' fill='#555'>Straight line y = a + b*n fitted on measured counts 1 to %d; "
           "both axes are logarithmic (count 0 is not shown).</text>" % (L, fit_max)]
    for e in range(y0, y1 + 1):
        v = 10.0 ** e
        out.append("<line x1='%d' x2='%d' y1='%.1f' y2='%.1f' stroke='#e5e5e5'/>" % (L, width - R, py(v), py(v)))
        out.append("<text x='%d' y='%.1f' text-anchor='end'>%g</text>" % (L - 6, py(v) + 4, v))
    for n in sorted({10 ** e for e in range(x0, x1 + 1)} | set(TARGETS)):
        out.append("<line x1='%.1f' x2='%.1f' y1='%d' y2='%d' stroke='#e5e5e5'/>" % (px(n), px(n), T, height - B))
        out.append("<text x='%.1f' y='%d' text-anchor='middle'>%s</text>" % (px(n), height - B + 16, _count_label(n)))
    out.append("<line x1='%d' x2='%d' y1='%d' y2='%d' stroke='#333'/>" % (L, L, T, height - B))
    out.append("<line x1='%d' x2='%d' y1='%d' y2='%d' stroke='#333'/>" % (L, width - R, height - B, height - B))
    out.append("<text x='%d' y='%d' text-anchor='middle'>torrents</text>" % ((L + width - R) / 2, height - 12))
    out.append("<text transform='translate(16,%d) rotate(-90)' text-anchor='middle'>%s</text>" % (
        (T + height - B) / 2, html.escape(ylabel)))
    legend_y = height + 6
    for client, color, p in fits:
        if p["line"]:
            a, b = p["line"]
            end = max(TARGETS)
            # within the basis a faint dotted line, past it the dashed projection
            for lo, hi, dash, opacity in ((min(p["basis"]), max(p["basis"]), "1,4", 0.7),
                                          (max(p["basis"]), end, "8,5", 1.0)):
                steps = [lo * (hi / lo) ** (i / 80.0) for i in range(81)] if hi > lo else []
                d = " ".join("%.1f,%.1f" % (px(n), py(a + b * n)) for n in steps if a + b * n >= 10.0 ** y0)
                if d:
                    out.append("<polyline points='%s' fill='none' stroke='%s' stroke-width='2' "
                               "stroke-dasharray='%s' opacity='%s'/>" % (d, color, dash, opacity))
            for n in TARGETS:
                v = a + b * n
                if v > 0 and n > max(p["basis"]):  # up to there it is measured, not projected
                    out.append("<rect x='%.1f' y='%.1f' width='8' height='8' fill='white' stroke='%s' "
                               "stroke-width='2'><title>%s projected at %d: %.4g</title></rect>" % (
                                   px(n) - 4, py(v) - 4, color, html.escape(client), n, v))
        for x, y in p["points"]:
            if x > 0 and y > 0:
                out.append("<circle cx='%.1f' cy='%.1f' r='3.5' fill='%s'><title>%s measured at %d: %.4g</title></circle>" % (
                    px(x), py(y), color, html.escape(client), x, y))
        out.append("<rect x='%d' y='%d' width='12' height='12' fill='%s'/>" % (L, legend_y - 9, color))
        if p["line"]:
            text = "%s: projected = %.4g + %.4g * n" % (client, p["line"][0], p["line"][1])
        else:
            text = "%s: measured only, no projection" % client
        out.append("<text x='%d' y='%d'>%s</text>" % (L + 16, legend_y + 1, html.escape(text)))
        basis = "fitted on n = %s" % ", ".join(map(str, p["basis"])) if p["line"] else p["why"]
        out.append("<text x='%d' y='%d' fill='#555' font-size='11'>%s</text>" % (L + 16, legend_y + 15, html.escape(basis)))
        legend_y += 34
    out.append("</svg>")
    return "\n".join(out)


def parse_mem(text):
    """A Docker memory limit such as 4g, in MiB."""
    units = {"k": 1 / 1024, "m": 1, "g": 1024}
    t = str(text or "4g").strip().lower().rstrip("b")
    return float(t[:-1]) * units[t[-1]] if t[-1:] in units else float(t) / 2 ** 20


def projection_html(rows, charts, fit_max):
    """Writes the projected charts and projection.csv; returns the HTML section."""
    out = ["<h2>Projections (not measurements)</h2>",
           "<p><strong>Everything marked projected is an extrapolation.</strong> For each client a straight line "
           "y = a + b&middot;n is fitted on its measured counts from 1 to %d (<code>--fit-max</code>) and extended "
           "to %s torrents. It assumes growth stays linear: it cannot see caps, swapping, a full CPU, longer "
           "announce cycles or anything else that only starts at a larger count. Measured tiers above the fit "
           "are held out and compared below.</p>" % (fit_max, ", ".join(_count_label(n) for n in TARGETS))]
    table = []
    for fname, title, unit, key, scale, cap in PROJECTIONS:
        series = per_client(rows, key, scale)
        fits = [(c, COLORS.get(c, "#333"), project(series[c], fit_max)) for c in sorted(series)]
        svg = log_chart("PROJECTED %s vs torrents" % title, unit, fits, fit_max)
        with open(os.path.join(charts, fname + ".svg"), "w", encoding="utf-8") as fh:
            fh.write(svg)
        out.append("<h3>Projected %s</h3>%s" % (html.escape(title), svg))
        caps = [r.get("cpus") if cap == "cpus" else parse_mem(r.get("mem")) for r in rows] if cap else []
        limit = min(caps) if caps else None
        for client, _, p in fits:
            if p["line"] is None:
                table.append({"metric": title, "unit": unit, "client": client, "note": "no projection: " + p["why"]})
            for r in projection_rows(client, p, fit_max):
                notes = []
                if r["measured"] is not None:
                    notes.append("measured point is in the fit" if r["measured_in_fit"] else "held out")
                if limit and r["projected"] > limit:
                    notes.append("above the %g %s cap of the runs, so it could not happen as drawn" % (limit, unit))
                table.append(dict(r, metric=title, unit=unit, basis=" ".join(map(str, p["basis"])),
                                  note="; ".join(notes)))
    cols = ["metric", "unit", "client", "count", "projected", "measured", "error_pct", "beyond", "basis", "note"]
    head = ["metric", "unit", "client", "torrents", "projected", "measured", "projection error %",
            "times the largest fitted count", "fitted on", "note"]

    def cell(v):
        return "" if v is None else "%.4g" % v if isinstance(v, float) else str(v)

    out.append("<h3>Projected against measured</h3><table><tr>%s</tr>" % "".join("<th>%s</th>" % h for h in head))
    for r in table:
        out.append("<tr>%s</tr>" % "".join("<td>%s</td>" % html.escape(cell(r.get(c))) for c in cols))
    out.append("</table>")
    if not any(r.get("measured") is not None and not r.get("measured_in_fit") for r in table):
        out.append("<p>No measured tier is above %d torrents, so <strong>the projection error is unknown</strong>. "
                   "Run a large tier, or lower <code>--fit-max</code> to hold some out.</p>" % fit_max)
    with open(os.path.join(os.path.dirname(charts), "projection.csv"), "w", encoding="utf-8", newline="") as fh:
        w = csv.DictWriter(fh, fieldnames=cols, extrasaction="ignore")
        w.writeheader()
        w.writerows(table)
    return out


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--work", required=True)
    ap.add_argument("--ladder", action="append",
                    help="ladder folder name to include (repeatable); default: every ladder-* folder")
    ap.add_argument("--fit-max", type=int, default=1000,
                    help="largest torrent count the projections are fitted on; larger measured tiers are "
                         "held out to show the error (default 1000)")
    ap.add_argument("--all-versions", action="store_true",
                    help="also draw tiers from other harness versions, run parameters and Hydranos images")
    a = ap.parse_args()
    work = os.path.abspath(a.work)
    stamp = time.strftime("%Y%m%d-%H%M%S")
    out = os.path.join(work, "report-" + stamp)
    os.makedirs(os.path.join(out, "charts"), exist_ok=True)
    rows, left_out = collect(work, set(a.ladder) if a.ladder else None, a.all_versions)
    if not rows:
        raise SystemExit("no successful ladder tier under %s" % work)
    copy_raw(rows, out)
    write_csv(os.path.join(out, "data.csv"), rows)
    charts = os.path.join(out, "charts")
    specs = [
        ("scaling_add_and_checks", "Add and hash-check time vs torrents", "torrents", "seconds",
         [("add all (s)", "add_s"), ("add + checks done (s)", "checks_done_after_add_s"),
          ("graceful restart to ready (s)", "graceful_ready_s"), ("kill -9 restart to ready (s)", "kill_ready_s")]),
        ("scaling_memory", "Private memory (anon + kernel + sock) vs torrents", "torrents", "MiB",
         [("after checks (MiB)", "mem_private_after_checks", 1 / 2 ** 20),
          ("steady median (MiB)", "steady_mem_private_median", 1 / 2 ** 20)]),
        ("scaling_file_cache", "File cache charged to the container (not the client's memory)", "torrents", "MiB",
         [("steady median (MiB)", "steady_mem_file_median", 1 / 2 ** 20)]),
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
             "<p><strong>WARNING: drawn with --all-versions. These charts mix harness versions, run "
             "parameters or Hydranos images and do not compare like with like.</strong></p>" if a.all_versions else "",
             "<p>Generated %s from <code>%s</code>. One row per client and torrent count, the newest "
             "successful run of each. "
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
    for label, key, scale in (("private memory per torrent (KiB)", "mem_private_after_checks", 1 / 1024),
                              ("steady CPU per 1000 torrents (cores)", "steady_cpu_cores_mean", 1000.0),
                              ("add + checks per torrent (ms)", "checks_done_after_add_s", 1000.0)):
        series = []
        for client, pts in per_client(rows, key).items():
            series.append((client + " · " + label, COLORS.get(client, "#333"),
                           [(x, y * scale / x) for x, y in pts if x]))
        svg = line_chart("Per torrent: " + label, "torrents", label, series)
        slug = "per_torrent_" + key
        with open(os.path.join(charts, slug + ".svg"), "w", encoding="utf-8") as fh:
            fh.write(svg)
        index.append("<h2>Per torrent: %s</h2>%s" % (html.escape(label), svg))
    index += projection_html(rows, charts, a.fit_max)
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
        title = "%s, %s torrents: CPU, private memory, announces" % (r["client"], r["count"])
        write_series_svg(os.path.join(charts, name), title, samples, trk, r["cpus"])
        index.append("<h3>%s</h3><img src='charts/%s' alt='%s'>" % (html.escape(title), name, html.escape(title)))
    # the table
    cols = ["client", "count", "client_version", "add_s", "checks_done_after_add_s", "mem_private_after_checks",
            "steady_mem_private_median", "steady_mem_file_median", "steady_mem_working_set_median", "steady_cpu_cores_mean", "steady_tracker_rate_per_s",
            "graceful_ready_s", "kill_ready_s", "clean_seeding", "error"]
    index.append("<h2>All numbers</h2><table><tr>%s</tr>" % "".join("<th>%s</th>" % c for c in cols))
    for r in sorted(rows, key=lambda r: (r["client"], r["count"] or 0)):
        index.append("<tr>%s</tr>" % "".join("<td>%s</td>" % html.escape("" if r.get(c) is None else str(r.get(c)))
                                             for c in cols))
    index.append("</table><p>Raw files per tier are in <code>raw/&lt;client&gt;/&lt;count&gt;/</code>; "
                 "every number is in <code>data.csv</code>.</p>")
    if left_out:
        index.append("<h2>Left out</h2><ul>%s</ul>" % "".join(
            "<li>%s</li>" % html.escape("%s, %s: %s" % (lad, "%s torrents" % n if n is not None else "all", why))
            for lad, n, why in left_out))
    with open(os.path.join(out, "index.html"), "w", encoding="utf-8") as fh:
        fh.write("\n".join(index))
    print("report: %s" % os.path.join(out, "index.html"))


if __name__ == "__main__":
    main()
