#!/bin/sh
# The enrolment script gives the node an https certificate and registers it
# with that certificate's fingerprint. Runs install.sh in user mode against a
# fake curl (the controller, the release mirror and the node's own /health) and
# the real openssl: no docker, no root, no network.
#
#   sh packaging/test-enrol-tls.sh          INSTALL_SH=<file> to try another script
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
INSTALL_SH=${INSTALL_SH:-$root/install.sh}
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
export T
fail=0
check() { if [ "$2" = "$3" ]; then echo "ok   $1 = $3"; else echo "FAIL $1: expected $2, got $3"; fail=1; fi; }
yes_no() { if "$@" >/dev/null 2>&1; then echo yes; else echo no; fi; }
command -v openssl >/dev/null 2>&1 || { echo "FAIL openssl is needed to run this test"; exit 1; }

mkdir -p "$T/bin" "$T/pkg"
cat > "$T/bin/curl" <<'STUB'
#!/bin/sh
# What the script asks of the network: the controller's /health and register
# route, the release files, and the node's own /health (over https, -k).
out=""; url=""; insecure=no; wants_code=no
while [ $# -gt 0 ]; do
    case "$1" in
        -o) out=$2; shift 2 ;;
        -w) wants_code=yes; shift 2 ;;
        --data-binary) [ "$2" = "@-" ] && cat > "$T/register.body"; shift 2 ;;
        -m|-H) shift 2 ;;
        -*k*) insecure=yes; shift ;;
        -*) shift ;;
        *) url=$1; shift ;;
    esac
done
echo "$url" >> "$T/curl.log"
[ "$insecure" = no ] || echo "$url" >> "$T/curl.insecure.log"
case "$url" in
    */api/nodes/register)
        [ -z "$out" ] || cp "$T/reply" "$out"
        [ "$wants_code" = no ] || cat "$T/code" ;;
    *.sha256) cat "$T/rel.sha" ;;
    *.tar.gz) cp "$T/rel.tar.gz" "$out" ;;
    https://127.0.0.1:*/health) echo '{"status": "ok", "version": "9.9.9"}' ;;
    */health) echo '{"status": "ok", "version": "9.9.9"}' ;;
    *) echo '{}' ;;
