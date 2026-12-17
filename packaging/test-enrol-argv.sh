#!/bin/sh
# The enrolment's registration call must not carry the token or the node's API
# key on a command line. Runs the registration block of install.sh against a
# fake curl that records its arguments and its stdin.
#
#   sh packaging/test-enrol-argv.sh
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
t=$(mktemp -d); trap 'rm -rf "$t"' EXIT
mkdir "$t/bin"
cat > "$t/bin/curl" <<'SH'
#!/bin/sh
printf '%s\n' "$@" >> "$CAP/argv"
cat > "$CAP/stdin" 2>/dev/null || true
# The answer goes to the -o file and the status code to stdout (-w).
while [ $# -gt 0 ]; do case "$1" in -o) printf '{"status":"ok"}' > "$2"; shift 2 ;; *) shift ;; esac; done
printf 200
SH
chmod 755 "$t/bin/curl"
# the registration block: from its echo to the end of the script
sed -n '/^echo "==> registering with/,$p' "$root/install.sh" > "$t/block.sh"
[ -s "$t/block.sh" ] || { echo "FAIL registration block not found"; exit 1; }
CAP=$t PATH="$t/bin:$PATH" REGISTER_TO=http://x TOKEN=SECRET-TOKEN-123 NAME=n \
  SELF_URL_HOST=h PORT=1 API_KEY=SECRET-KEY-456 CONFIG=/c FINGERPRINT=$(printf "ab%.0s" $(seq 1 32)) sh "$t/block.sh" >/dev/null 2>"$t/err"
fail=0
if grep -q 'SECRET' "$t/argv" "$t/err"; then echo "FAIL a secret is on argv or stderr"; fail=1; else echo "ok   no secret on argv or stderr"; fi
if grep -q 'SECRET-TOKEN-123' "$t/stdin" && grep -q 'SECRET-KEY-456' "$t/stdin"; then echo "ok   body reaches curl on stdin"; else echo "FAIL body not sent on stdin"; fail=1; fi
exit $fail
