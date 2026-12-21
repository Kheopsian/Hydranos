"""Protocol adapters for the other clients in the scale comparison.

Each class talks to one client over its own remote API, the way a user's
scripts would. Only what run.py needs: add .torrent files over existing data,
wait for hash checks, count torrents by state, and say which state each
torrent is in. Nothing here tunes the client, so each runs with its own
defaults apart from the settings in clients/<name>/ (no DHT, no PEX, no LSD,
no uTP, the save path at /data/payload, and the WebUI or RPC open to the benchmark).

Standard library only. Stdlib xmlrpc is used for rTorrent's XML-RPC.
"""

import base64
import json
import os
import socket
import time
import urllib.error
import urllib.request
import uuid
import xmlrpc.client

HERE = os.path.dirname(os.path.abspath(__file__))
SAVE_PATH = "/data/payload"

# Host ports the compose services publish. compose.yml reads the same variables,
# so two runs side by side only need them set to different values.
PORTS = {"qbittorrent": 28080, "transmission": 29091, "rtorrent": 25000}
PORT_VARS = {"qbittorrent": "QBIT_PORT", "transmission": "TRANSMISSION_PORT", "rtorrent": "RTORRENT_PORT"}


def _req(method, url, body=None, headers=None, timeout=60):
    data = body
    h = dict(headers or {})
    r = urllib.request.Request(url, data=data, method=method, headers=h)
    try:
        with urllib.request.urlopen(r, timeout=timeout) as resp:
            return resp.status, dict(resp.headers), resp.read()
    except urllib.error.HTTPError as e:
        return e.code, dict(e.headers), e.read()


def _multipart(fields, files):
    boundary = "scale" + uuid.uuid4().hex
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


class QBittorrent:
    """qBittorrent's WebUI API v2. The image whitelists the benchmark subnet,
    so no login is needed (clients/qbittorrent/qBittorrent.conf)."""

    name = "qbittorrent"
    service = "qbittorrent"

    def __init__(self, base):
        self.base = base.rstrip("/")

    def ready(self):
        try:
            st, _, body = _req("GET", self.base + "/api/v2/app/version", timeout=5)
        except OSError as e:  # still starting: refused or reset, not an error
            return False, str(e)[:120]
        return st == 200, body.decode("utf-8", "replace").strip()

    def settings(self):
        st, _, body = _req("GET", self.base + "/api/v2/app/preferences", timeout=30)
        p = json.loads(body) if st == 200 else {}
        utp = p.get("bittorrent_protocol")
        return {"dht": p.get("dht"), "pex": p.get("pex"), "lsd": p.get("lsd"),
                "utp": None if utp is None else utp != 1,  # 1 = TCP only
                "encryption": p.get("encryption"), "max_connec": p.get("max_connec"),
                "max_connec_per_torrent": p.get("max_connec_per_torrent"),
                "disk_cache_mb": p.get("disk_cache"), "queueing": p.get("queueing_enabled"),
                "max_active_checking": p.get("max_active_checking_torrents")}

    def add_all(self, blobs, batch, skip_checking=False):
        """Add in groups of `batch` files; qBittorrent takes many per request."""
        tally = {"added": 0, "present": 0, "refused": 0, "requests": 0}
        for i in range(0, len(blobs), batch):
            group = blobs[i:i + batch]
            tally["requests"] += 1
            body, ctype = _multipart({"savepath": SAVE_PATH, # qBittorrent 5.3 renamed skip_checking to seedMode and ignores
                                      # the old name: send both.
                                      "skip_checking": "true" if skip_checking else "false",
                                      "seedMode": "true" if skip_checking else "false",
                                      "paused": "false", "autoTMM": "false"}, group)
            st, _, res = _req("POST", self.base + "/api/v2/torrents/add", body,
                              {"Content-Type": ctype}, timeout=900)
            if st != 200:
                tally["refused"] += len(group)
                tally.setdefault("errors", []).append("%s %s" % (st, res[:200]))
                continue
            tally["added"] += len(group)
        return tally

    def torrents(self, filt=None):
        q = "?filter=%s" % filt if filt else ""
        st, _, body = _req("GET", self.base + "/api/v2/torrents/info" + q, timeout=300)
        return json.loads(body) if st == 200 else []

    # qBittorrent's own state names, folded to the names the harness uses
    # everywhere (seeding, downloading, checking, paused, error).
    MAP = {"stalledUP": "seeding", "uploading": "seeding", "queuedUP": "seeding", "forcedUP": "seeding",
           "stalledDL": "downloading", "downloading": "downloading", "queuedDL": "downloading",
           "forcedDL": "downloading", "metaDL": "downloading", "forcedMetaDL": "downloading",
           "pausedUP": "paused", "pausedDL": "paused", "stoppedUP": "paused", "stoppedDL": "paused",
           "missingFiles": "error", "error": "error", "unknown": "error"}

    def rows(self):
        """(info_hash, state) for every torrent, in the harness's state names."""
        out = []
        for t in self.torrents():
            s = t.get("state", "?")
            if s.startswith("checking") or s == "queuedForChecking":
                s = "checking"
            out.append((t["hash"].lower(), self.MAP.get(s, s)))
        return out


