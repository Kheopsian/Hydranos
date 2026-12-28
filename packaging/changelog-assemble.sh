#!/bin/sh
# Turns the fragments of changelog.d/ into the section of a release, at the top
# of CHANGELOG.md, and removes the fragments it used.
#
#   sh packaging/changelog-assemble.sh [--dry-run] vX.Y.Z[-rc.N] "title"
#
# A change is written as one file, changelog.d/<zone>-<slug>.<type>.md, so that
# two pull requests never edit the same lines. The section comes out with its
# subsections in the order Security, Added, Changed, Fixed, Removed, Deprecated,
# and inside each of them the fragments sorted by file name, which keeps one
# zone (peer, tracker, ...) together.
#
# Refuses, and writes nothing (exit 1), when: there is no fragment; a fragment
# is empty, has an unknown type or a badly formed name; the version already has
# a section; CHANGELOG.md still has a `## Unreleased` section; the title is
# empty. --dry-run prints the section and changes nothing.
#
# HYDRANOS_ROOT (default: the repository holding this script) names the folder
# that holds CHANGELOG.md and changelog.d/; the tests point it at a scratch one.
# typhon-engine/changelog_build.rs does the same assembly at build time, with
# the same order and the same sort: change one, change the other.
set -eu

LC_ALL=C
export LC_ALL

dry=0
if [ "${1:-}" = "--dry-run" ]; then
    dry=1
    shift
fi
if [ $# -ne 2 ]; then
    echo "usage: sh packaging/changelog-assemble.sh [--dry-run] vX.Y.Z[-rc.N] \"title\"" >&2
    exit 2
fi
version=$1
title=$2

root=${HYDRANOS_ROOT:-$(dirname "$0")/..}
changelog=$root/CHANGELOG.md
dir=$root/changelog.d

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
errors=$tmp/errors
: > "$errors"
bad() { echo "changelog-assemble: $1" >> "$errors"; }

printf '%s' "$version" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+(-rc\.[0-9]+)?$' ||
    bad "\"$version\" is not a version like v4.13.0 or v5.0.0-rc.1"
printf '%s' "$title" | grep -q '[^[:space:]]' || bad "the title is empty"
[ -f "$changelog" ] || bad "$changelog does not exist"
if [ -f "$changelog" ]; then
    if grep -q '^## Unreleased' "$changelog"; then
        bad "$changelog still has a \"## Unreleased\" section: convert its entries to fragments in changelog.d/ first"
    fi
    if awk -v v="$version" '/^## / && $2 == v { f = 1 } END { exit !f }' "$changelog"; then
        bad "$changelog already has a section for $version"
    fi
fi

# Every entry of changelog.d/ but its README is a fragment.
names=$tmp/names
: > "$names"
if [ -d "$dir" ]; then
    find "$dir" -mindepth 1 -maxdepth 1 ! -name README.md | sed 's|.*/||' | sort > "$names"
fi
if [ ! -s "$names" ]; then
    bad "no fragment in $dir"
fi
while IFS= read -r f; do
    [ -n "$f" ] || continue
    case $f in
    *.md) ;;
    *)
        bad "$f: a fragment is named <zone>-<slug>.<type>.md"
        continue
        ;;
    esac
    stem=${f%.md}
    type=${stem##*.}
    base=${stem%.*}
    case $type in
    security | added | changed | fixed | removed | deprecated) ;;
    *)
        bad "$f: unknown type \"$type\" (security, added, changed, fixed, removed or deprecated)"
        continue
        ;;
    esac
    if [ "$base" = "$stem" ] || ! printf '%s' "$base" | grep -Eq '^[a-z0-9]+(-[a-z0-9]+)+$'; then
        bad "$f: a fragment is named <zone>-<slug>.<type>.md, lowercase, e.g. peer-short-id.fixed.md"
        continue
    fi
    if [ ! -f "$dir/$f" ] || ! grep -q '[^[:space:]]' "$dir/$f"; then
        bad "$f: empty fragment"
    fi
done < "$names"

if [ -s "$errors" ]; then
    cat "$errors" >&2
    echo "changelog-assemble: nothing written" >&2
    exit 1
fi

# The section, in a file of its own until everything has been checked.
section=$tmp/section
{
    echo "## $version -- $title"
    echo
} > "$section"
for type in security added changed fixed removed deprecated; do
    files=$(grep "\\.$type\\.md\$" "$names" || true)
    [ -n "$files" ] || continue
    heading=$(printf '%s' "$type" | cut -c1 | tr '[:lower:]' '[:upper:]')$(printf '%s' "$type" | cut -c2-)
    {
        echo "### $heading"
        echo
    } >> "$section"
    for f in $files; do
        # The bullets of the fragment, without the blank lines around them.
        awk '
            NF { started = 1 }
            started { l[++n] = $0 }
            END {
                while (n > 0 && l[n] !~ /[^ \t]/) n--
                for (i = 1; i <= n; i++) print l[i]
            }
        ' "$dir/$f" >> "$section"
        echo >> "$section"
    done
done

if [ "$dry" -eq 1 ]; then
    cat "$section"
    exit 0
fi

# Above the first section already there; at the end if there is none.
new=$tmp/changelog
awk -v sec="$section" '
    !done && /^## / {
        while ((getline line < sec) > 0) print line
        done = 1
    }
    { print }
    END {
        if (!done) {
            print ""
            while ((getline line < sec) > 0) print line
        }
    }
' "$changelog" > "$new"
cat "$new" > "$changelog"

while IFS= read -r f; do
    [ -n "$f" ] || continue
    if git -C "$root" ls-files --error-unmatch -- "changelog.d/$f" > /dev/null 2>&1; then
        git -C "$root" rm -q -f -- "changelog.d/$f"
    else
        rm -f "$dir/$f"
    fi
done < "$names"
echo "changelog-assemble: $(wc -l < "$names" | tr -d ' ') fragment(s) assembled into $version" >&2
