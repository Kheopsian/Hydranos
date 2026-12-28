#!/bin/sh
# Says what a version tag is, for the workflows that publish it.
#
#   sh packaging/release-channel.sh <tag> [main ref, default origin/main]
#
# Prints two lines, ready for $GITHUB_OUTPUT:
#
#   prerelease=true|false   anything but a plain vX.Y.Z
#   latest=true|false       what `docker pull` and hydranos-update get by default
#
# A tag is the latest when it is a plain vX.Y.Z, its commit is on main, and no
# plain tag on main is higher. A tag points at a commit, not at a branch, so the
# second rule is asked of git: a fix released from an older line must not
# replace the current one. The third keeps a replayed build of an old tag from
# taking the place of a newer release.
#
# Needs the whole history and the tags (fetch-depth: 0). Exits 1, printing
# nothing on stdout, when the tag or main cannot be read.
set -eu

tag=${1:?usage: sh packaging/release-channel.sh <tag> [main ref]}
main=${2:-origin/main}
plain='^v[0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*$'

for ref in "refs/tags/$tag" "$main"; do
    git rev-parse -q --verify "$ref^{commit}" > /dev/null || {
        echo "release-channel: $ref cannot be read" >&2
        exit 1
    }
done

if ! printf '%s\n' "$tag" | grep -q "$plain"; then
    echo "prerelease=true"
    echo "latest=false"
    exit 0
fi

latest=false
if git merge-base --is-ancestor "refs/tags/$tag" "$main"; then
    highest=$(git tag -l 'v*' --merged "$main" | grep "$plain" | sort -V | tail -n 1)
    if [ "$tag" = "$highest" ]; then
        latest=true
    else
        echo "::warning::release-channel: $tag is not the latest: $highest is higher" >&2
    fi
else
    echo "::warning::release-channel: $tag is not the latest: its commit is not on $main" >&2
fi
echo "prerelease=false"
echo "latest=$latest"
