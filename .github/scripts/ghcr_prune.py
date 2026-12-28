#!/usr/bin/env python3
"""Prune GHCR versions outside the retention window declared in SECURITY.md.

  python3 ghcr-prune.py            -> plan seul, ne supprime rien
  python3 ghcr-prune.py --apply    -> supprime par lots, verifie entre chaque
  python3 ghcr-prune.py --self-test -> checks the rules below, reads no registry

Pas d action tierce: chaque appel est explicite et verifiable.
"""
import json, os, re, sys, time, urllib.request, urllib.error

# Release candidates kept, counted apart from the releases so that they never
# take one of their places. Same number as KEEP_RC in retention.yml.
KEEP_RC = 3

PLAIN = re.compile(r"v?(\d+)\.(\d+)\.(\d+)")
CANDIDATE = re.compile(r"v(\d+)\.(\d+)\.(\d+)-rc\.(\d+)")
# A tag that follows a branch: `v5` is the newest build of the branch v5, not a
# version five. It is always kept and never counted.
ROLLING = re.compile(r"v\d+")

def key_of(pattern, tag):
    m = pattern.fullmatch(tag)
    return [int(x) for x in m.groups()] if m else None

def vkey(t):
    return key_of(PLAIN, t)

def kept_tags(tags, keep_n, keep_rc=KEEP_RC):
    """The tags whose image stays: the newest releases, the newest candidates,
    `latest`, and the branch images."""
    def newest(pattern, n):
        found = sorted((t for t in tags if pattern.fullmatch(t)), key=lambda t: key_of(pattern, t))
        return set(found[-n:])
    return (newest(PLAIN, keep_n) | newest(CANDIDATE, keep_rc)
            | {t for t in tags if ROLLING.fullmatch(t)} | {"latest"})

def without(keep, only):
    """`keep` minus the tags a manual run names. Never minus `latest`: naming it
    must be refused by the guard, not delete the image everybody pulls."""
    return (keep - set(only)) | {"latest"}

def fate(tags, digest, keep, protected, unreadable):
    """"keep", "child" or "delete", for a registry entry that is not recent."""
    if any(t in keep for t in tags):
        return "keep"
    # Before the tags are looked at: docker.yml pushes each architecture under a
    # tag of its own (`build-amd64-<run>`), so a child is not always untagged.
    if digest in protected:
        return "child"
    # Un index n a pas pu etre lu: ses enfants sont inconnus et pourraient
    # etre dans ce lot. On ne supprime aucun orphelin ce tour-ci.
    if unreadable and (not tags or all(t.startswith("build-") for t in tags)):
        return "child"
    return "delete"

def self_test():
    rel = ["v4.%d.0" % n for n in range(5, 16)]
    rcs = ["v5.0.0-rc.%d" % n for n in (1, 2, 9, 10)]
    base = kept_tags(rel, 10)
    k = kept_tags(rel + rcs + ["v5", "sha-1234567", "latest"], 10)
    cases = [
        ("the 10 newest releases are kept", base == set(rel[1:]) | {"latest"}),
        ("4.15 is newer than 4.9, although it sorts below as text", "v4.15.0" in kept_tags(rel, 5)),
        ("candidates and v5 take no place from a release", set(rel[1:]) <= k and "v4.5.0" not in k),
        ("the 3 newest candidates are kept, 10 above 9", {t for t in k if "-rc." in t} == set(rcs[1:])),
        ("the branch image is kept", "v5" in k),
        ("a commit tag keeps nothing", "sha-1234567" not in k),
        ("a named tag is no longer kept", "v4.15.0" not in without(k, ["v4.15.0"])),
        ("naming latest does not unprotect it", "latest" in without(k, ["latest"])),
        ("a kept tag", fate(["sha-1", "v4.15.0"], "d", k, set(), 0) == "keep"),
        ("an old release", fate(["sha-1", "v4.5.0"], "d", k, set(), 0) == "delete"),
        ("a replaced v5 build", fate(["sha-1"], "d", k, set(), 0) == "delete"),
        ("a tagged child of a kept image", fate(["build-amd64-1"], "d", k, {"d"}, 0) == "child"),
        ("a tagged child of nothing kept", fate(["build-amd64-1"], "d", k, set(), 0) == "delete"),
        ("a tagged child while an index is unreadable", fate(["build-amd64-1"], "d", k, set(), 1) == "child"),
        ("an orphan", fate([], "d", k, set(), 0) == "delete"),
        ("an orphan while an index is unreadable", fate([], "d", k, set(), 1) == "child"),
    ]
    bad = [name for name, held in cases if not held]
    for name in bad:
        print("self-test FAILED: " + name)
    print("self-test: %d/%d cases right" % (len(cases) - len(bad), len(cases)))
    return 1 if bad else 0

