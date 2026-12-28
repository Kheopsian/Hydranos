# Working on v5

How v5 is built while v4 keeps releasing. What we build and why is in
[PLAN.md](PLAN.md); what is done is in [TRACKER.md](TRACKER.md).

## Where does my change go?

| Change | Branch | Also |
|---|---|---|
| Bug or security fix that v4 users need | `main` | Reaches `v5` at the next sync |
| New v4 feature | `main` | If it touches `web/`, it needs a row in the tracker |
| New UI | `v5`, in `web-v5/` | Update its tracker row in the same PR |
| Daemon change only v5 needs | `v5` | Keep existing routes working for v4 nodes and qBittorrent clients |
| CI or release change for both | `main` | v5 receives it at the next sync |

Do not edit `web/` on `v5`: those files belong to v4.

## A v5 pull request

1. Branch from `upstream/v5`, on the fork.
2. One screen or one building block per PR.
3. Open it against **`v5`**. GitHub proposes `main` by default, so check the base.
4. Title in the usual form, for example `feat(ui): add the Hoard table`.
5. Update the rows it covers in the tracker, with the PR number.
6. Once approved, **squash and merge**.

Before asking for review:

- [ ] Looks right at 1280, 1440, 1920, 2560 and 390 wide
- [ ] Works in both themes (Abyss and Daylight)
- [ ] Works with the keyboard alone, and icon buttons have a label
- [ ] Every text can be translated
- [ ] Loading, empty and error states exist
- [ ] Nothing real in screenshots: no address, passkey or private tracker name

## Syncing `main` into `v5`

Weekly, and after every v4 release.

1. Branch from `upstream/v5`, then `git merge upstream/main`.
2. List the v4 UI changes that arrive:

   ```sh
   git log --oneline <last synced commit>..upstream/main -- web/
   ```

3. Add each one to "v4 UI changes to port" in the tracker, and write the new
   synced commit in the sync log.
4. Open the PR against `v5`, titled `chore(v5): sync main up to <version>`.
5. Merge it with **"Create a merge commit"**. Never squash a sync: Git would
   forget what was merged, and the same conflicts would return every week.

## Who can merge

| Branch | Rule today |
|---|---|
| `main` | One approval from the code owner, then anyone with write access can merge, by squash only |
| `v5` | **Admins only, even when the PR is approved** |

`v5` falls under the ruleset "other branches: admins, deploy key and Dependabot
only". It restricts updates, and merging a PR is an update.

To fix it, a repository admin:

1. excludes `v5` from that ruleset;
2. adds a ruleset for `v5`: no deletion, no force push, a pull request with one
   approval, and both **squash** and **merge commit** allowed (syncs need the
   second).

After that, an approved PR into `v5` can be merged by anyone with write access.

## Releases

| Tag | Made from | Becomes "latest"? |
|---|---|---|
| `v4.16.0` | `main`, until 5.0 | Yes |
| `v5.0.0-rc.1` | `v5` | No |
| `v5.0.0` | `main`, after `v5` is merged | Yes |
| `v4.20.1` | `v4`, after 5.0, security fixes only | No |

The `:v5` Docker image is separate: it follows every merge into `v5` and needs no
tag.

**This is the target, not what happens today.** Do not tag a release candidate
before the release fixes in the tracker are done. The reasons are in PLAN.md, section 7.

Only admins and the deploy key can create `v*` tags.