class Transmission:
    """Transmission's RPC. Session-id handshake (409 + header), then JSON."""

    name = "transmission"
    service = "transmission"
    STATUS = {0: "stopped", 1: "check_wait", 2: "checking", 3: "download_wait",
              4: "downloading", 5: "seed_wait", 6: "seeding"}

    def __init__(self, base):
        self.url = base.rstrip("/") + "/transmission/rpc"
        self.sid = None

    def _rpc(self, method, arguments=None, timeout=120):
        payload = json.dumps({"method": method, "arguments": arguments or {}}).encode()
        for _ in range(2):
            h = {"Content-Type": "application/json"}
            if self.sid:
                h["X-Transmission-Session-Id"] = self.sid
            st, hdrs, body = _req("POST", self.url, payload, h, timeout=timeout)
            if st == 409:
                self.sid = hdrs.get("X-Transmission-Session-Id") or hdrs.get("x-transmission-session-id")
                continue
            if st != 200:
                raise RuntimeError("transmission %s: HTTP %s %s" % (method, st, body[:200]))
            return json.loads(body)
        raise RuntimeError("transmission: no session id")

    def ready(self):
        try:
            return True, self._rpc("session-get", timeout=5)["arguments"].get("version")
        except Exception as e:  # not up yet
            return False, str(e)[:120]

    def settings(self):
        p = self._rpc("session-get")["arguments"]
        return {"dht": p.get("dht-enabled"), "pex": p.get("pex-enabled"), "lsd": p.get("lpd-enabled"),
                "utp": p.get("utp-enabled"), "encryption": p.get("encryption"),
                "peer_limit_global": p.get("peer-limit-global"),
                "peer_limit_per_torrent": p.get("peer-limit-per-torrent"), "cache_mb": p.get("cache-size-mb"),
                "version": p.get("version")}

    def add_all(self, blobs, batch=None):
        tally = {"added": 0, "present": 0, "refused": 0, "requests": len(blobs)}
        ids = []
        for name, blob in blobs:
            res = self._rpc("torrent-add", {"metainfo": base64.b64encode(blob).decode(),
                                            "download-dir": SAVE_PATH, "paused": False})
            if res.get("result") != "success":
                tally["refused"] += 1
                tally.setdefault("errors", []).append(res.get("result"))
                continue
            args = res.get("arguments", {})
            if "torrent-duplicate" in args:
                tally["present"] += 1
            else:
                tally["added"] += 1
                ids.append(args.get("torrent-added", {}).get("id"))
        # Transmission takes files of the right size on trust (a corrupt piece
        # in the middle stays "seeding"), while the others hash everything on
        # add. Ask for the check, so that all of them do the same work. Only
        # the new ones: a later batch must not re-check the earlier ones.
        if ids:
            self._rpc("torrent-verify", {"ids": ids})
        return tally

    def rows(self):
        res = self._rpc("torrent-get", {"fields": ["hashString", "status", "error", "percentDone"]})
        out = []
        for t in res["arguments"]["torrents"]:
            st = self.STATUS.get(t["status"], str(t["status"]))
            # 1 and 2 are the tracker's warning and error: not the torrent's
            # state. Only 3, a local error, is.
            if t.get("error") == 3:
                st = "error"
            out.append((t["hashString"].lower(), st))
        return out


