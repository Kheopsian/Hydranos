# Hydranos v5 UI: plan

Status: draft, 28 December 2026. The v5 redesign was discussed with Kheopsian and
the stack is chosen. Merge rights on `v5` are still open.

How to work on it: [PROCESS.md](PROCESS.md). What is done: [TRACKER.md](TRACKER.md).

Design: OpenPencil document "Hydranos Redesign", page "All" (full version on the
left, simple version on the right). The page "Simple version, hoard only" is
older and is not the reference.

## In short

- v4 stays on `main` and keeps releasing. v5 lives on the upstream `v5` branch.
- The new UI goes in a **new folder**, `web-v5/`. The v4 files in `web/` are not
  edited on `v5`, so merging `main` into `v5` stays almost free of conflicts.
- `v5` is its own line: it can change the daemon as well as the UI. Fixes made on
  `main` come in through regular merges.
- The old UI is deleted from `v5` only at the end, once the new one covers it.

Why a separate folder: in the last 30 days `web/static/app.js` alone had 64
commits and about 2,000 added lines. Rewriting it in place on a long-lived
branch would conflict every week. The folder is temporary: at 5.0 the old `web/`
is deleted and `web-v5/` is renamed to `web/`.

## 1. Decisions

| # | Decision | State |
|---|---|---|
| 1 | Frontend stack | **Decided**: TypeScript, Preact and Vite (section 3) |
| 2 | Who can merge into `v5` | Open: Kheopsian has to change the ruleset |
| 3 | Themes | **Decided**: Abyss (dark blue) and Daylight (light). Slate, Ember and Kelp go; their users get Abyss |
| 4 | Languages | **Decided**: keep all 7. One file per language, short keys, and a library for plurals, numbers and variables. Library proposed in section 3 |
| 5 | Simple mode | **Parked**, still being thought about. Direction so far: a way of using Hydranos, not only a look, with no race engine (section 3). Nothing else waits for it |
| 6 | Screens of Simple mode | Parked with it: its own, or the full ones with less on them |
| 7 | Interface settings | **Decided**: saved on the server, so every device shows the same UI |

On decision 2: `v5` exists and is currently identical to `main`. The ruleset
"other branches: admins, deploy key and Dependabot only" blocks everyone else
from updating it, including by merging an approved PR. Until that changes, every
v5 PR waits for an admin.

## 2. Branches

```
main  ──●──●──●──●──●──●──►  4.16, 4.17 ...
         \      \       \
v5        ●──●───●──●────●──●──►  5.0.0-rc.1 ... 5.0.0
             ▲      ▲
        feature PRs into v5, squashed
```

- **v4 work**: PR into `main`, exactly as today.
- **v5 UI work**: PR from the fork into `v5`, squash-merged, one screen or one
  building block per PR.
- **Daemon work only v5 needs**: PR into `v5`. Keep it additive where possible:
  qBittorrent-compatible clients and v4 nodes still talk to these routes.
- **Fixes that v4 also needs**: PR into `main`, never into `v5` alone.
- **Sync**: merge `main` into `v5` weekly and after every v4 release. Use a real
  **merge commit**. A squash loses the shared history and brings the same
  conflicts back each time; a rebase would rewrite a shared branch. PR branches
  themselves are still rebased. Merge all of `main` rather than picking fixes one
  by one: picking misses some, and the final merge then conflicts on each picked
  commit. The v4 UI changes that come along land in `web/`, which v5 does not use.
- **v4 UI changes**: each sync PR lists the commits that touched `web/`, each
  marked "ported", "to port" or "not needed in v5". This list is what stops v4
  fixes from being lost.
- **At 5.0**: cut a `v4` branch from `main` for security fixes, then merge `v5`
  into `main`. `main` accepts squash merges only, so an admin has to allow one
  merge commit for this.

Freeze large v4 UI features once the first release candidate is out. Fixes continue.

## 3. Stack

Today the UI is one 15,000-line `app.js` with about 650 top-level functions,
plus a 4,900-line stylesheet.

**Chosen: TypeScript, Preact with signals, Vite.** It is small, updates only
the figures that changed (useful for the live stream), escapes text by default,
and uses React's component model. React libraries mostly work through
`preact/compat`; check each one before relying on it.

**Nothing changes at run time, on Windows or elsewhere.** `hydranos.exe` still
carries the UI files inside it, still runs the web server, and the browser still
downloads the files from it. Node is needed only on the machine that builds
Hydranos, never on a user's machine.

What must stay true:

