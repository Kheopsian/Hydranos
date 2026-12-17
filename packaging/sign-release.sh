#!/bin/sh
# Sign one release archive with minisign, for hydranos-update and install.sh.
#
#   MINISIGN_KEY=<secret key file's text> [MINISIGN_PASSWORD=...] \
#     sh packaging/sign-release.sh <tag> <archive>
#
# Writes <archive>.minisig. The signature is the LEGACY kind (-l, not
# pre-hashed) and its trusted comment is "hydranos <tag> <archive name>": the
# verifiers require exactly that, so an older genuine archive cannot be served
# as a newer release. With no MINISIGN_KEY nothing is signed and nothing fails:
# signing is off until the key is created.
set -eu
tag=${1:?usage: sign-release.sh <tag> <archive>}
file=${2:?usage: sign-release.sh <tag> <archive>}
if [ -z "${MINISIGN_KEY:-}" ]; then
    echo "sign-release: no MINISIGN_KEY, $file is not signed"
    exit 0
fi
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
(umask 077; printf '%s\n' "$MINISIGN_KEY" > "$dir/key")
printf '%s\n' "${MINISIGN_PASSWORD:-}" |
    minisign -S -l -s "$dir/key" -m "$file" -x "$file.minisig" -t "hydranos $tag $(basename "$file")"
echo "sign-release: wrote $file.minisig"
