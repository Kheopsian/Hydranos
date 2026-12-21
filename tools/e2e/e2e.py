#!/usr/bin/env python3
"""End-to-end behaviour checks for Hydranos, with a timing budget per check.

Behaviour, not scale: the checks share one fresh container, in order. They
drive the HTTP API the way the web UI does and assert what a user would see. Each check also has a time budget. A check that passes its
behaviour but runs over its budget fails, so a slow regression is caught the
same way a broken one is.

Scale and cross-client numbers live in tools/scale (branch perf/scale-bench).
This file shares nothing with it except the idea of a generated torrent.

Standard library only. Needs Docker.

    python tools/e2e/e2e.py --image <image> --work /path/to/e2e-work
    python tools/e2e/e2e.py --image <image> --work /path/to/e2e-work --only pause_resume_one
    python tools/e2e/e2e.py --list
"""

import argparse
import hashlib
import json
import os
import re
import secrets
import shutil
import subprocess
import sys
import time
import urllib.error
import urllib.request
import uuid

HERE = os.path.dirname(os.path.abspath(__file__))


# ---------------------------------------------------------------- torrents


def bencode(v):
    if isinstance(v, int):
        return b"i%de" % v
    if isinstance(v, bytes):
        return b"%d:%s" % (len(v), v)
    if isinstance(v, str):
        return bencode(v.encode())
    if isinstance(v, list):
        return b"l" + b"".join(bencode(x) for x in v) + b"e"
    if isinstance(v, dict):
        out = b"d"
        for k in sorted(v, key=lambda k: k if isinstance(k, bytes) else k.encode()):
            kb = k if isinstance(k, bytes) else k.encode()
            out += bencode(kb) + bencode(v[k])
        return out + b"e"
    raise TypeError(type(v))


def payload_for(seed, size):
    """Deterministic bytes, so the same seed gives the same info hash."""
    out = bytearray()
    counter = 0
    while len(out) < size:
        out += hashlib.sha256(b"%s:%d" % (seed.encode(), counter)).digest()
        counter += 1
    return bytes(out[:size])


def make_torrent(name, data, piece_len=16384, announce="http://tracker.invalid:6969/announce"):
    """A single-file v1 torrent for `data`. Returns (bytes, info_hash_hex)."""
    pieces = b"".join(hashlib.sha1(data[i:i + piece_len]).digest()
                       for i in range(0, len(data), piece_len))
    info = {"name": name, "length": len(data), "piece length": piece_len, "pieces": pieces, "private": 1}
    raw = bencode(info)
    meta = {"announce": announce, "info": info, "created by": "hydranos-e2e"}
    return bencode(meta), hashlib.sha1(raw).hexdigest()


# ---------------------------------------------------------------- HTTP


class Api:
    def __init__(self, base, key=None):
        self.base = base.rstrip("/")
        self.key = key

    def req(self, method, path, body=None, ctype="application/json", timeout=60, key=True):
        headers = {}
        if key and self.key:
            headers["X-Api-Key"] = self.key
        data = None
        if body is not None:
            data = body if isinstance(body, bytes) else json.dumps(body).encode()
            headers["Content-Type"] = ctype
        r = urllib.request.Request(self.base + path, data=data, method=method, headers=headers)
        try:
            with urllib.request.urlopen(r, timeout=timeout) as resp:
                raw = resp.read()
                return resp.status, _decode(raw)
        except urllib.error.HTTPError as e:
            return e.code, _decode(e.read())
        except (urllib.error.URLError, OSError) as e:
            return None, str(e)

    def get(self, path, **kw):
        return self.req("GET", path, **kw)

    def post(self, path, body=None, **kw):
        return self.req("POST", path, body=body, **kw)

    def delete(self, path, **kw):
        return self.req("DELETE", path, **kw)


def _decode(raw):
    try:
        return json.loads(raw)
    except ValueError:
        return raw


