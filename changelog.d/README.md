# changelog.d

One file per change, instead of an entry in `CHANGELOG.md`: two pull requests
never edit the same lines, so they never conflict. CI refuses a pull request
that edits `CHANGELOG.md`.

## The name

    <zone>-<slug>.<type>.md

- `zone`: the domain, lowercase (`peer`, `tracker`, `announce`, `workflows`,
  `ui`, `race`, `store`, `api`, `build`...). Fragments are sorted by name, so a
  zone stays together inside its section.
- `slug`: a few lowercase words, hyphenated, that say what changed.
- `type`: `security`, `added`, `changed`, `fixed`, `removed` or `deprecated`.

## The content

The bullet as it is written in `CHANGELOG.md`, one or several `- ...` lines:

    - A peer whose `-TR` peer id held a multi-byte character in its version
      made the session task panic. Such an id is now treated as following no
      convention.

Example: `changelog.d/peer-multibyte-version-id-panic.fixed.md`.

## At release

`sh packaging/changelog-assemble.sh v<major>.<release>.<patch> "title"` writes
the section at the top of `CHANGELOG.md` (Security, Added, Changed, Fixed,
Removed, Deprecated, each sorted by file name) and deletes the fragments;
`--dry-run` only prints it. This README is not a fragment. Between releases, a
build serves the fragments present as a `## Unreleased` section.
