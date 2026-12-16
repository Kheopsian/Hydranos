#!/usr/bin/env python3
"""third_party/ is the upstream crate plus the patches PROVENANCE.md lists, no more.

`[patch.crates-io]` swaps two crates for copies in third_party/, and a
Cargo.lock entry for a path source carries no checksum: `cargo build --locked`
says nothing about what is in those directories. Both parse untrusted UDP and
end up in the release binary. So, for each crate of third_party/PROVENANCE.md:

  1. The upstream `.crate` is downloaded and must have the sha256 PROVENANCE.md
     pins. Whatever is served under that name is checked, not trusted.
  2. Every file of the vendored directory is compared with the upstream one. A
     file that differs, or does not exist upstream, or is missing, must be
     named in the crate's list of local changes in PROVENANCE.md. Anything else
     is "not ours" and fails.
  3. The files that differ are also pinned by content, in
     third_party/vendored.sha256 (`sha256  <crate>/<path>`): a patched file
     cannot change by one byte without that manifest changing, in the same
     commit. `--update` rewrites it after a deliberate patch.
  4. With `--base <ref>`: a change under third_party/ that does not also change
     PROVENANCE.md fails ("a change to either crate updates this file in the
     same commit").

`target/` directories are build output and are not looked at.

Run it with no arguments from the repository root (it needs the network, for
the `.crate` files). `--self-test` checks the checker on synthetic trees and
touches nothing. `--crate <name>=<file.crate>` reads the archive from a file
instead of the network (the hash is still checked).
"""

import hashlib
import io
import re
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.request
from pathlib import Path

THIRD = Path("third_party")
PROVENANCE = "PROVENANCE.md"
MANIFEST = "vendored.sha256"
SKIP_DIRS = {"target"}


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def parse_provenance(text):
    """{crate: {version, url, sha, files}} from the `## <crate> <version>` sections."""
    crates = {}
    cur = None
    for line in text.splitlines():
        m = re.match(r"^##\s+(\S+)\s+(\d+(?:\.\d+)+\S*)\s*$", line)
        if m:
            cur = crates[m.group(1)] = {"version": m.group(2), "url": None, "sha": None, "files": set()}
            continue
        if cur is None:
            continue
        m = re.match(r"^- Upstream:\s*(\S+)", line)
        if m:
            cur["url"] = m.group(1)
            continue
        m = re.match(r"^- sha256 of the \.crate:\s*`([0-9a-f]{64})`", line)
        if m:
            cur["sha"] = m.group(1)
            continue
        if line.startswith("- `"):
            head = line.split(": ", 1)[0]
            cur["files"].update(re.findall(r"`([^`]+)`", head))
    return crates


def fetch(url):
    last = None
    for attempt in range(4):
        try:
            with urllib.request.urlopen(url, timeout=60) as r:
                return r.read()
        except Exception as e:  # network: retry, then fail loudly
            last = e
            time.sleep(2 * (attempt + 1))
    raise SystemExit(f"cannot download {url}: {last}")


def read_crate(blob, name, version):
    """{relative path: bytes} of an archive, read in memory, never extracted."""
    prefix = f"{name}-{version}/"
    files = {}
    with tarfile.open(fileobj=io.BytesIO(blob), mode="r:gz") as tar:
        for m in tar:
            if not m.isfile():
                continue
            if not m.name.startswith(prefix) or ".." in Path(m.name).parts:
                raise SystemExit(f"{name}: unexpected path in the archive: {m.name}")
            files[m.name[len(prefix):]] = tar.extractfile(m).read()
    return files


def vendored_files(root):
    files = {}
    for p in sorted(root.rglob("*")):
        rel = p.relative_to(root)
        if rel.parts[0] in SKIP_DIRS or not p.is_file():
            continue
        files[rel.as_posix()] = p.read_bytes()
    return files


def check(third, get_blob, base=None, update=False):
    """Returns the list of problems; empty means the tree is what PROVENANCE.md says."""
    problems = []
    crates = parse_provenance((third / PROVENANCE).read_text())
    if not crates:
        return [f"{PROVENANCE}: no crate section found"]
    differing = {}
    for name, c in sorted(crates.items()):
        if not c["url"] or not c["sha"]:
            problems.append(f"{name}: PROVENANCE.md gives no upstream URL or sha256")
            continue
        if not (third / name).is_dir():
            problems.append(f"{name}: listed in PROVENANCE.md, no directory third_party/{name}")
            continue
        blob = get_blob(name, c["url"])
        got = sha256(blob)
        if got != c["sha"]:
            problems.append(f"{name}: the .crate is {got}, PROVENANCE.md pins {c['sha']}")
            continue
        up = read_crate(blob, name, c["version"])
        mine = vendored_files(third / name)
        for rel in sorted(set(up) | set(mine)):
            if up.get(rel) == mine.get(rel):
                continue
            kind = "missing" if rel not in mine else "new" if rel not in up else "changed"
            if rel not in c["files"]:
                problems.append(f"{name}/{rel}: {kind} against upstream and not listed in PROVENANCE.md")
            if rel in mine:
                differing[f"{name}/{rel}"] = sha256(mine[rel])
    for d in sorted(p.name for p in third.iterdir() if p.is_dir() and p.name not in crates):
        problems.append(f"third_party/{d}: a directory PROVENANCE.md does not describe")

    want = "".join(f"{h}  {p}\n" for p, h in sorted(differing.items()))
    manifest = third / MANIFEST
    if update:
        manifest.write_text(want)
    else:
        have = manifest.read_text() if manifest.exists() else None
        if have is None:
            problems.append(f"{MANIFEST} is missing (run with --update after a deliberate patch)")
        elif have != want:
            have_map = dict(l.split("  ", 1)[::-1] for l in have.splitlines() if "  " in l)
            for p, h in sorted(differing.items()):
                if p not in have_map:
                    problems.append(f"{p}: differs from upstream and is not in {MANIFEST}")
                elif have_map[p] != h:
                    problems.append(f"{p}: its content is not the one {MANIFEST} pins")
            for p in sorted(set(have_map) - set(differing)):
                problems.append(f"{p}: in {MANIFEST}, but no longer differs from upstream")
    if base:
        out = subprocess.run(
            ["git", "diff", "--name-only", f"{base}...HEAD", "--", str(third)],
            capture_output=True, text=True, check=True,
        ).stdout.split()
        if out and str(third / PROVENANCE) not in out:
            problems.append(f"third_party/ changed ({', '.join(out)}) without {PROVENANCE}")
    return problems