if "--self-test" in sys.argv:
    sys.exit(self_test())

OWNER = os.environ.get("OWNER", "Kheopsian")
PKG   = os.environ.get("PKG", "hydranos")
KEEP_N = int(os.environ.get("KEEP") or 10)
# A floor, whoever asks: keeping fewer than the five newest releases is not a
# cleanup any more, it is a deletion of what users pull.
if KEEP_N < 5:
    sys.exit("REFUS: KEEP=%d, au moins 5 releases gardent leurs images" % KEEP_N)
# ⚠ One-off mode. ONLY_TAGS names the versions to remove outright, for images
# that must not exist rather than images that have simply aged out. Retention
# answers "how many do we keep"; this answers "this one is broken". Lowering
# KEEP to reach a bad release would change the policy to do a cleanup, and
# leave it changed.
ONLY_TAGS = [t for t in (os.environ.get("ONLY_TAGS") or "").replace(",", " ").split() if t]
BATCH = 20
# ⚠ Demand it. An absent secret arrives as an EMPTY string, and an empty
# bearer makes every request 401 -- which the inventory loop below read as
# "the last page", leaving zero versions, an empty plan, "garde-fou OK" and
# exit 0. A pruner that cannot tell "nothing to prune" from "I could not read
# the registry" reports success either way, which is how this went unnoticed.
TOKEN = os.environ.get("GHCR_TOKEN") or ""
if not TOKEN.strip():
    sys.exit("REFUS: GHCR_TOKEN est vide ou absent -- impossible de lire le registre")
APPLY = "--apply" in sys.argv
BASE  = "https://api.github.com/users/%s/packages/container/%s" % (OWNER, PKG)

def api(url, method="GET"):
    req = urllib.request.Request(url, method=method)
    req.add_header("Authorization", "Bearer " + TOKEN)
    req.add_header("Accept", "application/vnd.github+json")
    req.add_header("X-GitHub-Api-Version", "2022-11-28")
    for attempt in range(4):
        try:
            r = urllib.request.urlopen(req, timeout=60)
            b = r.read()
            return r.status, (json.loads(b) if b else None)
        except urllib.error.HTTPError as e:
            if e.code < 500 and e.code != 429:
                return e.code, None
            time.sleep(5 * (attempt + 1))
        except Exception:
            time.sleep(5 * (attempt + 1))
    return 0, None

# ---- inventaire ----------------------------------------------------------
versions, page = [], 1
while True:
    st, batch = api("%s/versions?per_page=100&page=%d" % (BASE, page))
    # ⚠ Distinguish the end of the pages from a refusal. Treating 401/404 as
    # "no more pages" is exactly what turned an unreadable registry into an
    # empty, successful plan.
    if st != 200:
        if page == 1:
            sys.exit("REFUS: le registre repond %d sur %s -- droits ou nom de paquet" % (st, BASE))
        break
    if not batch:
        break
    versions += batch
    page += 1
if not versions:
    sys.exit("REFUS: zero version lue alors que le paquet existe -- lecture incomplete")
print("versions dans le registre :", len(versions))

all_tags = {t for v in versions for t in v["metadata"]["container"]["tags"]}
rel_tags = sorted((t for t in all_tags if vkey(t)), key=vkey)
keep = kept_tags(all_tags, KEEP_N)
# ⚠ Subtract the explicit targets HERE, before anything reads `keep`.
# Doing it later -- inside the plan, where it reads naturally -- was too late:
# `protected_digests` below is built from the KEPT indexes, so the children of
# the very tags being removed were resolved as protected, and the guard then
# refused the plan for containing them. The guard was right; the ordering was
# not.
if ONLY_TAGS:
    keep = without(keep, ONLY_TAGS)
