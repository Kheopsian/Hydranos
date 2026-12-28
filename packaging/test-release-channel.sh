#!/bin/sh
# Checks packaging/release-channel.sh (which tag becomes "latest", and which is a
# pre-release) on a scratch repository.
#
#   sh packaging/test-release-channel.sh
set -eu

here=$(cd "$(dirname "$0")" && pwd)
channel="$here/release-channel.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
fails=0
ok() { echo "ok   $1"; }
ko() { echo "FAIL $1"; fails=$((fails + 1)); }

g=$tmp/repo
git init -q -b main "$g"
gi() { git -C "$g" -c user.name=t -c user.email=t@example.invalid -c commit.gpgsign=false -c tag.gpgsign=false "$@"; }
commit() { gi commit -q --allow-empty -m "$1"; }
expect() { # name, tag, prerelease, latest
    out=$(cd "$g" && sh "$channel" "$2" main 2>/dev/null) || out="refused"
    want=$(printf 'prerelease=%s\nlatest=%s' "$3" "$4")
    if [ "$out" = "$want" ]; then ok "$1"; else ko "$1: $(printf '%s' "$out" | tr '\n' ' ')"; fi
}

commit one
gi tag v4.9.0
commit two
gi tag v4.10.0
expect "the highest plain tag on main is the latest" v4.10.0 false true
expect "4.9.0 is below 4.10.0, although it sorts above as text" v4.9.0 false false

gi checkout -q -b v5
commit "v5 work"
gi tag v5.0.0-rc.1
expect "a release candidate is a pre-release, never the latest" v5.0.0-rc.1 true false
expect "a candidate elsewhere does not take the place of v4" v4.10.0 false true
gi tag v5.0.0
expect "a plain tag that is not on main is not the latest" v5.0.0 false false
expect "nor does it take the place of the one on main" v4.10.0 false true

gi checkout -q main
gi branch v4
gi merge -q --no-ff -m "v5 lands" v5
expect "the same tag, once main holds it" v5.0.0 false true
expect "a candidate stays a pre-release once main holds it" v5.0.0-rc.1 true false
gi checkout -q v4
commit "security fix"
gi tag v4.20.1
expect "a fix of the older line does not replace v5" v4.20.1 false false
expect "v5 stays the latest after it" v5.0.0 false true

gi tag -a -m annotated v4.20.2
expect "an annotated tag reads the same" v4.20.2 false false
gi tag v5
expect "a tag that is no version is never the latest" v5 true false
if (cd "$g" && sh "$channel" v9.9.9 main) > /dev/null 2>&1; then ko "an unknown tag is accepted"
else ok "an unknown tag is refused"; fi
if (cd "$g" && sh "$channel" v5.0.0 no-such-branch) > "$tmp/out" 2>/dev/null; then ko "a missing main is accepted"
elif [ -s "$tmp/out" ]; then ko "a missing main still printed an answer"
else ok "a missing main is refused, with no answer"; fi

if [ "$fails" -ne 0 ]; then echo "$fails failure(s)"; exit 1; fi
echo "all passed"
