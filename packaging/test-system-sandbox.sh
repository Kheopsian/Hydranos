#!/bin/sh
# What install.sh decides in system mode, with no root, no systemd and no
# docker: HYDRANOS_PLAN=1 makes it print its decision (account, sandbox) and
# stop before anything is written. A NEW install runs as the `hydranos` account
# in a sandbox; an existing one is never changed silently (still root, still
# unsandboxed), and --migrate-user moves it to the account only after checking
# that the account can reach its data.
#
#   sh packaging/test-system-sandbox.sh          INSTALL_SH=<file> to try another script
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
INSTALL_SH=${INSTALL_SH:-$root/install.sh}
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
fail=0
check() { if [ "$2" = "$3" ]; then echo "ok   $1 = $3"; else echo "FAIL $1: expected $2, got $3"; fail=1; fi; }
has() { if grep -qxF -- "$3" "$2"; then echo "ok   $1"; else echo "FAIL $1: line '$3' not in the plan"; fail=1; fi; }
hasnt() { if grep -qF -- "$3" "$2"; then echo "FAIL $1: '$3' is in the plan"; fail=1; else echo "ok   $1"; fi; }

mkdir -p "$T/bin"
for c in systemctl runuser useradd; do printf '#!/bin/sh\nexit 0\n' > "$T/bin/$c"; done
chmod 755 "$T"/bin/*

unit=$T/hydranos.service
# plan [options...]: the install of a folder that does not exist yet, unless --dir is given.
plan() {
    HYDRANOS_PLAN=1 HYDRANOS_PLAN_MODE=system HYDRANOS_UNIT_FILE=$unit PATH="$T/bin:$PATH" \
        sh "$INSTALL_SH" --register-to http://controller.example --token t0k3n --dir "$T/node" "$@" > "$T/plan" 2> "$T/err"
}
head_of() { sed -n 's/^plan: //p' "$T/plan"; }

echo "== a new install"
rm -f "$unit"
plan || { cat "$T/err"; fail=1; }
check "decision" "mode=system new=1 run_as=hydranos sandbox=strict take_ownership=1" "$(head_of)"
has "no new privileges" "$T/plan" "NoNewPrivileges=yes"
has "read-only system" "$T/plan" "ProtectSystem=strict"
has "writes only in its folder" "$T/plan" "ReadWritePaths=$T/node"
has "no access to /home" "$T/plan" "ProtectHome=yes"
has "private /tmp" "$T/plan" "PrivateTmp=yes"
has "capabilities it uses, no more" "$T/plan" "CapabilityBoundingSet=CAP_NET_ADMIN CAP_NET_BIND_SERVICE"
has "marked, so a re-run keeps it" "$T/plan" "# hydranos-sandbox: strict"

echo "== a download folder elsewhere"
mkdir -p "$T/media"
plan --rw-path "$T/media" || { cat "$T/err"; fail=1; }
has "writable as well" "$T/plan" "ReadWritePaths=$T/node $T/media"
if plan --rw-path "$T/missing"; then s=accepted; else s=refused; fi
check "a folder that does not exist" refused "$s"

echo "== a download folder that is a link into /home"
# The folder is judged where it really is: a link to a folder under /root
# (or /home) leaves ProtectHome reachable for it, as the folder itself would.
[ -d /root ] || { echo "FAIL this test needs a /root folder"; fail=1; }
ln -s /root "$T/rootlink"
plan --rw-path "$T/rootlink" || { cat "$T/err"; fail=1; }
has "a link to /root: home stays reachable" "$T/plan" "ProtectHome=read-only"
ln -s "$T/media" "$T/medialink"
plan --rw-path "$T/medialink" || { cat "$T/err"; fail=1; }
has "a link elsewhere: home stays hidden" "$T/plan" "ProtectHome=yes"

echo "== a folder under /home"
plan --dir /home/p4-test/hydranos || { cat "$T/err"; fail=1; }
has "its own folder stays reachable" "$T/plan" "ProtectHome=read-only"

echo "== an install that already exists: nothing changes silently"
printf '[Service]\nExecStart=/usr/local/bin/hydranos\n' > "$unit"
plan || { cat "$T/err"; fail=1; }
check "still root, no sandbox" "mode=system new=0 run_as=root sandbox=none take_ownership=0" "$(head_of)"
plan --harden || { cat "$T/err"; fail=1; }
check "--harden stays the light set" "mode=system new=0 run_as=root sandbox=light take_ownership=0" "$(head_of)"
hasnt "--harden: no ProtectSystem" "$T/plan" "ProtectSystem"
printf '[Service]\nUser=hydranos\nExecStart=/usr/local/bin/hydranos\n' > "$unit"
plan || { cat "$T/err"; fail=1; }
check "an account without sandbox stays so" "mode=system new=0 run_as=hydranos sandbox=none take_ownership=1" "$(head_of)"
printf '[Service]\nUser=hydranos\n# hydranos-sandbox: strict\nExecStart=/usr/local/bin/hydranos\n' > "$unit"
plan || { cat "$T/err"; fail=1; }
check "a sandboxed install keeps it on a re-run" "mode=system new=0 run_as=hydranos sandbox=strict take_ownership=1" "$(head_of)"
# The folders a first run was given with --rw-path stay writable on a re-run
# that does not repeat them (a re-enrolment, an update).
printf '[Service]\nUser=hydranos\n# hydranos-sandbox: strict\nReadWritePaths=%s/node %s/media\nExecStart=/usr/local/bin/hydranos\n' "$T" "$T" > "$unit"
plan || { cat "$T/err"; fail=1; }
has "a re-run keeps the folders already writable" "$T/plan" "ReadWritePaths=$T/node $T/media"
plan --rw-path "$T/media" || { cat "$T/err"; fail=1; }
has "a folder named again is listed once" "$T/plan" "ReadWritePaths=$T/node $T/media"
printf '[Service]\nUser=hydranos\n# hydranos-sandbox: strict\nReadWritePaths=%s/node %s/rootlink\nExecStart=/usr/local/bin/hydranos\n' "$T" "$T" > "$unit"
plan || { cat "$T/err"; fail=1; }
has "a kept folder under /root keeps home reachable" "$T/plan" "ProtectHome=read-only"

echo "== --migrate-user"
printf '[Service]\nExecStart=/usr/local/bin/hydranos\n' > "$unit"
mkdir -p "$T/node"
printf '[daemon]\ndata_dir = "%s/node/data"\n' "$T" > "$T/node/default.toml"
plan --migrate-user || { cat "$T/err"; fail=1; }
check "data under the folder: moved, no sandbox added" "mode=system new=0 run_as=hydranos sandbox=none take_ownership=1" "$(head_of)"
printf '[daemon]\ndata_dir = "%s/elsewhere"\n' "$T" > "$T/node/default.toml"
if plan --migrate-user; then s=accepted; else s=refused; fi
check "data outside the folder, not the account's" refused "$s"
check "the reason is given" yes "$(grep -q 'Nothing was changed' "$T/err" && echo yes || echo no)"
if plan --drop-root; then s=accepted; else s=refused; fi
check "--drop-root is the same option" refused "$s"

exit $fail