print("tags de version : %d | conserves : %s" % (len(rel_tags), sorted(keep)))
if ONLY_TAGS:
    print("mode explicite, retires de la retention : %s" % sorted(ONLY_TAGS))

# filet: les 15 versions les plus recentes sont intouchables quoi qu il arrive
recent = {v["id"] for v in sorted(versions, key=lambda x: x["created_at"], reverse=True)[:15]}

# ---- enfants des index conserves ----------------------------------------
# Un tag ne designe QUE l index. Sur une image multi-architecture les
# manifestes par plateforme et l attestation sont des versions SANS TAG, et la
# version precedente les epargnait toutes en bloc:
#
#     if not tags: spared_untagged += 1; continue
#
# Resultat, la purge retirait l index taggé d une vieille release et laissait
# ses trois ou quatre enfants derriere, orphelins et invisibles. Le nombre de
# tags descendait a KEEP_N pendant que les octets, eux, ne bougeaient pas: le
# registre ne cessait jamais de grossir. C est pour ca qu il y en avait des
# centaines.
#
# Un enfant se supprime avec son parent; un enfant d index CONSERVE ne se
# touche jamais. Il faut donc resoudre les index gardes pour connaitre les
# digests a proteger.
def children_of(ref):
    """Digests des manifestes references par un index, [] si ce n en est pas un."""
    try:
        tok = json.load(urllib.request.urlopen(
            "https://ghcr.io/token?scope=repository:%s/%s:pull&service=ghcr.io"
            % (OWNER.lower(), PKG)))["token"]
        acc = ("application/vnd.oci.image.index.v1+json,"
               "application/vnd.docker.distribution.manifest.list.v2+json,"
               "application/vnd.oci.image.manifest.v1+json")
        req = urllib.request.Request(
            "https://ghcr.io/v2/%s/%s/manifests/%s" % (OWNER.lower(), PKG, ref))
        req.add_header("Authorization", "Bearer " + tok)
        req.add_header("Accept", acc)
        idx = json.loads(urllib.request.urlopen(req, timeout=30).read())
        return [m["digest"] for m in idx.get("manifests", [])]
    except Exception:
        # Illisible: on protege. Ne jamais supprimer sur une absence de reponse.
        return None

protected_digests = set()
unreadable = 0
for v in versions:
    tags = v["metadata"]["container"]["tags"]
    kept_here = v["id"] in recent or any(t in keep for t in tags)
    if not (kept_here and tags):
        continue
    kids = children_of(tags[0])
    if kids is None:
        unreadable += 1
        continue
    protected_digests.update(kids)
print("index conserves resolus : %d digests enfants proteges (%d index illisibles)"
      % (len(protected_digests), unreadable))

doomed, spared_untagged, spared_kept = [], 0, 0

if ONLY_TAGS:
    # Explicit removal. The named indexes go, and their children with them --
    # deleting an index alone leaves per-platform manifests and attestations
    # behind, orphaned and invisible, which is how the registry grew to
    # hundreds of versions before.
    wanted = set(ONLY_TAGS)
    doomed_digests = set()
    for v in versions:
        tags = v["metadata"]["container"]["tags"]
        if not (tags and wanted.intersection(tags)):
            continue
        kids = children_of(tags[0])
        if kids is None:
            sys.exit("REFUS: %s est illisible, ses enfants sont inconnus" % tags[0])
        doomed_digests.update(kids)
        doomed.append((v["id"], tags))
    for v in versions:
        if v["metadata"]["container"]["tags"]:
            continue
        if v["name"] in doomed_digests:
            doomed.append((v["id"], ["<enfant de %s>" % v["name"][:19]]))
    # ⚠ The same guard as the retention path, and it matters more here: a
    # child shared with an index we are KEEPING must never go, or that tag
    # stays resolvable until a client asks for that architecture and gets a
    # 404 no one can explain.
    for vid, tags in doomed:
        dig = next(v["name"] for v in versions if v["id"] == vid)
        assert dig not in protected_digests, (
            "REFUS: %s (%s) est aussi un enfant d un index conserve" % (vid, dig[:19]))
    # ⚠ A tag asked for and not found is a failure, not an empty plan: it means
    # the registry was read wrong, or the name is wrong, and reporting success
    # would claim a removal that never happened.
    found = {t for _, tags in doomed for t in tags if t in wanted}
    missing = wanted - found
    if missing:
        sys.exit("REFUS: ces tags sont introuvables dans le registre: %s" % sorted(missing))
    print("mode explicite: %d versions visees pour %s" % (len(doomed), sorted(wanted)))
    spared_kept = len(versions) - len(doomed)
