#!/bin/sh
# Checks packaging/changelog-assemble.sh (the fragments of changelog.d/ become a
# release section) and packaging/changelog-guard.sh (a pull request does not edit
# CHANGELOG.md), on scratch folders.
#
#   sh packaging/test-changelog-assemble.sh
set -eu

here=$(cd "$(dirname "$0")" && pwd)
assemble="$here/changelog-assemble.sh"
guard="$here/changelog-guard.sh"
notes="$here/release-notes.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
fails=0
ok() { echo "ok   $1"; }
ko() { echo "FAIL $1"; fails=$((fails + 1)); }

# A fresh root: a changelog with its rules header and one release, and fragments
# written in an order that is neither the sort order nor the section order.
fresh() {
    r=$tmp/$1
    rm -rf "$r"
    mkdir -p "$r/changelog.d"
    cat > "$r/CHANGELOG.md" <<'EOF'
# Changelog

Rules of the file.

## v2.0.0 -- the old release

### Fixed

- old fix
EOF
    printf '%s\n' '- fix tracker' > "$r/changelog.d/tracker-b.fixed.md"
    printf '%s\n' '- fix peer' > "$r/changelog.d/peer-a.fixed.md"
    printf '%s\n' '- add ui' > "$r/changelog.d/ui-x.added.md"
    printf '%s\n' '- change race' > "$r/changelog.d/race-y.changed.md"
    printf '%s\n' '- sec api' '' '- sec api two' '' > "$r/changelog.d/api-z.security.md"
    printf '%s\n' '- drop old thing' > "$r/changelog.d/build-w.removed.md"
    printf '%s\n' '- about to go' > "$r/changelog.d/api-v.deprecated.md"
    printf '%s\n' 'Not a fragment.' > "$r/changelog.d/README.md"
    echo "$r"
}
count() { find "$1/changelog.d" -mindepth 1 2>/dev/null | wc -l | tr -d ' '; }
run() { HYDRANOS_ROOT=$1 sh "$assemble" "$2" "$3" 2>&1; }

# --- the section, its order, its sort -------------------------------------
r=$(fresh a)
before=$(cat "$r/CHANGELOG.md")
out=$(HYDRANOS_ROOT=$r sh "$assemble" --dry-run v2.1.0 "a title" 2>&1) || ko "dry-run refused: $out"
if [ "$(cat "$r/CHANGELOG.md")" = "$before" ] && [ "$(count "$r")" = 8 ]; then
    ok "--dry-run writes and deletes nothing"
else ko "--dry-run changed something"; fi
heads=$(printf '%s\n' "$out" | grep -E '^(## |### )' | tr '\n' '|')
want='## v2.1.0 -- a title|### Security|### Added|### Changed|### Fixed|### Removed|### Deprecated|'
if [ "$heads" = "$want" ]; then ok "subsections in the order Security, Added, Changed, Fixed, Removed, Deprecated"
else ko "order: $heads"; fi
fixed=$(printf '%s\n' "$out" | sed -n '/^### Fixed/,/^### Removed/p' | grep '^- ' | tr '\n' '|')
if [ "$fixed" = "- fix peer|- fix tracker|" ]; then ok "fragments of a type sorted by file name (peer before tracker)"
else ko "sort: $fixed"; fi
if printf '%s\n' "$out" | sed -n '/^### Security/,/^### Added/p' | grep -q '^- sec api two'; then
    ok "a fragment of two bullets is kept whole"
else ko "two-bullet fragment lost"; fi
if printf '%s\n' "$out" | grep -q 'Not a fragment'; then ko "README.md taken for a fragment"; else ok "README.md is not a fragment"; fi
blank=$(printf '%s\n' "$out" | sed -n '/^### Fixed/,/^### Removed/p' | sed -n '2,5p' | tr '\n' '|')
if [ "$blank" = "|- fix peer||- fix tracker|" ]; then ok "one blank line between bullets"; else ko "blanks: $blank"; fi

# --- the real run ----------------------------------------------------------
if run "$r" v2.1.0 "a title" >/dev/null; then ok "assembly succeeds"; else ko "assembly refused"; fi
if [ "$(count "$r")" = 1 ] && [ -f "$r/changelog.d/README.md" ]; then ok "fragments deleted, README kept"
else ko "left: $(find "$r/changelog.d" -mindepth 1 | tr '\n' ' ')"; fi
top=$(grep -n '^## ' "$r/CHANGELOG.md" | head -2 | tr '\n' '|')
if [ "$top" = "5:## v2.1.0 -- a title|38:## v2.0.0 -- the old release|" ] || \
   [ "$(grep '^## ' "$r/CHANGELOG.md" | tr '\n' '|')" = "## v2.1.0 -- a title|## v2.0.0 -- the old release|" ]; then
    ok "section sits above the first release, after the header"