def multipart(fields, files):
    boundary = "e2e" + uuid.uuid4().hex
    out = []
    for k, v in fields.items():
        out.append(("--%s\r\nContent-Disposition: form-data; name=\"%s\"\r\n\r\n%s\r\n" % (boundary, k, v)).encode())
    for name, blob in files:
        out.append(("--%s\r\nContent-Disposition: form-data; name=\"torrents\"; filename=\"%s\"\r\n"
                    "Content-Type: application/x-bittorrent\r\n\r\n" % (boundary, name)).encode())
        out.append(blob)
        out.append(b"\r\n")
    out.append(("--%s--\r\n" % boundary).encode())
    return b"".join(out), "multipart/form-data; boundary=" + boundary


# ---------------------------------------------------------------- a container


class Container:
    """One Hydranos from an image, on its own volumes, removed at the end."""

    def __init__(self, image, port, work, name):
        self.image = image
        self.port = port
        self.name = name
        self.data = os.path.join(work, name, "data")
        self.config = os.path.join(work, name, "config")
        os.makedirs(self.data, exist_ok=True)
        os.makedirs(self.config, exist_ok=True)

    def docker(self, *args, check=True):
        r = subprocess.run(["docker"] + list(args), capture_output=True, text=True,
                           encoding="utf-8", errors="replace")
        if check and r.returncode != 0:
            raise RuntimeError("docker %s: %s" % (" ".join(args[:2]), r.stderr.strip()[:400]))
        return r

    def start(self):
        self.docker("rm", "-f", self.name, check=False)
        self.docker("run", "-d", "--name", self.name,
                    "-p", "127.0.0.1:%d:8199" % self.port,
                    "-p", "127.0.0.1:%d:16171/tcp" % (self.port + 1000),
                    "-p", "127.0.0.1:%d:16172/tcp" % (self.port + 2000),
                    "-v", "%s:/config" % os.path.abspath(self.config),
                    "-v", "%s:/data" % os.path.abspath(self.data),
                    "-e", "PUID=1000", "-e", "PGID=1000",
                    self.image)

    def stop(self, timeout=30):
        self.docker("stop", "-t", str(timeout), self.name, check=False)

    def remove(self):
        self.docker("rm", "-f", self.name, check=False)

    def setup_code(self):
        r = self.docker("logs", self.name, check=False)
        m = re.findall(r"setup code ([A-Z0-9]{5}-[A-Z0-9]{5})", r.stdout + r.stderr)
        return m[-1] if m else None


# ---------------------------------------------------------------- checks


class Check(Exception):
    pass


class Ctx:
    def __init__(self, api, container, work, seed_prefix):
        self.api = api
        self.container = container
        self.work = work
        self.seed_prefix = seed_prefix
        self.notes = {}

    def must(self, cond, msg):
        if not cond:
            raise Check(msg)

    def wait(self, pred, timeout, every=0.5, what="condition"):
        end = time.time() + timeout
        last = None
        while time.time() < end:
            last = pred()
            if last:
                return last
            time.sleep(every)
        raise Check("timed out after %ds waiting for %s" % (timeout, what))


TESTS = []


def check(name, budget_s, doc=""):
    def deco(fn):
        TESTS.append({"name": name, "budget_s": budget_s, "fn": fn, "doc": doc})
        return fn
    return deco


# What the other checks build on: a running Hydranos, an account, and the
# clean torrents added and seeding.
PREREQS = ("cold_start_ready", "setup_creates_owner", "upload_one_torrent", "batch_upload_50",
           "checks_finish_clean_seeding")


def select(only):
    """The names --only runs: the ones asked for plus what they need."""
    unknown = set(only) - {t["name"] for t in TESTS}
    if unknown:
        raise SystemExit("unknown check: %s (see --list)" % ", ".join(sorted(unknown)))
    names = set(only) | set(PREREQS)
    if "checks_flag_faults" in names:
        names.add("batch_upload_faulty_mix")
    return names


def run_all(ctx_factory, only=None):
    results = []
    for t in TESTS:
        if only and t["name"] not in only:
            continue
        ctx = ctx_factory(t)
        ctx.notes = {}
        t0 = time.time()
        status, msg = "pass", ""
        try:
            t["fn"](ctx)
        except Check as e:
            status, msg = "fail", str(e)
        except Exception as e:  # a crash is a failure too, with its type
            status, msg = "error", "%s: %s" % (type(e).__name__, e)
        dur = round(time.time() - t0, 2)
        if status == "pass" and dur > t["budget_s"]:
            status, msg = "slow", "took %.2fs, budget %ss" % (dur, t["budget_s"])
        results.append({"test": t["name"], "status": status, "seconds": dur,
                        "budget_s": t["budget_s"], "message": msg, "doc": t["doc"],
                        "notes": getattr(ctx, "notes", {})})
        print("%-6s %-28s %7.2fs / %5.0fs  %s" % (status.upper(), t["name"], dur, t["budget_s"], msg),
              flush=True)
    return results