else:
 for v in versions:
    tags = v["metadata"]["container"]["tags"]
    if v["id"] in recent:
        spared_kept += 1; continue
    what = fate(tags, v["name"], keep, protected_digests, unreadable)
    if what == "keep":
        spared_kept += 1
    elif what == "child":
        spared_untagged += 1
    else:
        doomed.append((v["id"], tags or ["<sans tag: %s>" % v["name"][:19]]))

print("a supprimer : %d | epargnes : %d taggees/recentes + %d enfants"
      % (len(doomed), spared_kept, spared_untagged))

# ---- garde-fou: aucune version protegee ne doit etre dans la liste -------
protected = set(keep) | {"latest"}
for vid, tags in doomed:
    inter = protected.intersection(tags)
    assert not inter, "REFUS: la version %s porte un tag protege %s" % (vid, inter)

# Et aucun enfant d index conserve. Le garde-fou ci-dessus ne regarde que les
# tags: un manifeste de plateforme n en a pas, donc il passait au travers et
# rien n aurait signale la suppression d un enfant encore servi -- le tag reste
# resolvable jusqu a ce qu un client demande CETTE architecture.
by_id = {v["id"]: v for v in versions}
for vid, tags in doomed:
    dig = by_id[vid]["name"]
    assert dig not in protected_digests, (
        "REFUS: la version %s (%s) est un manifeste d un index conserve" % (vid, dig[:19]))
print("garde-fou OK: aucun tag ni enfant protege dans le plan")
print("echantillon :", [t for _, t in doomed[:6]])

if not APPLY:
    print("\n--- PLAN SEUL, rien supprime. Relancer avec --apply. ---")
    sys.exit(0)

# ---- verification que les tags vivants repondent -------------------------
def live_ok():
    tok = json.load(urllib.request.urlopen(
        "https://ghcr.io/token?scope=repository:%s/%s:pull&service=ghcr.io" % (OWNER.lower(), PKG)))["token"]
    acc = ("application/vnd.oci.image.index.v1+json,"
           "application/vnd.docker.distribution.manifest.list.v2+json,"
           "application/vnd.oci.image.manifest.v1+json")
    for tag in sorted(keep):
        req = urllib.request.Request(
            "https://ghcr.io/v2/%s/%s/manifests/%s" % (OWNER.lower(), PKG, tag))
        req.add_header("Authorization", "Bearer " + tok)
        req.add_header("Accept", acc)
        try:
            idx = json.loads(urllib.request.urlopen(req, timeout=30).read())
        except Exception as e:
            return "index %s KO (%s)" % (tag, e)
        for m in idx.get("manifests", []):
            r2 = urllib.request.Request(
                "https://ghcr.io/v2/%s/%s/manifests/%s" % (OWNER.lower(), PKG, m["digest"]))
            r2.add_header("Authorization", "Bearer " + tok)
            r2.add_header("Accept", acc)
            try: urllib.request.urlopen(r2, timeout=30).read(1)
            except Exception: return "sous-manifest de %s KO" % tag
    return None

bad = live_ok()
if bad:
    print("ARRET avant suppression, etat initial deja casse :", bad); sys.exit(1)
print("etat initial verifie: les %d tags vivants repondent\n" % len(keep))

deleted = 0
for i in range(0, len(doomed), BATCH):
    lot = doomed[i:i + BATCH]
    for vid, tags in lot:
        st, _ = api("%s/versions/%d" % (BASE, vid), method="DELETE")
        if st not in (204, 404):
            print("  echec suppression %s (HTTP %s) tags=%s" % (vid, st, tags))
            print("  ARRET. %d supprimees avant l echec." % deleted); sys.exit(1)
        deleted += 1
    bad = live_ok()
    if bad:
        print("  ARRET: un tag vivant a casse apres %d suppressions -> %s" % (deleted, bad)); sys.exit(1)
    print("  %d/%d supprimees, tags vivants OK" % (deleted, len(doomed)), flush=True)

print("\nTermine: %d versions supprimees, les %d tags vivants intacts." % (deleted, len(keep)))
