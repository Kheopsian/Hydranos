#!/usr/bin/env python3
"""Everything the build pulls in from outside is named by content, not by label.

A tag like `actions/checkout@v4`, `rust:1-bookworm` or `rust:alpine` is a
pointer its owner can move. Whatever it points at on the day of a release runs
with that workflow's token and ends up in the binaries and the image. So:

  1. Every action a workflow `uses:` is pinned to a full commit SHA. The tag it
     stood for stays in a comment beside it, for the reader and for Dependabot.
  2. Every image the build runs -- a Dockerfile `FROM`, a `docker run` in a
     workflow -- carries an `@sha256:` digest.
  3. Every `cargo build`, `cargo check` and `cargo test` the CI, the release
     and the Dockerfile run is `--locked`: the Cargo.lock in the repository is
     the one that gets built, never one rewritten on the way.
  4. Every tool a workflow installs from a registry (`cargo install`,
     `choco install`) names its version: "the latest on the day" is a label too.
  5. A job that holds a write token (`contents`, `packages`, `attestations`,
     `id-token`: write, its own or inherited from the workflow) runs nothing
     that compiles or installs: no cargo, docker run/build, package manager,
     build action. The token is spent in a publishing job that downloads what
     the build jobs, read-only, uploaded.

The pins are kept fresh by .github/dependabot.yml, which proposes new SHAs and
digests as pull requests; this check only ever says no.

Run it with no arguments from the repository root. `--self-test` checks the
checker against known-good and known-bad inputs and touches nothing.
"""

import re
import shlex
import sys
from pathlib import Path

WORKFLOWS = Path(".github/workflows")
DOCKERFILE = Path("Dockerfile")

USES = re.compile(r"^\s*(?:-\s*)?uses:\s*([^\s#]+)")
PINNED_ACTION = re.compile(r"^[\w.-]+/[\w.-]+(?:/[\w./-]+)?@[0-9a-f]{40}$")
FROM = re.compile(r"^\s*FROM\s+(?:--platform=\S+\s+)?(\S+)", re.IGNORECASE)
DIGEST = re.compile(r"@sha256:[0-9a-f]{64}$")
CARGO = re.compile(r"\bcargo\s+(build|check|test)\b")
# The image of a `docker run`: the first word after the options. Options
# with a value are listed so their value is not taken for the image.
RUN_OPTS_WITH_VALUE = {"-v", "--volume", "-w", "--workdir", "-e", "--env", "--name",
                       "--network", "--entrypoint", "-u", "--user", "--platform", "-p"}


INSTALL = re.compile(r"\b(cargo\s+install|choco\s+install)\b")
# What a write-token job may not run: anything that compiles, or that fetches
# and runs a dependency's code.
BUILDS = re.compile(
    r"\b(cargo|rustc|rustup|docker\s+(?:run|build|buildx\s+build)|npm|npx|pip3?|make|cmake|"
    r"choco|apk|apt-get|go\s+(?:build|install|run)|pnpm|yarn|bunx?)\b")
BUILD_ACTIONS = ("docker/build-push-action@", "dtolnay/rust-toolchain@", "Swatinem/rust-cache@",
                 "actions/cache@", "actions/cache/restore@", "actions/cache/save@")
WRITE = re.compile(r"^\s*([\w-]+):\s*write\s*$")


def check_uses(line: str) -> str | None:
    m = USES.match(line)
    if not m:
        return None
    ref = m.group(1)
    if ref.startswith("./") or ref.startswith("docker://"):
        return None if not ref.startswith("docker://") or DIGEST.search(ref) else f"{ref}: no @sha256 digest"
    return None if PINNED_ACTION.match(ref) else f"{ref}: not pinned to a commit SHA"


def check_from(line: str, stages: set[str]) -> str | None:
    m = FROM.match(line)
    if not m:
        return None
    image = m.group(1)
    if image in stages:
        return None
    return None if DIGEST.search(image) else f"FROM {image}: no @sha256 digest"


def split_words(line: str) -> list[str]:
    """Shell words, quotes honoured. The line may end inside a quote that the
    next lines close (`sh -c '...`): closing it here is enough to find the
    image, which comes before."""
    for tail in ("", "'", '"'):
        try:
            return shlex.split(line + tail)
        except ValueError:
            continue
    return line.split()


def docker_run_images(script: str) -> list[str]:
    """The images `docker run` starts in a shell snippet (continuations joined)."""
    joined = re.sub(r"\\\n\s*", " ", script)
    images = []
    for m in re.finditer(r"\bdocker\s+run\b([^\n]*)", joined):
        words = split_words(m.group(1))
        i = 0
        while i < len(words):
            w = words[i]
            if w in RUN_OPTS_WITH_VALUE:
                i += 2
                continue
            if w.startswith("-"):
                i += 1
                continue
            images.append(w)
            break
    return images


