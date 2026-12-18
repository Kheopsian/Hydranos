#!/bin/sh
# install.sh and a release older than the installed one: refused unless
# --force, whatever the controller's /health names; a newer one, or a first
# install, goes through. No docker, no root, no network.
#
#   sh packaging/test-rollback.sh          INSTALL_SH=<file> to try another script
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
INSTALL_SH=${INSTALL_SH:-$root/install.sh}
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
export T
fail=0
check() { if [ "$2" = "$3" ]; then echo "ok   $1 = $3"; else echo "FAIL $1: expected $2, got $3"; fail=1; fi; }

mkdir -p "$T/bin" "$T/pkg"
cat > "$T/bin/curl" <<'STUB'
#!/bin/sh
out=""; url=""; wants_code=no
while [ $# -gt 0 ]; do
    case "$1" in
        -o) out=$2; shift 2 ;;
        --data-binary) [ "$2" = "@-" ] && cat >/dev/null; shift 2 ;;
        -w) wants_code=yes; shift 2 ;;
        -m|-H) shift 2 ;;
        -*) shift ;;
        *) url=$1; shift ;;
    esac
done
echo "$url" >> "$T/curl.log"
case "$url" in
    *.sha256) cat "$T/rel.sha" ;;
    *.tar.gz) cp "$T/rel.tar.gz" "$out" ;;
    */api/nodes/register)
        [ -z "$out" ] || echo '{"status":"ok"}' > "$out"
        [ "$wants_code" = no ] || printf 200 ;;
    */health) printf '{"status": "ok", "version": "%s"}\n' "$(cat "$T/health_ver")" ;;
    *) echo '{}' ;;
esac
STUB
printf '#!/bin/sh\necho "192.0.2.1 controller.example"\n' > "$T/bin/getent"
printf '#!/bin/sh\necho "192.0.2.1 dev eth0 src 192.0.2.5 uid 0"\n' > "$T/bin/ip"
printf '#!/bin/sh\nexit 0\n' > "$T/bin/systemctl"
printf '#!/bin/sh\necho yes\n' > "$T/bin/loginctl"
chmod 755 "$T"/bin/*

printf '#!/bin/sh\necho hydranos NEWBIN\n' > "$T/pkg/hydranos"
chmod 755 "$T/pkg/hydranos"
tar -czf "$T/rel.tar.gz" -C "$T/pkg" hydranos
(cd "$T" && sha256sum rel.tar.gz) > "$T/rel.sha"

# run <controller version> <installed version|""> [env...]; INSTALL_OPTS adds options
n=0
INSTALL_OPTS=""
run() {
    ctl=$1; have=$2; shift 2
    n=$((n + 1)); h=$T/h$n; mkdir -p "$h/.local/bin"
    echo "$ctl" > "$T/health_ver"
    if [ -n "$have" ]; then
        printf '#!/bin/sh\necho hydranos %s\n' "$have" > "$h/.local/bin/hydranos"; chmod 755 "$h/.local/bin/hydranos"
    fi
    : > "$T/curl.log"
    # shellcheck disable=SC2086
    if env HOME="$h" PATH="$T/bin:$PATH" XDG_CONFIG_HOME="" XDG_DATA_HOME="" "$@" \
        sh "$INSTALL_SH" --user --register-to http://controller.example --token t0k3n --port 18199 $INSTALL_OPTS \
        > "$T/log" 2>&1; then status="done"; else status=refused; fi
    bin=$("$h/.local/bin/hydranos" 2>/dev/null || echo none)
}

echo "== first install, and a newer release over an older one"
run 4.12.0 "" HYDRANOS_X=1
check "first install" "done NEWBIN" "$status ${bin#hydranos }"
run 4.13.0 4.12.0 HYDRANOS_X=1
check "newer than installed" "done NEWBIN" "$status ${bin#hydranos }"
run 4.12.0 4.12.0 HYDRANOS_X=1
check "the same release again" "done NEWBIN" "$status ${bin#hydranos }"

echo "== a controller that names an older release than the installed one"
run 3.0.0 4.12.0 HYDRANOS_X=1
check "older than installed" "refused 4.12.0" "$status ${bin#hydranos }"
check "nothing downloaded" no "$(grep -q 'tar.gz' "$T/curl.log" && echo yes || echo no)"
check "the refusal names --force" yes "$(grep -q -- '--force' "$T/log" && echo yes || echo no)"
run 4.9.0 4.12.0 HYDRANOS_X=1
check "older minor, two digits against one" "refused 4.12.0" "$status ${bin#hydranos }"
INSTALL_OPTS="--force"
run 3.0.0 4.12.0 HYDRANOS_X=1
check "older than installed, --force" "done NEWBIN" "$status ${bin#hydranos }"
INSTALL_OPTS=""

echo "== the version the enrolment command pins wins over /health"
run 3.0.0 "" HYDRANOS_VERSION_PIN=v4.13.0
check "pinned install" "done NEWBIN" "$status ${bin#hydranos }"
check "the pinned release is fetched" yes "$(grep -q '/v4.13.0/' "$T/curl.log" && echo yes || echo no)"
check "the /health release is not" no "$(grep -q '/v3.0.0/' "$T/curl.log" && echo yes || echo no)"

exit $fail
