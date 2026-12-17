#!/bin/sh
# Runs the node enrolment script (install.sh at the root) in its "system" mode,
# as root in a throwaway Debian container, against a stand-in controller and
# release mirror on loopback. Checks that an archive whose SHA-256 does not
# match the published one is never installed, and that the config holding the
# node's API key is readable by its owner alone.
#
#   sh packaging/test-enrol.sh           (needs docker and network for apt)
set -eu

if [ "${1:-}" != "--inside" ]; then
    root=$(cd "$(dirname "$0")/.." && pwd)
    exec docker run --rm -v "$root/install.sh":/src/install.sh:ro -v "$root/packaging/test-enrol.sh":/src/test-enrol.sh:ro \
        debian:bookworm-slim sh /src/test-enrol.sh --inside
fi

apt-get update -qq >/dev/null && apt-get install -y -qq curl iproute2 python3 openssl >/dev/null 2>&1

fail=0
check() { # check <what> <expected> <actual>
    if [ "$2" = "$3" ]; then echo "ok   $1 = $3"; else echo "FAIL $1: expected $2, got $3"; fail=1; fi
}

printf '#!/bin/sh\necho "systemctl $*" >> /tmp/systemctl.log\n' > /usr/local/bin/systemctl
chmod 755 /usr/local/bin/systemctl
mkdir -p /etc/systemd/system

case "$(uname -m)" in aarch64|arm64) ARCH=arm64 ;; *) ARCH=amd64 ;; esac
VER=v9.9.9
srv=/tmp/srv
mkdir -p "$srv/dl/$VER" /tmp/good /tmp/bad
printf '#!/bin/sh\necho hydranos 9.9.9 good\n' > /tmp/good/hydranos
printf '#!/bin/sh\necho hydranos 9.9.9 altered\n' > /tmp/bad/hydranos
chmod 755 /tmp/good/hydranos /tmp/bad/hydranos
tar -czf /tmp/good.tar.gz -C /tmp/good hydranos
tar -czf /tmp/bad.tar.gz -C /tmp/bad hydranos
name="hydranos-$VER-linux-$ARCH.tar.gz"
(cd /tmp && sha256sum good.tar.gz | sed "s/good.tar.gz/$name/") > "$srv/dl/$VER/$name.sha256"

# The controller and the mirror in one: /health, the downloads, and the
# registration the script ends with, over http on 18199. The node itself answers
# /health over https on 18200 (the script makes its certificate; this one is the
# stand-in daemon's own).
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -keyout /tmp/node.key -out /tmp/node.pem -days 2 -subj /CN=stand-in >/dev/null 2>&1
cat > /tmp/srv.py <<'PY'
import http.server, os, ssl, sys, threading
srv = sys.argv[1]
class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def reply(self, code, body, ctype="application/json"):
        self.send_response(code); self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body))); self.end_headers(); self.wfile.write(body)
    def do_GET(self):
        if self.path == "/health":
            ver = open("/tmp/health_ver").read().strip() if os.path.exists("/tmp/health_ver") else "9.9.9"
            return self.reply(200, ('{"status": "ok", "version": "%s"}' % ver).encode())
        p = os.path.join(srv, self.path.lstrip("/"))
        if os.path.isfile(p):
            return self.reply(200, open(p, "rb").read(), "application/octet-stream")
        self.reply(404, b"{}")
    def do_POST(self):
        self.rfile.read(int(self.headers.get("Content-Length", 0)))
        self.reply(200, b'{"ok": true}')
ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
ctx.load_cert_chain("/tmp/node.pem", "/tmp/node.key")
node = http.server.ThreadingHTTPServer(("127.0.0.1", 18200), H)
node.socket = ctx.wrap_socket(node.socket, server_side=True)
threading.Thread(target=node.serve_forever, daemon=True).start()
http.server.ThreadingHTTPServer(("127.0.0.1", 18199), H).serve_forever()
PY
python3 /tmp/srv.py "$srv" &
i=0; until curl -fs -m 1 http://127.0.0.1:18199/health >/dev/null 2>&1 || [ $i -ge 50 ]; do i=$((i + 1)); sleep 0.2; done

enrol() { # enrol [options...]; a later --dir wins
    HYDRANOS_RELEASE_BASE=http://127.0.0.1:18199/dl sh /src/install.sh \
        --register-to http://127.0.0.1:18199 --token t0k3n --port 18200 --dir /opt/hydranos "$@" >/tmp/enrol.log 2>&1
}
unit=/etc/systemd/system/hydranos.service
account_of_unit() { sed -n 's/^User=//p' "$unit"; }

echo "== an archive that does not match its published checksum"
cp /tmp/bad.tar.gz "$srv/dl/$VER/$name"
if enrol; then status=installed; else status=refused; fi
check "altered archive" refused "$status"
check "binary left in place" absent "$( [ -e /usr/local/bin/hydranos ] && echo present || echo absent)"
check "mode of the config" 600 "$(stat -c %a /opt/hydranos/default.toml)"