def make_crate(name, version, files):
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz") as tar:
        for rel, data in files.items():
            ti = tarfile.TarInfo(f"{name}-{version}/{rel}")
            ti.size = len(data)
            tar.addfile(ti, io.BytesIO(data))
    return buf.getvalue()


def self_test():
    up = {"Cargo.toml": b"[package]\n", "src/lib.rs": b"pub fn a() {}\n", "src/dht.rs": b"fn d() {}\n"}
    blob = make_crate("x", "1.0.0", up)
    ok = True

    def build(tmp, patched, listed, crate_sha=None, manifest=True):
        third = Path(tmp) / "third_party"
        (third / "x" / "src").mkdir(parents=True)
        files = dict(up)
        files.update(patched)
        for rel, data in files.items():
            (third / "x" / rel).write_bytes(data)
        (third / PROVENANCE).write_text(
            "## x 1.0.0\n\n- Upstream: https://example.invalid/x-1.0.0.crate\n"
            f"- sha256 of the .crate: `{crate_sha or sha256(blob)}`\n"
            + "".join(f"- `{p}`: patched.\n" for p in listed)
        )
        if manifest:
            check(third, lambda n, u: blob, update=True)
        return third

    def run(label, expect_fail, tamper=None, **kw):
        nonlocal ok
        with tempfile.TemporaryDirectory() as tmp:
            third = build(tmp, kw.pop("patched", {}), kw.pop("listed", []), **kw)
            if tamper:
                tamper(third)
            problems = check(third, lambda n, u: blob)
        failed = bool(problems)
        if failed != expect_fail:
            ok = False
            print(f"self-test FAILED: {label}: {problems or 'no problem raised'}")

    patch = {"src/dht.rs": b"fn d() { evil() }\n"}
    run("untouched upstream", False)
    run("a listed patch with its manifest", False, patched=patch, listed=["src/dht.rs"])
    run("an unlisted patch", True, patched=patch, listed=[])
    run(
        "a listed file changed by one byte after the manifest",
        True,
        patched=patch,
        listed=["src/dht.rs"],
        tamper=lambda t: (t / "x/src/dht.rs").write_bytes(b"fn d() { evil2() }\n"),
    )
    run(
        "an unlisted upstream file changed after the manifest",
        True,
        tamper=lambda t: (t / "x/src/lib.rs").write_bytes(b"pub fn a() { b() }\n"),
    )
    run("a file added", True, tamper=lambda t: (t / "x/src/extra.rs").write_bytes(b"x\n"))
    run("a file removed", True, tamper=lambda t: (t / "x/src/lib.rs").unlink())
    run("no manifest", True, patched=patch, listed=["src/dht.rs"], manifest=False)
    run("an archive that is not the pinned one", True, crate_sha="0" * 64)
    run("a directory nobody describes", True, tamper=lambda t: (t / "y").mkdir())
    run("target/ is not looked at", False, tamper=lambda t: ((t / "x/target").mkdir(), (t / "x/target/o").write_bytes(b"o")))
    if not ok:
        raise SystemExit(1)
    print("self-test ok")


def main(argv):
    if "--self-test" in argv:
        return self_test()
    overrides = {}
    base = None
    it = iter(argv)
    for a in it:
        if a == "--crate":
            k, _, v = next(it).partition("=")
            overrides[k] = Path(v)
        elif a == "--base":
            base = next(it)
    update = "--update" in argv

    def get_blob(name, url):
        return overrides[name].read_bytes() if name in overrides else fetch(url)

    problems = check(THIRD, get_blob, base=base, update=update)
    if problems:
        print("third_party/ is not upstream plus the patches PROVENANCE.md lists:")
        for p in problems:
            print(f"  - {p}")
        raise SystemExit(1)
    print(f"third_party/ ok{' (manifest rewritten)' if update else ''}")


if __name__ == "__main__":
    main(sys.argv[1:])