def check_run_image(image: str) -> str | None:
    # A variable is an image this workflow built itself (docker.yml checks
    # the one it just pushed), not one pulled by name.
    if image.startswith(("$", '"$')):
        return None
    return None if DIGEST.search(image) else f"docker run {image}: no @sha256 digest"


def check_cargo(line: str) -> str | None:
    if line.lstrip().startswith("#"):
        return None
    m = CARGO.search(line)
    if not m:
        return None
    return None if "--locked" in line else f"cargo {m.group(1)} without --locked"


def check_install(line: str) -> str | None:
    if line.lstrip().startswith("#"):
        return None
    m = INSTALL.search(line)
    if not m:
        return None
    return None if re.search(r"--version\b|\s-v\s", line) else f"{m.group(1)} without --version"


def indent_of(line: str) -> int:
    return len(line) - len(line.lstrip())


def blocks(lines: list[str], start: int, indent: int) -> list[tuple[str, int, int]]:
    """The direct children (name, first line, end) of the mapping at `indent`
    that starts at `start`: just enough YAML for a workflow's `jobs:`."""
    out = []
    for i in range(start, len(lines)):
        line = lines[i]
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        ind = indent_of(line)
        if ind < indent:
            break
        m = re.match(r"\s*([\w.-]+):", line) if ind == indent else None
        if m:
            if out:
                out[-1] = (out[-1][0], out[-1][1], i)
            out.append((m.group(1), i, len(lines)))
    return out


def write_scopes(lines: list[str]) -> list[str]:
    """The write scopes a block of lines grants through a `permissions:` key."""
    scopes = []
    for i, line in enumerate(lines):
        if re.match(r"\s*permissions:\s*write-all\s*$", line):
            scopes.append("write-all")
        elif re.match(r"\s*permissions:\s*$", line):
            base = indent_of(line)
            for nxt in lines[i + 1:]:
                if not nxt.strip() or nxt.lstrip().startswith("#"):
                    continue
                if indent_of(nxt) <= base:
                    break
                m = WRITE.match(nxt)
                if m:
                    scopes.append(m.group(1))
    return scopes


def scan_write_jobs(text: str) -> list[str]:
    """Rule 5: no build or install in a job that holds a write token."""
    lines = text.splitlines()
    jobs_at = next((i for i, l in enumerate(lines) if re.match(r"^jobs:\s*$", l)), None)
    if jobs_at is None:
        return []
    top = write_scopes(lines[:jobs_at])
    problems = []
    for name, a, b in blocks(lines, jobs_at + 1, 2):
        body = lines[a:b]
        own = any(re.match(r"\s*permissions:", l) and indent_of(l) == 4 for l in body)
        scopes = write_scopes(body) if own else top
        if not scopes:
            continue
        who = f"job {name} holds {'/'.join(scopes)}: write and"
        for n, line in enumerate(body, a + 1):
            code = line.split(" #")[0]
            if code.lstrip().startswith("#"):
                continue
            m = USES.match(code)
            if m:
                if m.group(1).startswith(BUILD_ACTIONS):
                    problems.append(f"{n}: {who} uses {m.group(1).split('@')[0]}")
                continue
            b2 = BUILDS.search(code)
            if b2 and not re.match(r"\s*(name|description|if):", code):
                problems.append(f"{n}: {who} runs {b2.group(1)}")
    return problems


def scan_workflow(text: str) -> list[str]:
    problems = []
    for n, line in enumerate(text.splitlines(), 1):
        for p in (check_uses(line), check_cargo(line), check_install(line)):
            if p:
                problems.append(f"{n}: {p}")
    problems += scan_write_jobs(text)
    for image in docker_run_images(text):
        p = check_run_image(image)
        if p:
            problems.append(p)
    return problems


def scan_dockerfile(text: str) -> list[str]:
    stages = set(re.findall(r"^\s*FROM\s+\S+\s+AS\s+(\S+)", text, re.IGNORECASE | re.MULTILINE))
    problems = []
    joined = re.sub(r"\\\n", " ", text)
    for n, line in enumerate(text.splitlines(), 1):
        p = check_from(line, stages)
        if p:
            problems.append(f"{n}: {p}")
    for line in joined.splitlines():
        p = check_cargo(line)
        if p:
            problems.append(p)
    return problems