- One binary with the UI baked in, nothing loaded from another site.
- The current content security policy: no inline script, no `eval`.
- The Inter font used by the design is bundled, since v4 uses system fonts.
- Hoard stays paged by the server; it must work with a million torrents.

What the build step costs:

- One UI job in `ci.yml` and `release.yml` builds the files once and hands them to
  the Linux and Windows jobs, which then run `cargo build` as today. The
  Dockerfile gets a Node stage before the Rust one.
- `web.rs` lists each file by hand. Vite output has several files with changing
  names, so the list has to be generated from the build.
- A committed lockfile, `npm ci --ignore-scripts`, pinned versions, and a
  dependency audit in CI, to match how the repository treats Rust crates.
- Anyone building from source needs Node, or a prebuilt UI archive. A missing UI
  build must fail with a clear message.

Suggested layout:

```
web-v5/src/
  api/         typed client, live stream, sign-in
  state/       status, selection, preferences
  ui/          button, input, table, dialog, side panel, toast
  shell/       side menu, header, phone tab bar, search
  pages/       one folder per page
  locales/     one file per language
  tokens.css   colours, spacing, type
```

**Simple mode (parked).** Notes so far, to pick up later. It is a way of using Hydranos: one list of torrents and one
engine, the hoard one. Full adds racing. The mode belongs to the instance, not to
a browser.

What the daemon needs. Today it always starts both engines, and nothing in the
config turns one off:

- **A mode in the config**, read at start. In Simple the race engine is not created:
  no listening port, no DHT, no port forwarding for it. Engines are created once at
  start, so a change of mode needs a restart.
- **Adds go to the list.** Today a torrent with no category, or an unknown one, goes
  to race, including those sent by other apps through the qBittorrent API. In
  Simple they must go to hoard. A new category must default to hoard too.
- **Routes that expect race** must answer cleanly without it.
- **Going from Full to Simple** when race is not empty: move its finished torrents
  with the existing "graduate" job, wait for its downloads, turn its categories
  into hoard ones, and refuse while a workflow or an RSS rule still uses race.
  Nothing is dropped silently. Extra race engines count as race.
- **Existing installs stay in Full.** New ones choose at first start.

How much an empty race engine costs has not been measured. Measure it before
promising a saving.

Two options for the screens, on the design page "Simple mode, options to compare":

- **A. Its own screens** and wording. Easiest for a beginner, but a second set to
  build, translate and keep up to date.
- **B. The full screens with less on them.** No Race page, Hoard is called
  "Torrents", fewer filters and columns, and the other pages are added one by one.

Recommended: B for 5.0. A can still be added later on the same daemon mode.

**Interface settings.** v4 keeps them in each browser's storage. v5 saves them on
the server, where the `app_settings` table already exists:

- On the server: theme, language, units, visible pages, landing page, columns and
  sorting, side menu, dismissed notices, private mode.
- In the browser: only the sign-in and panel widths, which depend on the screen.
- A change reaches the other open devices through the live stream.
- Before sign-in the server settings are not readable, so the sign-in page uses the
  last theme and language seen by that browser.

**Languages.** In v4 the English sentence is the key, and each language is one
file. French has 1,722 entries, the five others about 1,530, so those show some
English and nothing reports it. Rewording an English sentence also loses its
translation in every language.

For v5:

- One file per language, `locales/en.json`, `locales/fr.json` and so on. English is
  a file like the others.
- Short stable keys (`hoard.remove.title`). Rewording English keeps the
  translations.
- TypeScript refuses a key that does not exist. CI lists what each language
  lacks. A missing translation still shows English.
- A script fills the first files from the v4 translations, by matching the
  English text.

Library, proposed: **i18next**. v4 already has variables and plurals through two
small functions of its own, so this mostly replaces code we maintain. Example:

```json
"hoard.selected_one": "{{count}} torrent selected",
"hoard.selected_other": "{{count}} torrents selected"
```