echo "== the archive the checksum describes"
cp /tmp/good.tar.gz "$srv/dl/$VER/$name"
if enrol; then status=installed; else status=refused; cat /tmp/enrol.log; fi
check "matching archive" installed "$status"
check "installed binary" "hydranos 9.9.9 good" "$(/usr/local/bin/hydranos 2>/dev/null || true)"
check "mode of the config" 600 "$(stat -c %a /opt/hydranos/default.toml)"

echo "== a controller version that is not a plain version number"
# The version is spliced into the download URL, so a value with path
# segments would send the download somewhere else, next to a checksum served
# from the same place. A copy of the good archive and its checksum at the spot
# such a version would resolve to makes the difference visible.
rm -f /usr/local/bin/hydranos
for a in amd64 arm64; do
    cp /tmp/good.tar.gz "$srv/evil-linux-$a.tar.gz"
    (cd /tmp && sha256sum good.tar.gz) > "$srv/evil-linux-$a.tar.gz.sha256"
done
echo '9.9.9/../../evil' > /tmp/health_ver
if enrol; then status=installed; else status=refused; fi
check "path-like version" refused "$status"
check "binary left in place" absent "$( [ -e /usr/local/bin/hydranos ] && echo present || echo absent)"
check "reason given" yes "$(grep -q 'not a plain version number' /tmp/enrol.log && echo yes || echo no)"
rm -f /tmp/health_ver

echo "== a new install runs as its own account"
if enrol; then status=installed; else status=refused; cat /tmp/enrol.log; fi
check "install" installed "$status"
check "account in the unit" hydranos "$(account_of_unit)"
check "owner of the config" hydranos "$(stat -c %U /opt/hydranos/default.toml)"
check "owner of the data folder" hydranos "$(stat -c %U /opt/hydranos/data)"
check "mode of the folder left alone" 755 "$(stat -c %a /opt/hydranos)"
check "owner of the binary" root "$(stat -c %U /usr/local/bin/hydranos)"

echo "== a link planted by the account is not followed with root's rights"
echo secret > /tmp/rootfile; chmod 644 /tmp/rootfile
sed -i '/^enrolled/d' /opt/hydranos/default.toml
ln -s /tmp/rootfile /opt/hydranos/default.toml.new
enrol || true
check "root's file" secret "$(cat /tmp/rootfile)"
check "mode of root's file" 644 "$(stat -c %a /tmp/rootfile)"
rm -f /opt/hydranos/default.toml.new
if enrol; then status=installed; else status=refused; cat /tmp/enrol.log; fi
check "re-run" installed "$status"
check "enrolled mark added back" 1 "$(grep -c '^enrolled = true' /opt/hydranos/default.toml)"
check "owner of the config" hydranos "$(stat -c %U /opt/hydranos/default.toml)"

echo "== an install that runs as root"
sed -i '/^User=/d' "$unit"
chown -R root:root /opt/hydranos
if enrol; then status=installed; else status=refused; cat /tmp/enrol.log; fi
check "re-run" installed "$status"
check "account in the unit" "" "$(account_of_unit)"
check "owner of the config" root "$(stat -c %U /opt/hydranos/default.toml)"
if enrol --drop-root; then status=installed; else status=refused; cat /tmp/enrol.log; fi
check "re-run with --drop-root" installed "$status"
check "account in the unit" hydranos "$(account_of_unit)"
check "owner of the config" hydranos "$(stat -c %U /opt/hydranos/default.toml)"

echo "== a config the folder's owner cannot read"
sed -i '/^User=/d' "$unit"
chown nobody /opt/hydranos
chown root:root /opt/hydranos/default.toml
sed -i '/^enrolled/d' /opt/hydranos/default.toml
before=$(sha256sum < /opt/hydranos/default.toml)
if enrol; then status=installed; else status=refused; fi
check "unreadable config" refused "$status"
check "config untouched" "$before" "$(sha256sum < /opt/hydranos/default.toml)"
chown -R root:root /opt/hydranos

echo "== a config with no key"
cp /opt/hydranos/default.toml /tmp/default.toml.kept
sed -i '/^api_key/d' /opt/hydranos/default.toml
before=$(sha256sum < /opt/hydranos/default.toml)
if enrol; then status=installed; else status=refused; fi
check "config with no key" refused "$status"
check "config untouched" "$before" "$(sha256sum < /opt/hydranos/default.toml)"
cp /tmp/default.toml.kept /opt/hydranos/default.toml

echo "== a folder that holds other things"
rm -f "$unit"
mkdir -p /var/shared && touch /var/shared/theirs
for d in /var/shared /srv; do
    if enrol --dir "$d"; then status=installed; else status=refused; fi
    check "--dir $d" refused "$status"
done
check "owner of their file" root "$(stat -c %U /var/shared/theirs)"

echo "== no useradd"
userdel hydranos
mv "$(command -v useradd)" /tmp/useradd.away
rm -f /usr/local/bin/hydranos
if enrol --dir /opt/second; then status=installed; else status=refused; fi
check "without useradd" refused "$status"
check "binary left in place" absent "$( [ -e /usr/local/bin/hydranos ] && echo present || echo absent)"

exit $fail
