#!/bin/sh
# The registration step of the enrolment script (install.sh at the root): a
# controller that refuses the node is not "done". The reason it sent is shown,
# the script exits non-zero, and the message that follows never advises an
# address that was just refused. Runs the registration block against a fake
# curl that answers what the test says. No docker, no root, no network.
#
#   sh packaging/test-enrol-register.sh
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
t=$(mktemp -d); trap 'rm -rf "$t"' EXIT
mkdir "$t/bin"
cat > "$t/bin/curl" <<'SH'
#!/bin/sh
printf '%s\n' "$@" >> "$CAP/argv"
cat > "$CAP/stdin" 2>/dev/null || true
while [ $# -gt 0 ]; do case "$1" in -o) cp "$CAP/reply" "$2"; shift 2 ;; *) shift ;; esac; done
cat "$CAP/code"
SH
chmod 755 "$t/bin/curl"
sed -n '/^echo "==> registering with/,$p' "${INSTALL_SH:-$root/install.sh}" > "$t/block.sh"
[ -s "$t/block.sh" ] || { echo "FAIL registration block not found"; exit 1; }
fail=0
check() { if [ "$2" = "$3" ]; then echo "ok   $1 = $3"; else echo "FAIL $1: expected $2, got $3"; fail=1; fi; }
register() { # register <code> <reply body> -> sets status, out, err
    printf '%s' "$1" > "$t/code"; printf '%s' "$2" > "$t/reply"; : > "$t/argv"
    if CAP=$t PATH="$t/bin:$PATH" REGISTER_TO=http://x TOKEN=t NAME=n SELF_URL_HOST=192.0.2.9 PORT=8199 \
        API_KEY=k CONFIG=/c FINGERPRINT=$(printf "ab%.0s" $(seq 1 32)) sh "$t/block.sh" > "$t/out" 2> "$t/err"; then status=0; else status=$?; fi
}

echo "== a controller that refuses the node"
register 400 '{"error":"192.0.2.9 is declared over cleartext http://: add its network to node_trusted_networks"}'
check "exit status is not 0" 1 "$status"
check "the reason is shown" yes "$(grep -q 'node_trusted_networks' "$t/err" && echo yes || echo no)"
check "the HTTP code is shown" yes "$(grep -q 'HTTP 400' "$t/err" && echo yes || echo no)"
check "never says done" no "$(grep -q 'done' "$t/out" "$t/err" && echo yes || echo no)"
check "the by-hand advice does not name an http:// address" no "$(grep -q 'http://192.0.2.9' "$t/err" && echo yes || echo no)"

echo "== a controller that does not answer"
register 000 ''
check "exit status is not 0" 1 "$status"
check "says it failed" yes "$(grep -q 'registering failed' "$t/err" && echo yes || echo no)"

echo "== a controller that accepts"
register 200 '{"status":"ok"}'
check "exit status" 0 "$status"
check "done is said" yes "$(grep -q 'The node is in the fleet' "$t/out" && echo yes || echo no)"

exit $fail