It picks the plural form with the browser's `Intl.PluralRules`. French, Spanish,
Italian and Portuguese also have a `_many` form for exact millions ("1 000 000 de
torrents"), which Hoard can reach. Check before adopting: its size, that it works
under the content security policy, number formatting, and typed keys.

## 4. Header and version

The daemon already sends the figures in `/api/status`, and the version in
`/health`. Both are drawn on Overview and Hoard, at the four desktop sizes. The
header is one shared component, so the other pages get the same one.

**Totals.** Each speed gets a second, smaller line, for upload and for download:

```
↑ 398.6 MiB/s                        ↓ 81.40 MiB/s
14.60 TiB today · 1.42 PiB total     2.10 TiB today · 484.4 TiB total
```

- All desktop sizes, from 1280 up, show both lines in full.
- Phone: no room in the header, and v4 hides them there too. Today and all-time
  go in the first Overview card.
- Ratio stays on Overview, beside the all-time total.
- "Today" restarts at midnight in the server's time zone. Say so in the tooltip.

**Version.**

- Wide side menu: under the name, `v5.0.0`, with the "update available" badge.
- Icon-only menu: small text under the logo.
- Phone: in "More", and on the Changelog row where the design already has it.
- Separate simple UI, if chosen: in the footer.
- A click opens the Changelog.

## 5. Gaps between the design and v4

To settle before the screens that need them:

- **Several engines of one role.** Every engine is either race or hoard, so the
  two pages are enough. But one instance can run several of each (one per VPN,
  or on I2P). Race and Hoard show the sum for their role. The engine's name is
  needed in the torrent panel, Add torrent, Config and the network panel, and
  "Both engines connected" becomes "All engines connected". Other instances are
  nodes, which have their own page.
- **Right-click.** Drawn on the page "All", row "Fixes, right-click". It has every
  action of v4 and shows only those that apply. New: Open details, and Copy (name,
  info hash, magnet link, folder path).
- **Light theme.** Only the dark look is drawn. Daylight needs at least its colours
  and one checked screen, including the graphs.
- **Personalisation.** The Config screens have no theme, units, visible pages or
  landing page setting. They are saved on the server in v5 (section 3).
- **Network paths panel.** v4 opens one row per engine from the exit IP. The
  design shows one address.
- **Startup states.** Restore progress, startup pause, notices and the
  controller-only mode without engines need screens.
- **Import and enrolment.** Check the qBittorrent and Transmission import, node
  enrolment and WireGuard forms against the design.
- **"You need to act" list.** Check whether existing routes can feed it. If not,
  add one route on `v5` rather than having the page poll six.
- **"Forgot it?" on sign-in.** It promises a password reset on the server. Check
  that this exists.

## 6. Phases

Each phase ends with something that runs.

**0. Prepare.** Get merge rights on `v5`. Fill the design gaps above, and draw the
phone totals.

**1. Foundations.** Node build in CI, Docker and releases, and the `:v5` image. `web-v5/` served at
`/v5/` beside the old UI, so both can be compared on the same daemon. Tokens, API
client, live stream, sign-in, translations. CI also runs on pushes to `v5`; today
it runs only on PRs and on `main`.

**2. Shell and Overview.** Side menu, header with totals and version, phone tab
bar, Overview. This proves the live stream and all five screen sizes.

**3. Hoard.** The hardest page, so it comes early: table, filters, search,
selection, bulk actions, removal, torrent panel, adding torrents. Test it with a
very large catalogue before going on.

**4. Race.** List, volumes, timeline.

**5. Other pages**, in parallel where possible: Categories, Workflows, RSS,
Trackers, Nodes, Config, Jobs, Logs, Benchmark, Changelog.

**6. Release candidates.** The new UI moves to `/` and the old one to `/v4/`. Publish
`5.0.0-rc.N`.

**7. Simple mode, if it is confirmed.** It can also come after 5.0. The daemon side is its own PR. Then the
mode setting, the switch from Full, the first start choice, and the screens of the
chosen option. The shell must follow the engines that run from phase 2 on.

**8. 5.0.0.** Every row of the tracker is done or dropped on purpose. Delete the
old UI, rename `web-v5/` to `web/`, and merge into `main`.

## 7. Pre-releases: the `:v5` image and release candidates

Two kinds, and the first does not need any git tag:

| | `:v5` image | Release candidate |
|---|---|---|
| Made by | Every merge into the `v5` branch | Tagging `v5.0.0-rc.1` |
| Get it with | `docker pull ghcr.io/kheopsian/hydranos:v5` | `:v5.0.0-rc.1`, or the GitHub download |
| Moves | Yes, always the newest v5 | No |
| Windows | No | Yes |
| Touches `latest` | No | Only until the fixes below are done |

**The `:v5` image** is a small change to `docker.yml` on the `v5` branch: also run
on pushes to `v5`, and add the tag rule `type=ref,event=branch`. In the pinned
`metadata-action`, a branch rule never sets `latest`. Each build also has its
commit tag, so a tester can go back to a recent one; the cleanup at each v4 release
removes older ones. A newer push should cancel the build still running.

**What it does to v4 images.** GitHub's documentation gives no limit on the number
of images, and public ones are free. The limit is our own `ghcr_prune.py`. At each
`v*` tag it keeps the images of the 10 highest versions, `latest`, and the 15
newest registry entries (about 3 images, since each image is several entries).

- `:v5` builds do not start the cleanup. But the script reads `v5` as version 5, so
  it takes one of the 10 places, once, and the oldest v4 image leaves one release
  earlier.
- A release candidate is not read as a version, so it takes no place. Its tag does
  start the cleanup. The cleanup of a release runs before its own image is
  published, so 11 versions are left after it: the first candidate removes the
  oldest one, which the next v4 release would have removed anyway.
- Nothing protects the candidates themselves. After a few `:v5` builds, the next
  `v*` tag can delete one that people still test.

So the script must leave `v5` out of the count and always keep `:v5` and the newest
candidates.

Testers should use a copy of their `/config`, since v5 may change the database.
Until v5 has its own number it reports the v4 version, so show the commit too.

**Release candidates** need the fixes below first.

**Yes, there is a problem to fix.** The workflows cannot tell a pre-release from a
release. It has caused no harm so far only because no pre-release was ever tagged.
The first `v5.0.0-rc.1` tag would go wrong:

| Where | What a pre-release tag does today | What is needed |
|---|---|---|
| GitHub release | Published as a normal release, so it can become "Latest", which `hydranos-update` installs on v4 machines | Mark as pre-release, set "latest" by the rule |
| Docker | **Moves `latest` to it**, so v4 users who pull get it | Turn off the automatic `latest`, add it by the rule |
| Old downloads (`retention.yml`) | Each one takes one of the 10 places, so a v4 release loses its files | Do not count pre-releases |
| Old images (`ghcr_prune.py`) | Takes no place, but can be deleted while still in use | Keep the newest candidates, and do not count `v5` |
| Changelog script | Refuses the version: it accepts only `vX.Y.Z` | Accept `-rc.N` |
| Docker start test | Fails, after publishing: it accepts only `X.Y.Z` as version | Accept `-rc.N` |
| In-app update badge | Nothing on v4, which ignores it. A release candidate user is never told that 5.0.0 is out | Compare the suffix too |

The Docker line was confirmed in the source of the pinned `metadata-action`: a
`type=ref,event=tag` rule sets `latest` for any tag.

**The rule: a tag is "latest" only if it is plain `vX.Y.Z` and its commit is on
`main`.** A git tag points at a commit, not at a branch, so the workflow has to
check it, with `git merge-base --is-ancestor`. The second half matters after 5.0:
a v4 security release tagged on the `v4` branch must not replace v5.

**Where each change goes.** A push or a tag runs the workflow files of the commit
it points at: v4 tags use those of `main`, release candidates those of `v5`. The
fixes are needed on both, so they land on `main` and reach `v5` by a sync.

| Change | Lands on | Needed before |
|---|---|---|
| Build `:v5` on every merge | `v5` | Any time |
| Image cleanup | `main`, then sync | The first `v*` tag, v4 included, after `:v5` exists |
| The rest of the table above, except the badge | `main`, then sync | The first release candidate |
| Update badge | `v5` | 5.0.0 |

**After 5.0**, `version_guard.py` also needs a change. It refuses a version below
the highest tag, so it would block `v4.20.1` once `v5.0.0` exists.

**release-please: not recommended.** It would replace parts that already work and
would not fix the table above:

- it writes the changelog from commit titles, while Hydranos writes real entries
  in `changelog.d/`;
- it proposes releases from a bot, which `version_guard.py` records as considered
  and refused;
- only admins and the deploy key can create `v*` tags, and a tag made with the
  default GitHub token does not start the release workflows.

## 8. Tests

- Unit tests for the logic (formatting, selection, filters), replacing
  `web/tests/` file by file.
- A few browser tests: sign in, add, select and remove, save a setting.
- Several Rust tests read `app.js` or `index.html` directly (`web.rs`,
  `rules.rs`, `deadkeys.rs`, `api_access_tests.rs`). Some are security checks: no
  inline script, no API key in an address. Each needs a v5 version before the old
  files are deleted.
- Screenshots at 1280, 1440, 1920, 2560 and 390 wide, compared with the design.

## 9. Upstream check, 28 December 2026

- No issue or PR about v5 or a redesign was found, open or closed. The change was
  discussed with Kheopsian directly.
- PR 288 (open, by Aerya) adds an uploaded column, wider search and tracker
  alert filters to the v4 UI. The v5 Hoard and Trackers pages should cover them.
- In its review, Kheopsian refused file-name search on by default, because it is
  unbounded on a million torrents, and asked for compact alerts on phones. Both
  apply to v5.
- PR 298 (open) adds skipped files and touches the UI: include it in the torrent
  panel.
- Issue 60 (open) asks for the exit country beside the IP.