else ko "placement: $top"; fi
if sed -n 1,4p "$r/CHANGELOG.md" | grep -q 'Rules of the file'; then ok "header kept"; else ko "header lost"; fi
rn=$(sh "$notes" v2.1.0 linux "$r/CHANGELOG.md") || { ko "release-notes refuses the section"; rn=; }
if printf '%s\n' "$rn" | grep -qx 'a title' && printf '%s\n' "$rn" | grep -qx -- '- fix peer' \
   && ! printf '%s\n' "$rn" | grep -q 'old fix'; then
    ok "release-notes.sh reads the section, and only it"
else ko "release notes: $rn"; fi
if sh "$notes" v2.0.0 linux "$r/CHANGELOG.md" | grep -qx -- '- old fix'; then ok "the previous release still reads"; else ko "old release unreadable"; fi
if out=$(run "$r" v2.2.0 "again"); then ko "second assembly with no fragment accepted"
elif printf '%s' "$out" | grep -q 'no fragment'; then ok "no fragment: refused"; else ko "no-fragment message: $out"; fi

# --- refusals write nothing ------------------------------------------------
refuse() { # name, root, version, title, expected text
    s=$(cat "$2/CHANGELOG.md"); n=$(count "$2")
    if out=$(run "$2" "$3" "$4"); then ko "$1: accepted"; return; fi
    if ! printf '%s' "$out" | grep -q -- "$5"; then ko "$1: message was: $out"; return; fi
    if [ "$(cat "$2/CHANGELOG.md")" = "$s" ] && [ "$(count "$2")" = "$n" ]; then
        ok "$1: refused, nothing written"
    else ko "$1: refused but changed files"; fi
}
r=$(fresh b); printf '%s\n' '- x' > "$r/changelog.d/peer-q.bogus.md"
refuse "unknown type" "$r" v2.1.0 t 'unknown type "bogus"'
r=$(fresh c); printf '%s\n' '- x' > "$r/changelog.d/nozone.fixed.md"
refuse "no zone in the name" "$r" v2.1.0 t 'nozone.fixed.md'
r=$(fresh c2); printf '%s\n' '- x' > "$r/changelog.d/Peer-q.fixed.md"
refuse "uppercase name" "$r" v2.1.0 t 'Peer-q.fixed.md'
r=$(fresh c3); printf '%s\n' '- x' > "$r/changelog.d/notes.txt"
refuse "not a .md file" "$r" v2.1.0 t 'notes.txt'
r=$(fresh d); : > "$r/changelog.d/peer-e.fixed.md"
refuse "empty fragment" "$r" v2.1.0 t 'empty fragment'
r=$(fresh e)
refuse "version already there" "$r" v2.0.0 t 'already has a section for v2.0.0'
r=$(fresh f)
refuse "empty title" "$r" v2.1.0 '  ' 'title is empty'
r=$(fresh g)
refuse "bad version" "$r" 2.1 t 'not a version'
r=$(fresh h); printf '\n## Unreleased -- next\n\n### Fixed\n\n- y\n' >> "$r/CHANGELOG.md"
refuse "Unreleased section left" "$r" v2.1.0 t 'convert its entries to fragments'
r=$(fresh i); rm "$r"/changelog.d/*.*.md
refuse "no fragment" "$r" v2.1.0 t 'no fragment'
r=$(fresh j); rm -rf "$r/changelog.d"
refuse "no changelog.d at all" "$r" v2.1.0 t 'no fragment'
# the version 2.0 must not be taken for 2.0.0's prefix: v2.0.1 is free
r=$(fresh k)
if run "$r" v2.0.1 t >/dev/null; then ok "v2.0.1 is not blocked by v2.0.0"; else ko "v2.0.1 refused"; fi

r=$(fresh l)
if run "$r" v2.1.0-rc.1 "a candidate" >/dev/null && sh "$notes" v2.1.0-rc.1 linux "$r/CHANGELOG.md" | grep -qx -- '- fix peer'; then
    ok "a release candidate gets a section, and its notes"
else ko "v2.1.0-rc.1 refused"; fi
printf '%s\n' '- after the candidate' > "$r/changelog.d/peer-r.fixed.md"
if run "$r" v2.1.0 "the release" >/dev/null; then ok "v2.1.0 is not blocked by its candidate"; else ko "v2.1.0 refused"; fi
r=$(fresh m)
refuse "a candidate without a number" "$r" v2.1.0-rc t 'not a version'
r=$(fresh n)
refuse "another suffix" "$r" v2.1.0-beta.1 t 'not a version'

# --- inside git, the fragments leave with git rm ---------------------------
if command -v git >/dev/null 2>&1; then
    r=$(fresh g1)
    git -C "$r" init -q
    git -C "$r" add -A
    git -C "$r" -c user.name=t -c user.email=t@example.invalid commit -q -m init
    if run "$r" v2.1.0 t >/dev/null && ! git -C "$r" status --porcelain -- changelog.d | grep -qv '^D ' \
       && git -C "$r" status --porcelain -- changelog.d | grep -q '^D '; then
        ok "in a git repository the fragments are staged as deleted"
    else ko "git rm: $(git -C "$r" status --porcelain)"; fi

    # --- the pull request guard ---------------------------------------------
    g=$tmp/guard
    mkdir -p "$g/changelog.d" "$g/typhon-engine/src/hydra"
    git -C "$g" init -q -b main
    printf '# C\n\n## v1.0.0 -- one\n' > "$g/CHANGELOG.md"
    printf 'readme\n' > "$g/changelog.d/README.md"
    printf -- '- a\n' > "$g/changelog.d/peer-a.fixed.md"
    printf 'pub const HYDRANOS_VERSION: &str = "1.0.0";\n' > "$g/typhon-engine/src/hydra/api.rs"
    echo code > "$g/code.txt"
    git -C "$g" add -A
    gi() { git -C "$g" -c user.name=t -c user.email=t@example.invalid "$@"; }
    gi commit -q -m base
    gi tag base
    gcheck() { (cd "$g" && sh "$guard" base HEAD) > "$tmp/guard.out" 2>&1; }
    expect() { # name, want (0/1)
        if gcheck; then got=0; else got=1; fi
        if [ "$got" = "$2" ]; then ok "guard: $1"; else ko "guard: $1 (exit $got) $(cat "$tmp/guard.out")"; fi
    }
    gi checkout -q -b pr1
    echo more >> "$g/code.txt"
    printf -- '- b\n' > "$g/changelog.d/peer-b.fixed.md"
    gi add -A; gi commit -q -m "a change with a fragment"
    expect "a fragment and code, no CHANGELOG.md: passes" 0
    gi checkout -q main; gi checkout -q -b pr2
    printf '\n- sneaky\n' >> "$g/CHANGELOG.md"
    gi add -A; gi commit -q -m "edit the changelog"
    expect "an edit of CHANGELOG.md alone: fails" 1
    if grep -q 'changelog.d' "$tmp/guard.out"; then ok "guard: the message points to changelog.d"; else ko "guard message: $(cat "$tmp/guard.out")"; fi
    git -C "$g" rm -q changelog.d/peer-a.fixed.md
    gi commit -q -m "fragments removed, no version"
    expect "fragments deleted but no version change: fails" 1
    sed -i 's/1.0.0/1.1.0/' "$g/typhon-engine/src/hydra/api.rs"
    gi add -A; gi commit -q -m "release"
    expect "CHANGELOG.md, deleted fragments and HYDRANOS_VERSION: passes (release)" 0
    gi checkout -q main; gi checkout -q -b pr3
    sed -i 's/1.0.0/1.1.0/' "$g/typhon-engine/src/hydra/api.rs"
    printf '\n- sneaky\n' >> "$g/CHANGELOG.md"
    gi add -A; gi commit -q -m "version and changelog, no fragment"
    expect "CHANGELOG.md and a version bump without deleted fragments: fails" 1
    # a main that moved on since the branch started does not count against it
    gi checkout -q main; gi checkout -q -b pr4
    echo y >> "$g/code.txt"; gi add -A; gi commit -q -m "pr4 code"
    gi checkout -q main
    printf '\n- from main\n' >> "$g/CHANGELOG.md"
    gi add -A; gi commit -q -m "main edits the changelog after pr4 branched"
    gi tag -f base >/dev/null
    gi checkout -q pr4
    expect "a changelog edit that came in with main, not with the PR: passes" 0
else
    echo "skip git cases: git is not installed"
fi

if [ "$fails" -ne 0 ]; then echo "$fails failure(s)"; exit 1; fi
echo "all passed"