_HEAD = "permissions:\n  contents: read\njobs:\n"
WRITE_BUILD = _HEAD + "  pub:\n    permissions:\n      contents: write\n    steps:\n      - run: cargo build --locked\n"
WRITE_INHERITED = "permissions:\n  packages: write\njobs:\n  pub:\n    steps:\n      - run: npm ci\n"
WRITE_BUN = _HEAD + "  pub:\n    permissions:\n      contents: write\n    steps:\n      - run: bun install\n"
WRITE_ACTION = _HEAD + "  pub:\n    permissions:\n      packages: write\n    steps:\n      - uses: docker/build-push-action@" + "0" * 40 + "\n"
WRITE_PUBLISH = _HEAD + ("  build:\n    steps:\n      - run: cargo build --locked\n"
                        "  pub:\n    permissions:\n      contents: write\n    steps:\n      - run: gh release create v1\n")
READ_BUILD = _HEAD + "  build:\n    steps:\n      - run: cargo build --locked\n"


def self_test() -> int:
    sha = "0" * 40
    dig = "@sha256:" + "a" * 64
    cases = [
        ("uses tag", scan_workflow("      - uses: actions/checkout@v4\n"), True),
        ("uses branch", scan_workflow("      - uses: dtolnay/rust-toolchain@stable\n"), True),
        ("uses short sha", scan_workflow("      - uses: actions/checkout@11d5960\n"), True),
        ("uses sha", scan_workflow(f"      - uses: actions/checkout@{sha} # v4\n"), False),
        ("uses sub-path sha", scan_workflow(f"      uses: github/codeql-action/init@{sha}\n"), False),
        ("uses local", scan_workflow("      - uses: ./.github/actions/x\n"), False),
        ("cargo unlocked", scan_workflow("        run: cargo test\n"), True),
        ("cargo locked", scan_workflow("        run: cargo test --locked\n"), False),
        ("cargo in comment", scan_workflow("      # cargo build is slow\n"), False),
        ("docker run tag", scan_workflow("          docker run --rm \\\n            -v a:/b -w /c \\\n            rust:alpine sh -c 'x'\n"), True),
        ("docker run quoted env", scan_workflow("          docker run --rm -e R=\"--cfg x\" rust:alpine sh -c '\n"), True),
        ("docker run digest", scan_workflow(f"          docker run --rm -v a:/b rust:alpine{dig} sh\n"), False),
        ("docker run own image", scan_workflow('          OUT="$(docker run --rm "$REF" --version)"\n'), False),
        ("cargo install latest", scan_workflow("        run: cargo install cargo-fuzz --locked\n"), True),
        ("cargo install pinned", scan_workflow("        run: cargo install cargo-fuzz --version 0.1.0 --locked\n"), False),
        ("choco latest", scan_workflow("          choco install nasm -y\n"), True),
        ("choco pinned", scan_workflow("          choco install nasm --version 2.16.3 -y\n"), False),
        ("write job builds", scan_workflow(WRITE_BUILD), True),
        ("write job bun", scan_workflow(WRITE_BUN), True),
        ("write job inherited", scan_workflow(WRITE_INHERITED), True),
        ("write job action build", scan_workflow(WRITE_ACTION), True),
        ("write job only publishes", scan_workflow(WRITE_PUBLISH), False),
        ("read job builds", scan_workflow(READ_BUILD), False),
        ("FROM tag", scan_dockerfile("FROM rust:1-bookworm AS b\n"), True),
        ("FROM digest", scan_dockerfile(f"FROM rust:1-bookworm{dig} AS b\nFROM b\n"), False),
        ("Dockerfile cargo continued", scan_dockerfile("RUN --mount=x \\\n    cargo build --release \\\n    --bin h\n"), True),
        ("Dockerfile cargo locked", scan_dockerfile("RUN --mount=x \\\n    cargo build --release --locked \\\n    --bin h\n"), False),
    ]
    bad = [name for name, problems, want in cases if bool(problems) != want]
    for name in bad:
        print(f"self-test FAILED: {name}")
    print(f"self-test: {len(cases) - len(bad)}/{len(cases)} cases right")
    return 1 if bad else 0


def main() -> int:
    if "--self-test" in sys.argv:
        return self_test()
    problems = []
    for wf in sorted(WORKFLOWS.glob("*.yml")):
        problems += [f"{wf}:{p}" for p in scan_workflow(wf.read_text())]
    problems += [f"{DOCKERFILE}:{p}" for p in scan_dockerfile(DOCKERFILE.read_text())]
    for p in problems:
        print(p)
    if problems:
        print(f"{len(problems)} unpinned input(s)")
        return 1
    print("every action, image, tool and cargo build is pinned, and no write token builds")
    return 0


if __name__ == "__main__":
    sys.exit(main())