class RTorrent:
    """rTorrent over SCGI (network.scgi.open_port), XML-RPC inside."""

    name = "rtorrent"
    service = "rtorrent"

    def __init__(self, host, port):
        self.host = host
        self.port = port
        self.last_error = None  # the newest local error rTorrent gave a torrent, for the run log
        self.tracker_messages = 0  # torrents whose last tracker reply was an error (not a state)
        self.last_tracker_message = None

    def call(self, method, *params, timeout=300):
        body = xmlrpc.client.dumps(params, method).encode()
        headers = b"CONTENT_LENGTH\x00%d\x00SCGI\x001\x00REQUEST_METHOD\x00POST\x00" % len(body)
        netstring = b"%d:%s," % (len(headers), headers)
        with socket.create_connection((self.host, self.port), timeout=timeout) as s:
            s.sendall(netstring + body)
            buf = bytearray()
            while True:
                chunk = s.recv(1 << 16)
                if not chunk:
                    break
                buf += chunk
        _, _, payload = bytes(buf).partition(b"\r\n\r\n")
        result, _ = xmlrpc.client.loads(payload)
        return result[0]

    def ready(self):
        try:
            return True, "%s, libtorrent %s" % (self.call("system.client_version", timeout=5),
                                                self.call("system.library_version", timeout=5))
        except Exception as e:
            return False, str(e)[:120]

    def settings(self):
        def get(method):
            try:
                return self.call(method, "", timeout=30)
            except Exception:  # not in this build: recorded as unknown
                return None
        dht = get("dht.statistics")
        pex = get("protocol.pex")
        return {"dht": None if not isinstance(dht, dict) else dht.get("dht") != "disable",
                "pex": None if pex is None else bool(pex),
                "lsd": False, "utp": False,  # rTorrent has neither
                "max_open_sockets": get("network.max_open_sockets"),
                "pieces_memory_max": get("pieces.memory.max"), "version": get("system.client_version")}

    def add_all(self, blobs, batch=None):
        tally = {"added": 0, "present": 0, "refused": 0, "requests": len(blobs)}
        for name, blob in blobs:
            try:
                # load.raw_start: torrent bytes, then commands applied before start.
                self.call("load.raw_start", "", xmlrpc.client.Binary(blob),
                          "d.directory.set=%s" % SAVE_PATH)
                tally["added"] += 1
            except Exception as e:
                tally["refused"] += 1
                tally.setdefault("errors", []).append(str(e)[:120])
        return tally

    def rows(self):
        rows = self.call("d.multicall2", "", "main", "d.hash=", "d.is_hash_checking=",
                         "d.complete=", "d.message=")
        out = []
        for h, checking, complete, message in rows:
            # rTorrent puts tracker replies in the same field as local errors.
            # A "Tracker:" message is the tracker's word, not the torrent's
            # state, so it is kept aside and the torrent keeps its state.
            if message and message.startswith("Tracker:"):
                self.tracker_messages += 1
                self.last_tracker_message = message
                message = ""
            if message:
                self.last_error = message
                st = "error"
            elif checking:
                st = "checking"
            elif complete:
                st = "seeding"
            else:
                st = "partial"
            out.append((h.lower(), st))
        return out


def progress(impl):
    """(torrents checking, torrents held) from one listing, for the check wait."""
    rows = impl.rows()
    return sum(1 for _, s in rows if s in ("checking", "check_wait")), len(rows)


def for_name(name, host="127.0.0.1", port=None):
    port = port or int(os.environ.get(PORT_VARS[name]) or PORTS[name])
    if name == "qbittorrent":
        return QBittorrent("http://%s:%d" % (host, port))
    if name == "transmission":
        return Transmission("http://%s:%d" % (host, port))
    if name == "rtorrent":
        return RTorrent(host, port)
    raise ValueError(name)


def write_configs(run_dir, name):
    """Copy the client's settings into the run directory, where the container
    mounts them as its config. A fresh run gets a fresh copy."""
    src = os.path.join(HERE, "clients", name)
    dst = os.path.join(run_dir, "client-conf")
    os.makedirs(dst, exist_ok=True)
    if name == "qbittorrent":
        os.makedirs(os.path.join(dst, "qBittorrent"), exist_ok=True)
        with open(os.path.join(src, "qBittorrent.conf"), "rb") as fh:
            data = fh.read()
        with open(os.path.join(dst, "qBittorrent", "qBittorrent.conf"), "wb") as fh:
            fh.write(data)
    elif name == "transmission":
        with open(os.path.join(src, "settings.json"), "rb") as fh:
            data = fh.read()
        with open(os.path.join(dst, "settings.json"), "wb") as fh:
            fh.write(data)
    return dst