esac
STUB
printf '#!/bin/sh\necho "192.168.99.1 controller.example"\n' > "$T/bin/getent"
printf '#!/bin/sh\necho "192.168.99.1 dev eth0 src 192.168.99.5 uid 0"\n' > "$T/bin/ip"
printf '#!/bin/sh\nexit 0\n' > "$T/bin/systemctl"
printf '#!/bin/sh\necho yes\n' > "$T/bin/loginctl"
chmod 755 "$T"/bin/*
printf '#!/bin/sh\necho hydranos 9.9.9\n' > "$T/pkg/hydranos"; chmod 755 "$T/pkg/hydranos"
tar -czf "$T/rel.tar.gz" -C "$T/pkg" hydranos
(cd "$T" && sha256sum rel.tar.gz) > "$T/rel.sha"

n=0
# enrol <controller url> <register code> <register reply> [env...]: sets status, h (the HOME used)
enrol() {
    ctl=$1; code=$2; reply=$3; shift 3
    printf '%s' "$code" > "$T/code"; printf '%s' "$reply" > "$T/reply"
    : > "$T/curl.log"; : > "$T/curl.insecure.log"; rm -f "$T/register.body"
    if env HOME="$h" PATH="$T/bin:$PATH" XDG_CONFIG_HOME="" XDG_DATA_HOME="" HYDRANOS_RELEASE_BASE=http://mirror.example "$@" \
        sh "$INSTALL_SH" --user --register-to "$ctl" --token t0k3n --name node1 --port 18199 \
        > "$T/log" 2>&1; then status="done"; else status=failed; fi
}
fresh_home() { n=$((n + 1)); h=$T/h$n; mkdir -p "$h/.local/bin"; cfg=$h/.config/hydranos; }
independent_fp() { openssl x509 -in "$1" -outform DER | sha256sum | cut -d' ' -f1; }

echo "== a new node makes its certificate and registers it by fingerprint"
fresh_home
enrol http://controller.example 200 '{"status":"ok"}'
check "install" "done" "$status"
check "certificate made" yes "$(yes_no test -s "$cfg/tls/cert.pem")"
check "key made" yes "$(yes_no test -s "$cfg/tls/key.pem")"
check "mode of the key" 600 "$(stat -c %a "$cfg/tls/key.pem")"
check "mode of the config" 600 "$(stat -c %a "$cfg/default.toml")"
check "the config serves https with it" yes "$(grep -qx "tls_cert = \"$cfg/tls/cert.pem\"" "$cfg/default.toml" && grep -qx "tls_key = \"$cfg/tls/key.pem\"" "$cfg/default.toml" && echo yes || echo no)"
fp=$(independent_fp "$cfg/tls/cert.pem")
check "registers an https url" yes "$(grep -q '"url":"https://192.168.99.5:18199"' "$T/register.body" && echo yes || echo no)"
check "registers the SHA-256 of the certificate" yes "$(grep -q "\"fingerprint\":\"$fp\"" "$T/register.body" && echo yes || echo no)"
check "never registers an http url" no "$(grep -q '"url":"http:' "$T/register.body" && echo yes || echo no)"
check "the fingerprint is shown" yes "$(grep -q "$fp" "$T/log" && echo yes || echo no)"
check "the node is probed over https" yes "$(grep -q '^https://127.0.0.1:18199/health$' "$T/curl.insecure.log" && echo yes || echo no)"
check "never probed over http" no "$(grep -q '^http://127.0.0.1:18199' "$T/curl.log" && echo yes || echo no)"
check "an http controller is warned about" yes "$(grep -q 'plain http://' "$T/log" && echo yes || echo no)"
echo "== the certificate is valid for the CERT_DAYS the script names (ten years)"
days=$(sed -n 's/^CERT_DAYS=//p' "$INSTALL_SH" | head -1)
check "CERT_DAYS" 3650 "$days"
check "still valid in 3649 days" yes "$(yes_no openssl x509 -in "$cfg/tls/cert.pem" -noout -checkend $((3649 * 86400)))"
check "expired in 3651 days" no "$(yes_no openssl x509 -in "$cfg/tls/cert.pem" -noout -checkend $((3651 * 86400)))"

echo "== a re-run keeps the certificate and the key"
enrol https://controller.example 200 "{\"status\":\"ok\",\"fingerprint\":\"$fp\"}"
check "re-run" "done" "$status"
check "same fingerprint" "$fp" "$(independent_fp "$cfg/tls/cert.pem")"
check "an https controller is not warned about" no "$(grep -q 'plain http://' "$T/log" && echo yes || echo no)"
check "the controller's record is said" yes "$(grep -q 'pinned to the certificate' "$T/log" && echo yes || echo no)"

echo "== an install from before nodes spoke https gets a certificate, and keeps its key"
fresh_home
mkdir -p "$cfg"
printf '[daemon]\napi_key = "keep-this-key"\nenrolled = true\n' > "$cfg/default.toml"; chmod 600 "$cfg/default.toml"
enrol http://controller.example 200 '{"status":"ok"}'
check "re-run" "done" "$status"
check "key kept" 1 "$(grep -c 'api_key = "keep-this-key"' "$cfg/default.toml")"
check "tls_cert added once" 1 "$(grep -c '^tls_cert' "$cfg/default.toml")"
check "tls_key added once" 1 "$(grep -c '^tls_key' "$cfg/default.toml")"
check "mode of the config" 600 "$(stat -c %a "$cfg/default.toml")"

echo "== a controller that refuses the node: the reason is shown and the script fails"
fresh_home
enrol http://controller.example 400 '{"error":"this controller does not know that fingerprint"}'
check "exit" failed "$status"
check "the reason is shown" yes "$(grep -q 'does not know that fingerprint' "$T/log" && echo yes || echo no)"
check "never says done" no "$(grep -q 'done' "$T/log" && echo yes || echo no)"
check "the by-hand advice names the https url and the fingerprint" yes "$(grep -q "url https://192.168.99.5:18199, certificate fingerprint $(independent_fp "$h/.config/hydranos/tls/cert.pem")" "$T/log" && echo yes || echo no)"

echo "== a controller that recorded another fingerprint"
fresh_home
enrol http://controller.example 200 "{\"status\":\"ok\",\"fingerprint\":\"$(printf 'ab%.0s' $(seq 1 32))\"}"
check "exit" failed "$status"
check "said" yes "$(grep -q 'do not trust this node' "$T/log" && echo yes || echo no)"

echo "== openssl cannot make the certificate"
fresh_home
mkdir -p "$T/badssl"
# shellcheck disable=SC2016 # the stub's $1 and $@ belong to the stub, not to this script
printf '#!/bin/sh\n[ "$1" = req ] && exit 1\nexec %s "$@"\n' "$(command -v openssl)" > "$T/badssl/openssl"; chmod 755 "$T/badssl/openssl"
enrol http://controller.example 200 '{"status":"ok"}' PATH="$T/badssl:$T/bin:$PATH"
check "exit" failed "$status"
check "no registration was sent" no "$(test -e "$T/register.body" && echo yes || echo no)"
check "said" yes "$(grep -q 'could not make' "$T/log" && echo yes || echo no)"

echo "== no openssl at all"
fresh_home
mkdir -p "$T/noossl"
for c in sh env sed awk grep head od tr cut mkdir chmod chown stat id readlink ls mktemp rm cat install tar sha256sum uname find mv basename dirname hostname date sleep test expr dd; do
    p=$(command -v "$c" 2>/dev/null || true); [ -n "$p" ] && [ -x "$p" ] && ln -sf "$p" "$T/noossl/$c"
done
cp "$T/bin/"* "$T/noossl/"
: > "$T/curl.log"; rm -f "$T/register.body"
if env HOME="$h" PATH="$T/noossl" XDG_CONFIG_HOME="" XDG_DATA_HOME="" "$T/noossl/sh" "$INSTALL_SH" --user --register-to http://controller.example --token t0k3n --name node1 --port 18199 > "$T/log" 2>&1; then status="done"; else status=failed; fi
check "exit" failed "$status"
check "said, with what to do" yes "$(grep -q 'openssl is needed' "$T/log" && echo yes || echo no)"
check "nothing was written" no "$(test -e "$h/.config/hydranos/default.toml" && echo yes || echo no)"

exit $fail