def write_report(out_dir, results, meta):
    os.makedirs(out_dir, exist_ok=True)
    with open(os.path.join(out_dir, "results.json"), "w", encoding="utf-8") as fh:
        json.dump({"meta": meta, "results": results}, fh, indent=2)
    lines = ["# Hydranos e2e behaviour run", "", "```"]
    for k, v in meta.items():
        lines.append("%s: %s" % (k, v))
    lines += ["```", "", "| check | result | seconds | budget | note |", "|---|---|---:|---:|---|"]
    for r in results:
        lines.append("| %s | %s | %.2f | %.0f | %s |" % (r["test"], r["status"], r["seconds"],
                                                         r["budget_s"], r["message"] or r["doc"]))
    counts = {}
    for r in results:
        counts[r["status"]] = counts.get(r["status"], 0) + 1
    lines += ["", "Totals: " + ", ".join("%s %d" % (k, v) for k, v in sorted(counts.items()))]
    with open(os.path.join(out_dir, "report.md"), "w", encoding="utf-8") as fh:
        fh.write("\n".join(lines) + "\n")
    return counts


# ---------------------------------------------------------------- corpus


class Corpus:
    """Torrents and their payloads, written before Hydranos starts.

    clean    : payload present and correct, must end seeding
    corrupt  : payload present with one flipped byte, must not end seeding
    missing  : torrent with no payload on disk, must not end seeding
    garbage  : bytes that are not a .torrent, must be refused
    """

    def __init__(self, data_dir, torrent_dir, clean=50, size_kib=64):
        self.data_dir = data_dir
        self.torrent_dir = torrent_dir
        os.makedirs(os.path.join(data_dir, "payload"), exist_ok=True)
        os.makedirs(torrent_dir, exist_ok=True)
        self.clean, self.corrupt, self.missing, self.garbage = [], [], [], None
        for i in range(clean):
            name = "clean-%03d.bin" % i
            data = payload_for("clean-%d" % i, size_kib * 1024)
            self._write_payload(name, data)
            self.clean.append(self._torrent(name, data))
        data = payload_for("corrupt-0", size_kib * 1024)
        bad = bytearray(data)
        bad[len(bad) // 2] ^= 0xFF
        self._write_payload("corrupt-0.bin", bytes(bad))
        self.corrupt.append(self._torrent("corrupt-0.bin", data))
        data = payload_for("missing-0", size_kib * 1024)
        self.missing.append(self._torrent("missing-0.bin", data))  # no payload written
        self.garbage = ("garbage.torrent", os.urandom(300))

    def _write_payload(self, name, data):
        with open(os.path.join(self.data_dir, "payload", name), "wb") as fh:
            fh.write(data)

    def _torrent(self, name, data):
        blob, ih = make_torrent(name, data)
        with open(os.path.join(self.torrent_dir, name + ".torrent"), "wb") as fh:
            fh.write(blob)
        return {"name": name, "file": name + ".torrent", "blob": blob, "info_hash": ih}


# ---------------------------------------------------------------- the checks
# Order matters: they share one running Hydranos, the way a user's session does.

S = {}  # shared state across checks (api key, password, corpus)


def upload(api, files, **fields):
    body, ctype = multipart(dict(mode="hoard", savepath="/data/payload", create_subfolder="false", **fields),
                            files)
    return api.post("/api/torrents/upload", body=body, ctype=ctype, timeout=300)


def hoard_rows(api):
    st, rows = api.get("/api/hoard/torrents")
    return rows if st == 200 and isinstance(rows, list) else []


def row_for(api, ih):
    for r in hoard_rows(api):
        if (r.get("info_hash") or r.get("hash") or "").lower() == ih:
            return r
    return None


def state_of(api, ih):
    r = row_for(api, ih)
    return (r or {}).get("state")


@check("cold_start_ready", 60, doc="container up and /api/startup says ready")
def cold_start_ready(ctx):
    t0 = time.time()
    ctx.container.start()
    ctx.wait(lambda: (ctx.api.get("/api/startup")[1] or {}).get("ready") if isinstance(
        ctx.api.get("/api/startup")[1], dict) else False, 120, 0.5, "/api/startup ready")
    ctx.notes["ready_s"] = round(time.time() - t0, 2)


@check("setup_creates_owner", 5, doc="setup code from the log opens the first account, key works")
def setup_creates_owner(ctx):
    code = ctx.wait(ctx.container.setup_code, 60, 1, "the setup code in the log")
    S["password"] = secrets.token_urlsafe(18)
    st, body = ctx.api.post("/api/setup", {"username": "e2e", "password": S["password"], "setup_code": code},
                            key=False)
    ctx.must(st == 200 and isinstance(body, dict) and body.get("api_key"), "setup gave %s %s" % (st, str(body)[:200]))
    ctx.api.key = S["key"] = body["api_key"]
    st, body = ctx.api.get("/api/status")
    ctx.must(st == 200, "status with the key gave %s" % st)
    ctx.notes["version"] = body.get("version")


@check("auth_refuses_without_key", 3, doc="no key or a wrong key gets 401")
def auth_refuses_without_key(ctx):
    st, _ = ctx.api.get("/api/hoard/torrents", key=False)
    ctx.must(st == 401, "no key gave %s, want 401" % st)
    saved = ctx.api.key
    ctx.api.key = "not-the-key"
    st, _ = ctx.api.get("/api/hoard/torrents")
    ctx.api.key = saved
    ctx.must(st == 401, "wrong key gave %s, want 401" % st)


@check("login_password", 3, doc="right password logs in, wrong one is refused")
def login_password(ctx):
    st, _ = ctx.api.post("/api/login", {"username": "e2e", "password": "wrong-" + S["password"]}, key=False)
    ctx.must(st in (400, 401, 403), "wrong password gave %s" % st)
    st, body = ctx.api.post("/api/login", {"username": "e2e", "password": S["password"]}, key=False)
    ctx.must(st == 200 and isinstance(body, dict) and body.get("api_key"), "login gave %s" % st)


@check("upload_one_torrent", 3, doc="one .torrent is added and listed with its info hash")
def upload_one_torrent(ctx):
    t = ctx.corpus.clean[0]
    st, body = upload(ctx.api, [(t["file"], t["blob"])])
    ctx.must(st == 200, "upload gave %s %s" % (st, str(body)[:200]))
    ctx.wait(lambda: row_for(ctx.api, t["info_hash"]), 10, 0.5, "the torrent in /api/hoard/torrents")


@check("upload_duplicate_refused", 3, doc="the same torrent again is not added twice")
def upload_duplicate_refused(ctx):
    t = ctx.corpus.clean[0]
    before = len(hoard_rows(ctx.api))
    st, body = upload(ctx.api, [(t["file"], t["blob"])])
    after = len(hoard_rows(ctx.api))
    ctx.must(after == before, "list grew from %d to %d on a duplicate" % (before, after))
    ctx.notes["answer"] = "%s %s" % (st, str(body)[:120])


@check("upload_garbage_refused", 3, doc="bytes that are not a torrent are refused, nothing added")
def upload_garbage_refused(ctx):
    name, blob = ctx.corpus.garbage
    before = len(hoard_rows(ctx.api))
    st, body = upload(ctx.api, [(name, blob)])
    ctx.must(after_ok(st, body), "garbage gave %s %s, want a refusal" % (st, str(body)[:160]))
    ctx.must(len(hoard_rows(ctx.api)) == before, "garbage changed the list")


def after_ok(st, body):
    """A refusal is a 4xx, or a 200 whose results say refused."""
    if st is None:
        return False
    if st >= 400:
        return True
    if isinstance(body, dict) and body.get("refused"):
        return True
    if isinstance(body, dict) and body.get("results"):
        return all(x.get("status") == "refused" for x in body["results"])
    return False


@check("batch_upload_50", 10, doc="50 torrents in one request, all listed")
def batch_upload_50(ctx):
    group = [(t["file"], t["blob"]) for t in ctx.corpus.clean[1:50]]
    t0 = time.time()
    st, body = upload(ctx.api, group, batch="true")
    ctx.notes["upload_s"] = round(time.time() - t0, 2)
    ctx.must(st == 200, "batch gave %s %s" % (st, str(body)[:200]))
    ctx.notes["answer"] = str({k: body.get(k) for k in ("added", "present", "refused")} if isinstance(body, dict) else body)[:160]
    ctx.wait(lambda: len(hoard_rows(ctx.api)) >= 50, 30, 0.5, "50 torrents listed")


@check("batch_upload_faulty_mix", 10, doc="a corrupt and a missing-payload torrent are added but not seeding")
def batch_upload_faulty_mix(ctx):
    group = [(t["file"], t["blob"]) for t in ctx.corpus.corrupt + ctx.corpus.missing]
    st, body = upload(ctx.api, group, batch="true")
    ctx.must(st == 200, "faulty batch gave %s %s" % (st, str(body)[:200]))
    for t in ctx.corpus.corrupt + ctx.corpus.missing:
        ctx.wait(lambda t=t: row_for(ctx.api, t["info_hash"]), 10, 0.5, "faulty torrent listed")


@check("checks_finish_clean_seeding", 60, doc="clean torrents (payload already on disk) hash-check to seeding")
def checks_finish_clean_seeding(ctx):
    def done():
        rows = [state_of(ctx.api, t["info_hash"]) for t in ctx.corpus.clean]
        return all(s == "seeding" for s in rows) and rows
    ctx.wait(done, 120, 1.0, "all clean torrents seeding")


@check("checks_flag_faults", 60, doc="corrupt and missing torrents go downloading, never seeding")
def checks_flag_faults(ctx):
    # No peers exist here, so a torrent whose pieces are bad or absent asks
    # for them and waits: that is the state a user should see.
    seen = {}
    for t in ctx.corpus.corrupt + ctx.corpus.missing:
        s = ctx.wait(lambda t=t: state_of(ctx.api, t["info_hash"]) in ("downloading", "seeding", "error") and
                     state_of(ctx.api, t["info_hash"]), 60, 1, t["name"] + " settled")
        seen[t["name"]] = s
        ctx.must(s == "downloading", "%s is %r, want downloading" % (t["name"], s))
    ctx.notes["states"] = seen


@check("pause_resume_one", 5, doc="pause then resume one torrent, state follows")
def pause_resume_one(ctx):
    ih = ctx.corpus.clean[0]["info_hash"]
    st, body = ctx.api.post("/api/hoard/torrents/%s/pause" % ih, {})
    ctx.must(st == 200, "pause gave %s %s" % (st, str(body)[:160]))
    ctx.wait(lambda: state_of(ctx.api, ih) in ("paused", "stopped"), 5, 0.3, "paused")
    st, body = ctx.api.post("/api/hoard/torrents/%s/resume" % ih, {})
    ctx.must(st == 200, "resume gave %s %s" % (st, str(body)[:160]))
    ctx.wait(lambda: state_of(ctx.api, ih) == "seeding", 10, 0.3, "seeding again")


@check("bulk_pause_resume_50", 10, doc="a bulk stop and start over 50 selected torrents")
def bulk_pause_resume_50(ctx):
    hashes = [t["info_hash"] for t in ctx.corpus.clean[:50]]
    st, body = ctx.api.post("/api/hoard/torrents/bulk", {"action": "stop", "hashes": hashes})
    ctx.must(st == 200 and isinstance(body, dict) and body.get("applied") == 50,
             "bulk stop gave %s %s" % (st, str(body)[:200]))
    st, body = ctx.api.post("/api/hoard/torrents/bulk", {"action": "start", "hashes": hashes})
    ctx.must(st == 200 and isinstance(body, dict) and body.get("applied") == 50,
             "bulk start gave %s %s" % (st, str(body)[:200]))


@check("category_assign_and_filter", 5, doc="a new category is assigned and the page filters by it")
def category_assign_and_filter(ctx):
    ih = ctx.corpus.clean[2]["info_hash"]
    st, body = ctx.api.post("/api/categories", {"name": "e2e-movies"})
    ctx.must(st in (200, 201), "category create gave %s %s" % (st, str(body)[:160]))
    st, body = ctx.api.post("/api/hoard/torrents/%s/category" % ih, {"category": "e2e-movies"})
    ctx.must(st == 200, "assign gave %s %s" % (st, str(body)[:160]))
    st, body = ctx.api.get("/api/hoard/page?limit=500&category=e2e-movies")
    ctx.must(st == 200, "page gave %s" % st)
    text = json.dumps(body)
    ctx.must(ih in text, "the filtered page does not list the torrent")


@check("files_and_export", 3, doc="file list matches the torrent, and the .torrent exports byte for byte")
def files_and_export(ctx):
    t = ctx.corpus.clean[0]
    st, body = ctx.api.get("/api/torrents/%s/files" % t["info_hash"])
    ctx.must(st == 200, "files gave %s %s" % (st, str(body)[:120]))
    files = body if isinstance(body, list) else (body.get("files") if isinstance(body, dict) else None) or []
    ctx.must(len(files) == 1, "a single-file torrent listed %d files" % len(files))
    st, raw = ctx.api.get("/api/torrents/%s/torrent" % t["info_hash"])
    ctx.must(st == 200 and isinstance(raw, (bytes, bytearray)) and bytes(raw) == t["blob"],
             "export gave %s, bytes %s" % (st, "match" if raw == t["blob"] else "differ"))


@check("pin_unpin", 3, doc="pin a torrent, it is in the pinned list; unpin it, it is gone")
def pin_unpin(ctx):
    ih = ctx.corpus.clean[4]["info_hash"]
    st, body = ctx.api.post("/api/hoard/torrents/%s/pin" % ih, {})
    ctx.must(st == 200, "pin gave %s %s" % (st, str(body)[:120]))
    st, body = ctx.api.get("/api/hoard/pinned")
    ctx.must(st == 200 and ih in json.dumps(body), "pinned list does not show the torrent")
    st, body = ctx.api.post("/api/hoard/torrents/%s/unpin" % ih, {})
    ctx.must(st == 200, "unpin gave %s" % st)
    st, body = ctx.api.get("/api/hoard/pinned")
    ctx.must(st == 200 and ih not in json.dumps(body), "unpinned torrent still listed as pinned")


@check("tags_set_and_read", 3, doc="tags set on a torrent are read back on the list")
def tags_set_and_read(ctx):
    ih = ctx.corpus.clean[5]["info_hash"]
    st, body = ctx.api.post("/api/hoard/torrents/%s/tags" % ih, {"tags": ["e2e-tag"]})
    ctx.must(st == 200, "tags gave %s %s" % (st, str(body)[:120]))
    ctx.wait(lambda: "e2e-tag" in json.dumps(row_for(ctx.api, ih) or {}), 5, 0.3, "the tag on the row")


@check("hoard_stats_consistent", 3, doc="stats count the torrents the list shows")
def hoard_stats_consistent(ctx):
    st, body = ctx.api.get("/api/hoard/stats")
    ctx.must(st == 200 and isinstance(body, dict), "stats gave %s" % st)
    n = len(hoard_rows(ctx.api))
    total = body.get("torrents", body.get("total", n))
    ctx.must(total == n, "stats say %s torrents, the list has %d" % (total, n))


@check("verify_recheck", 30, doc="verify on a healthy torrent passes through checking back to seeding")
def verify_recheck(ctx):
    ih = ctx.corpus.clean[3]["info_hash"]
    st, body = ctx.api.post("/api/hoard/torrents/%s/verify" % ih, {})
    ctx.must(st in (200, 202), "verify gave %s %s" % (st, str(body)[:160]))
    ctx.wait(lambda: state_of(ctx.api, ih) == "seeding", 60, 0.5, "seeding after the recheck")


@check("remove_keeps_payload", 5, doc="removing a torrent drops it from the list, not its files")
def remove_keeps_payload(ctx):
    t = ctx.corpus.clean[48]
    st, body = ctx.api.delete("/api/torrents/%s" % t["info_hash"])
    ctx.must(st in (200, 204), "delete gave %s %s" % (st, str(body)[:160]))
    ctx.wait(lambda: row_for(ctx.api, t["info_hash"]) is None, 10, 0.3, "the torrent gone from the list")
    ctx.must(os.path.exists(os.path.join(ctx.container.data, "payload", t["name"])), "payload was deleted")


@check("restart_keeps_state", 60, doc="after a container restart the same torrents are back, still seeding")
def restart_keeps_state(ctx):
    before = {t["info_hash"]: state_of(ctx.api, t["info_hash"]) for t in ctx.corpus.clean[:10]}
    n_before = len(hoard_rows(ctx.api))
    ctx.container.stop(60)
    t0 = time.time()
    ctx.container.docker("start", ctx.container.name)
    ctx.wait(lambda: (ctx.api.get("/api/startup")[1] or {}).get("ready") if isinstance(
        ctx.api.get("/api/startup")[1], dict) else False, 170, 0.5, "ready after restart")
    ctx.notes["restart_ready_s"] = round(time.time() - t0, 2)
    ctx.must(len(hoard_rows(ctx.api)) == n_before, "list changed across restart")
    for ih, s in before.items():
        if s == "seeding":
            ctx.wait(lambda ih=ih: state_of(ctx.api, ih) == "seeding", 60, 1, "seeding after restart")


@check("categories_crud", 5, doc="create, list, delete a category")
def categories_crud(ctx):
    st, _ = ctx.api.post("/api/categories", {"name": "e2e-tmp"})
    ctx.must(st in (200, 201), "create gave %s" % st)
    st, body = ctx.api.get("/api/categories")
    ctx.must(st == 200 and "e2e-tmp" in json.dumps(body), "e2e-tmp not listed")
    st, _ = ctx.api.delete("/api/categories/e2e-tmp")
    ctx.must(st in (200, 204), "delete category gave %s" % st)


@check("metrics_answer", 3, doc="/metrics answers with the key")
def metrics_answer(ctx):
    st, body = ctx.api.get("/metrics")
    ctx.must(st == 200, "metrics gave %s" % st)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--image", help="start this Hydranos image in a container (needs Docker)")
    ap.add_argument("--work", help="directory for the container's volumes and the run output (required with --image)")
    ap.add_argument("--port", type=int, default=18299, help="host port for the API (default 18299)")
    ap.add_argument("--keep", action="store_true", help="leave the container and volumes in place afterwards")
    ap.add_argument("--only", nargs="*", help="run these checks and the setup they need, in order")
    ap.add_argument("--list", action="store_true", help="list the checks and their budgets, then exit")
    a = ap.parse_args()
    if a.list:
        for t in TESTS:
            print("%-28s budget %4ss  %s" % (t["name"], t["budget_s"], t["doc"]))
        return
    if not a.image or not a.work:
        raise SystemExit("give --image and --work (containers are the only target this suite starts)")
    only = select(a.only) if a.only else None
    work = os.path.abspath(a.work)
    run_dir = os.path.join(work, "run-" + time.strftime("%Y%m%d-%H%M%S"))
    name = "hydranos-e2e-%d" % a.port
    cont = Container(a.image, a.port, run_dir, name)
    corpus = Corpus(cont.data, os.path.join(run_dir, "torrents"))
    api = Api("http://127.0.0.1:%d" % a.port)
    ctx = Ctx(api, cont, run_dir, "e2e")
    ctx.corpus = corpus
    meta = {"image": a.image, "started": time.strftime("%Y-%m-%d %H:%M:%S"),
            "host": "%s %s" % (sys.platform, os.cpu_count()),
            "corpus": "%d clean, %d corrupt, %d missing, 1 garbage, 64 KiB each" % (
                len(corpus.clean), len(corpus.corrupt), len(corpus.missing))}
    try:
        results = run_all(lambda t: ctx, only=only)
    finally:
        if not a.keep:
            cont.remove()
    meta["container_kept"] = a.keep
    out = os.path.join(run_dir, "report")
    counts = write_report(out, results, meta)
    print("\nreport: %s" % os.path.join(out, "report.md"))
    print("totals: %s" % counts)
    if any(r["status"] != "pass" for r in results):
        sys.exit(1)


if __name__ == "__main__":
    main()
