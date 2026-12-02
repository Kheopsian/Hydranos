#!/bin/sh
# Checks packaging/release-notes.sh, which writes the body of a GitHub release
# from that version's section of CHANGELOG.md instead of the commit log.
#
#   sh packaging/test-release-notes.sh
set -eu

here=$(cd "$(dirname "$0")" && pwd)
notes="$here/release-notes.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
fails=0
ok() { echo "ok   $1"; }
ko() { echo "FAIL $1"; fails=$((fails + 1)); }

cat > "$tmp/CHANGELOG.md" <<'EOF'
# Changelog

Text before the first release.

## Unreleased -- next things

### Fixed
- not released yet

## v2.1.0 -- the second release

### Added
- fix(peer): one
- fix(tracker): two

### Fixed
- three

## v2.0.10 -- a patch whose number starts like the next one

### Fixed
- four

## v2.0.1 -- older

### Fixed
- five
EOF

out=$(sh "$notes" v2.1.0 linux,windows "$tmp/CHANGELOG.md") || { ko "v2.1.0 refused"; out=; }
has() { printf '%s\n' "$out" | grep -qx -- "$1"; }
first=$(printf '%s\n' "$out" | sed -n 1p)
if [ "$first" = "Platforms: linux, windows" ]; then ok "platforms line first"; else ko "first line: $first"; fi
if has "the second release"; then ok "the title follows"; else ko "title missing"; fi
if has "- fix(tracker): two" && has "- three"; then ok "the whole section, every subsection"; else ko "section cut short"; fi
if printf '%s\n' "$out" | grep -q -e "four" -e "not released" -e "^## "; then
    ko "another section leaked in"
else
    ok "nothing from the other sections"
fi

out=$(sh "$notes" v2.0.1 linux "$tmp/CHANGELOG.md") || out=
if has "- five" && ! printf '%s\n' "$out" | grep -q four; then
    ok "v2.0.1 is not v2.0.10"
else
    ko "v2.0.1 read the wrong section: $out"
fi

if sh "$notes" v9.9.9 linux "$tmp/CHANGELOG.md" >/dev/null 2>"$tmp/err"; then
    ko "a version with no section was accepted"
elif grep -q "v9.9.9" "$tmp/err"; then
    ok "no section: refused, and says which"
else
    ko "refused without saying why"
fi

printf '## v3.0.0 -- empty\n\n## v2.9.0 -- prev\n- x\n' > "$tmp/empty.md"
if sh "$notes" v3.0.0 linux "$tmp/empty.md" >/dev/null 2>&1; then
    ko "an empty section was accepted"
else
    ok "an empty section is refused"
fi

# The real changelog: every released section must produce notes.
real=0
for tag in $(sed -n 's/^## \(v[0-9][0-9.]*\) .*/\1/p' "$here/../CHANGELOG.md" | head -5); do
    sh "$notes" "$tag" linux "$here/../CHANGELOG.md" >/dev/null || { ko "CHANGELOG.md: $tag"; real=1; }
done
if [ "$real" -eq 0 ]; then ok "CHANGELOG.md: the last five releases have notes"; fi

[ "$fails" -eq 0 ] || { echo "$fails failure(s)"; exit 1; }
echo "release notes: all good"
