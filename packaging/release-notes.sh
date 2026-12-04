#!/bin/sh
# The body of a GitHub release: the platforms line, then that version's section
# of CHANGELOG.md (its title and every subsection, up to the next "## "), not
# the commit log, which is noisy and carries merge commits.
#
#   sh packaging/release-notes.sh <tag> <platforms, comma-separated> [CHANGELOG.md]
#
# Refuses (exit 1) when the changelog has no section for the tag, or an empty
# one: a release whose notes would say nothing must not go out silently.
set -eu

tag=$1
plats=$2
changelog=${3:-$(dirname "$0")/../CHANGELOG.md}

section=$(awk -v tag="$tag" '
    /^## / {
        if (found) exit
        if ($2 == tag && $3 == "--") {
            found = 1
            sub(/^## [^ ]+ -- /, "")
            print
            next
        }
    }
    found { print }
' "$changelog")

if [ -z "$section" ]; then
    echo "release-notes: no section \"## $tag -- ...\" in $changelog" >&2
    exit 1
fi
body=$(printf '%s\n' "$section" | sed 1d | grep -v '^[[:space:]]*$' || true)
if [ -z "$body" ]; then
    echo "release-notes: the section of $tag in $changelog is empty" >&2
    exit 1
fi

echo "Platforms: $(printf '%s' "$plats" | sed 's/,[[:space:]]*/, /g')"
echo
printf '%s\n' "$section"
