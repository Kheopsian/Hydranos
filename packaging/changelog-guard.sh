#!/bin/sh
# For a pull request: CHANGELOG.md is not where a change is written.
#
#   sh packaging/changelog-guard.sh <base> [head]
#
# A change goes in its own file under changelog.d/ (see changelog.d/README.md);
# editing CHANGELOG.md in a pull request is what made every open pull request
# conflict with the next one merged. The only diff allowed to touch CHANGELOG.md
# is the one that cuts a release: it deletes fragments (they are assembled into
# the file) and changes HYDRANOS_VERSION in the same diff.
#
# <base> and [head] (default HEAD) are compared the way a pull request is, from
# their merge base. Exit 1 when CHANGELOG.md changed without both.
set -eu

base=${1:?usage: sh packaging/changelog-guard.sh <base> [head]}
head=${2:-HEAD}
version_file=typhon-engine/src/hydra/api.rs

changed=$(git diff --name-only "$base...$head" -- CHANGELOG.md)
if [ -z "$changed" ]; then
    echo "changelog-guard: CHANGELOG.md is untouched"
    exit 0
fi

removed=$(git diff --name-status "$base...$head" -- changelog.d |
    awk '$1 == "D" && $2 != "changelog.d/README.md"' | wc -l | tr -d ' ')
bumped=$(git diff -U0 "$base...$head" -- "$version_file" |
    grep -c '^[-+].*HYDRANOS_VERSION' || true)

if [ "$removed" -gt 0 ] && [ "$bumped" -gt 0 ]; then
    echo "changelog-guard: CHANGELOG.md changes with $removed fragment(s) assembled and a new HYDRANOS_VERSION: a release"
    exit 0
fi

cat >&2 <<EOF
changelog-guard: this pull request edits CHANGELOG.md.

Write your entry as a fragment instead: a file changelog.d/<zone>-<slug>.<type>.md
holding the bullet, with <type> one of security, added, changed, fixed, removed,
deprecated (see changelog.d/README.md). Two pull requests that edit the same
lines of CHANGELOG.md conflict; two fragments never do. The fragments become the
section of the release when it is cut.

CHANGELOG.md may change in a diff only when it also deletes fragments of
changelog.d/ and changes HYDRANOS_VERSION (the commit of a release). Here:
fragments deleted: $removed, HYDRANOS_VERSION lines changed: $bumped.
EOF
exit 1
