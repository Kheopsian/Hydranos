#!/bin/sh
# install.sh and the release signature: with a release key, an archive that is
# unsigned, badly signed, signed for another release, or older than the
# installed one is never installed; without one the checksum path is unchanged.
# minisign itself is a stand-in (it accepts a signature file whose first line
# is VALID and the key TESTKEY, and prints its second line as the trusted
# comment): this tests the script's decisions, not Ed25519. No docker, no root,
# no network.
#
#   sh packaging/test-signed-install.sh          INSTALL_SH=<file> to try another script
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
    *.minisig) [ -f "$T/rel.minisig" ] || exit 22; if [ -n "$out" ]; then cp "$T/rel.minisig" "$out"; else cat "$T/rel.minisig"; fi ;;
    *.tar.gz) cp "$T/rel.tar.gz" "$out" ;;
    */api/nodes/register)
        [ -z "$out" ] || echo '{"status":"ok"}' > "$out"
        [ "$wants_code" = no ] || printf 200 ;;
    */health) printf '{"status": "ok", "version": "%s"}\n' "$(cat "$T/health_ver")" ;;
    *) echo '{}' ;;
esac
STUB
cat > "$T/bin/minisign" <<'STUB'
#!/bin/sh
key=""; sig=""
while [ $# -gt 0 ]; do
    case "$1" in -P) key=$2; shift 2 ;; -x) sig=$2; shift 2 ;; *) shift ;; esac
done
[ "$key" = TESTKEY ] && [ "$(sed -n 1p "$sig")" = VALID ] || { echo "Signature verification failed" >&2; exit 1; }
echo "Signature and comment signature verified"
echo "Trusted comment: $(sed -n 2p "$sig")"
STUB
printf '#!/bin/sh\necho "192.168.99.1 controller.example"\n' > "$T/bin/getent"
printf '#!/bin/sh\necho "192.168.99.1 dev eth0 src 192.168.99.5 uid 0"\n' > "$T/bin/ip"
printf '#!/bin/sh\nexit 0\n' > "$T/bin/systemctl"
printf '#!/bin/sh\necho yes\n' > "$T/bin/loginctl"
chmod 755 "$T"/bin/*

case "$(uname -m)" in aarch64|arm64) ARCH=arm64 ;; *) ARCH=amd64 ;; esac
printf '#!/bin/sh\necho hydranos NEWBIN\n' > "$T/pkg/hydranos"
chmod 755 "$T/pkg/hydranos"
tar -czf "$T/rel.tar.gz" -C "$T/pkg" hydranos
(cd "$T" && sha256sum rel.tar.gz) > "$T/rel.sha"

# run <name> <controller version> <installed version|""> <signature file text|""> [env...] -- [options]
n=0
run() {
    ctl=$1; have=$2; sigtext=$3; shift 3
    n=$((n + 1)); h=$T/h$n; mkdir -p "$h/.local/bin"
    echo "$ctl" > "$T/health_ver"
    if [ -n "$have" ]; then
        printf '#!/bin/sh\necho hydranos %s\n' "$have" > "$h/.local/bin/hydranos"; chmod 755 "$h/.local/bin/hydranos"
    fi
    rm -f "$T/rel.minisig"
    [ -z "$sigtext" ] || printf '%s\n' "$sigtext" > "$T/rel.minisig"
    : > "$T/curl.log"
    if env HOME="$h" PATH="$T/bin:$PATH" XDG_CONFIG_HOME="" XDG_DATA_HOME="" "$@" \
        sh $INSTALL_SH --user --register-to http://controller.example --token t0k3n --port 18199 \
        > "$T/log" 2>&1; then status=done; else status=refused; fi
    bin=$("$h/.local/bin/hydranos" 2>/dev/null || echo none)
}
good="VALID
hydranos v4.12.0 hydranos-v4.12.0-linux-$ARCH.tar.gz"
other="VALID
hydranos v4.0.0 hydranos-v4.0.0-linux-$ARCH.tar.gz"

echo "== no key in the script: the checksum path, as before"
run 4.12.0 "" "" HYDRANOS_X=1
check "unsigned release, no key" "done NEWBIN" "$status ${bin#hydranos }"
check "the missing key is said" yes "$(grep -q 'no release signing key' "$T/log" && echo yes || echo no)"

echo "== with a key"
run 4.12.0 "" "$good" HYDRANOS_RELEASE_PUBKEY=TESTKEY
check "a good signature" "done NEWBIN" "$status ${bin#hydranos }"
run 4.12.0 "" "" HYDRANOS_RELEASE_PUBKEY=TESTKEY
check "no signature published" "refused none" "$status $bin"
run 4.12.0 "" "BAD
x" HYDRANOS_RELEASE_PUBKEY=TESTKEY
check "a bad signature" "refused none" "$status $bin"
run 4.12.0 "" "$other" HYDRANOS_RELEASE_PUBKEY=TESTKEY
check "signed for another release" "refused none" "$status $bin"
run 4.12.0 "" "$good" HYDRANOS_RELEASE_PUBKEY=WRONGKEY
check "another key" "refused none" "$status $bin"
mv "$T/bin/minisign" "$T/minisign.away"
run 4.12.0 "" "$good" HYDRANOS_RELEASE_PUBKEY=TESTKEY
check "no minisign here" "refused none" "$status $bin"
mv "$T/minisign.away" "$T/bin/minisign"

echo "== a controller that names an older release than the installed one"
old="VALID
hydranos v3.0.0 hydranos-v3.0.0-linux-$ARCH.tar.gz"
run 3.0.0 4.12.0 "$old" HYDRANOS_RELEASE_PUBKEY=TESTKEY
check "older than installed, genuinely signed" "refused 4.12.0" "$status ${bin#hydranos }"
run 4.13.0 4.12.0 "VALID
hydranos v4.13.0 hydranos-v4.13.0-linux-$ARCH.tar.gz" HYDRANOS_RELEASE_PUBKEY=TESTKEY
check "newer than installed" "done NEWBIN" "$status ${bin#hydranos }"
# --force goes through env here only because run() takes no options: use a wrapper.
INSTALL_FORCE=$T/force.sh
printf '#!/bin/sh\nexec sh "%s" --force "$@"\n' "$INSTALL_SH" > "$INSTALL_FORCE"
save=$INSTALL_SH; INSTALL_SH=$INSTALL_FORCE
run 3.0.0 4.12.0 "$old" HYDRANOS_RELEASE_PUBKEY=TESTKEY
check "older than installed, --force" "done NEWBIN" "$status ${bin#hydranos }"
INSTALL_SH=$save
run 3.0.0 4.12.0 "" HYDRANOS_X=1
check "older than installed, no key: unchanged" "done NEWBIN" "$status ${bin#hydranos }"

exit $fail
