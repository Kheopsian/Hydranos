# v5 tracker

Each PR updates the rows it covers. 5.0.0 ships when every row is `done` or
`dropped`.

Status: `todo`, `doing`, `done`, `later` (5.1), `dropped` (say why in Notes).
In the PR column, write the full link.

The rows come from the v4 page and script on 28 December 2026. Add a row when you
find something missing.

## Setup

| Item | Status | PR | Notes |
|---|---|---|---|
| Let write-access users merge into `v5` | done | | See PROCESS.md for the exception |
| Design: totals and version in the header | done | | On Overview and Hoard; phone still to do |
| Design: right-click menu | done | | Page "All", row "Fixes, right-click" |
| Design: Daylight theme | todo | | Only the dark look is drawn |
| Design: gaps in PLAN.md, section 5 | todo | | |
| UI build in CI | done | https://github.com/Kheopsian/Hydranos/pull/318 | Tests, types and build |
| UI build in the Dockerfile | done | https://github.com/Kheopsian/Hydranos/pull/317 | A Bun stage builds it; `HYDRANOS_REQUIRE_UI=1` stops an image without it |
| UI build in releases, Linux and Windows | todo | | Set `HYDRANOS_REQUIRE_UI=1` there |
| CI runs on pushes to `v5` | todo | | |
| New UI served at `/v5/` | done | https://github.com/Kheopsian/Hydranos/pull/317 | `web_v5.rs`. A daemon built without it says how to build it |
| Tailwind CSS v4 and the tokens for both themes | done | https://github.com/Kheopsian/Hydranos/pull/317 | Daylight uses the v4 colours until the design draws it |
| `:v5` image on every merge into `v5` | done | https://github.com/Kheopsian/Hydranos/pull/308 | Needs no git tag |
| Daemon: interface settings on the server | done | https://github.com/Kheopsian/Hydranos/pull/320 | `GET` and `PATCH /api/ui/settings`, and a `ui_settings` frame in the live stream. |
| Translation files, filled from v4 | done | https://github.com/Kheopsian/Hydranos/pull/317 | `web-v5/scripts/locales.mjs` fills them and lists what is missing. All seven languages are complete |

## Release fixes

| Item | Status | PR | Notes |
|---|---|---|---|
| `release.yml`: mark RCs as pre-release, set "latest" by the rule | done | https://github.com/Kheopsian/Hydranos/pull/307 | |
| `docker.yml`: `latest` only by the rule | done | https://github.com/Kheopsian/Hydranos/pull/307 | |
| `retention.yml`: do not count RCs | done | https://github.com/Kheopsian/Hydranos/pull/307 | |
| `ghcr_prune.py`: do not count `v5`, keep `:v5` and the newest RCs | done | https://github.com/Kheopsian/Hydranos/pull/307 | |
| `changelog-assemble.sh`: accept `vX.Y.Z-rc.N` | done | https://github.com/Kheopsian/Hydranos/pull/307 | |
| `docker.yml`: start test accepts `X.Y.Z-rc.N` | done | https://github.com/Kheopsian/Hydranos/pull/307 | |
| Update check: tell RC users that the final version is out | done | | Not told of a newer candidate |
| `version_guard.py`: allow a v4 patch once v5 is tagged | todo | | Needed after 5.0, not before |

## Shell

| v4 feature | Status | PR | Notes |
|---|---|---|---|
| Sign in, sign out, first password | done | https://github.com/Kheopsian/Hydranos/pull/317 | "Forgot it?" names `hydranos reset-password` |
| Navigation, side menu and phone tab bar | doing | https://github.com/Kheopsian/Hydranos/pull/317 | Pages still to build link to v4. Red counts to do |
| Upload and download speed | done | https://github.com/Kheopsian/Hydranos/pull/317 |  |
| Upload and download today | done | https://github.com/Kheopsian/Hydranos/pull/317 |  |
| Upload and download, all time | done | https://github.com/Kheopsian/Hydranos/pull/317 | On a phone, in the first Overview card |
| Version and update badge | done | https://github.com/Kheopsian/Hydranos/pull/317 |  |
| Uptime and ratio | done | https://github.com/Kheopsian/Hydranos/pull/317 |  |
| Exit IP and network paths panel | done | https://github.com/Kheopsian/Hydranos/pull/317 | The account menu has the address. Each engine has its own on the Nodes page, with who opens its port and whether peers came in |
| Search from any page | doing | https://github.com/Kheopsian/Hydranos/pull/327 | New in v5. A match opens its torrent |
| Add torrent button | doing | https://github.com/Kheopsian/Hydranos/pull/336 | A "+" on phones |
| Themes: Abyss and Daylight | done | https://github.com/Kheopsian/Hydranos/pull/322 | Both work. Chosen in Config, kept on the server |
| Languages | done | https://github.com/Kheopsian/Hydranos/pull/322 | i18next. Chosen in Config, kept on the server. Texts: see the translation files |
| Private mode | done | https://github.com/Kheopsian/Hydranos/pull/366 | Called Incognito in v4. Kept on the server |
| Units, hidden tabs, landing page | todo | | Not in the design |
| Startup progress | done | https://github.com/Kheopsian/Hydranos/pull/317 | Not drawn in the design |
| Startup pause | done | | On every page until the engines are started. Not in the design |
| Launch notices | done | | On every page until read, and then on no device. Also when the database is on a network share. Not in the design |
| Database repair screen | done | | The page also opens when the database does not. Not in the design |
| Restart needed banner | done | | On every page, and the same on every device. Config says it in its save bar |
| Controller without engines | todo | | Not in the design. Overview shows zeros for now |

## Overview

| v4 feature | Status | PR | Notes |
|---|---|---|---|
| Live speed and graph | done | https://github.com/Kheopsian/Hydranos/pull/317 |  |
| Figures per engine | done | https://github.com/Kheopsian/Hydranos/pull/317 | Summed per role |
| Storage | done | https://github.com/Kheopsian/Hydranos/pull/317 |  |
| All-time upload and milestone | done | https://github.com/Kheopsian/Hydranos/pull/317 |  |
| Records | done | https://github.com/Kheopsian/Hydranos/pull/317 |  |
| "You need to act" list | todo | | New in v5. Needs one new route; Storage has its place until then |
| Busiest torrents and disks, on 2560 wide | todo | | New in v5 |

## Torrent lists, Race and Hoard

| v4 feature | Status | PR | Notes |
|---|---|---|---|
| Hoard table, paged by the server | doing | https://github.com/Kheopsian/Hydranos/pull/325 | Stops at 5,000 rows. Seen with a made-up million; still to try on a real daemon that large |
| Race table | doing | https://github.com/Kheopsian/Hydranos/pull/338 | Same table as Hoard. Running races on top: https://github.com/Kheopsian/Hydranos/pull/341. Still to do: the place during a race, the columns v4 has only there (progress, download speed, completed, leechers) and its totals (ratio, peers, announced, grabbed, average share) |
| Columns: sort, order, show or hide, width | doing | https://github.com/Kheopsian/Hydranos/pull/325 | Each library has its own choice and order of columns, kept for all devices. The sorting is not kept after a reload, and the widths are fixed |
| Filters: state, tracker, category, tag, error | doing | https://github.com/Kheopsian/Hydranos/pull/326 | Not kept after a reload |
| Select several, select all matching | doing | https://github.com/Kheopsian/Hydranos/pull/328 | |
| Bulk action progress | doing | https://github.com/Kheopsian/Hydranos/pull/328 | Lost on a reload of the page |
| Storage volumes | doing | https://github.com/Kheopsian/Hydranos/pull/340, https://github.com/Kheopsian/Hydranos/pull/364 | |
| Race drain per volume, with history | doing | https://github.com/Kheopsian/Hydranos/pull/340 | "Drain now" asks first |

## Torrent actions

| v4 feature | Status | PR | Notes |
|---|---|---|---|
| Start, stop, force download | doing | https://github.com/Kheopsian/Hydranos/pull/328 | On a selection. Force download in Hoard only: the daemon skips race torrents |
| Recheck, reannounce | doing | https://github.com/Kheopsian/Hydranos/pull/328 | On a selection |
| Copy passkey, edit trackers, replace announce URL | doing | https://github.com/Kheopsian/Hydranos/pull/334 | |
| Change category, with or without moving files | doing | https://github.com/Kheopsian/Hydranos/pull/329 | On a selection |
| Set location | doing | https://github.com/Kheopsian/Hydranos/pull/329 | On a selection |
| Tags | doing | https://github.com/Kheopsian/Hydranos/pull/329 | On a selection, in Hoard only: the daemon skips race torrents |
| Speed limits, share limits | doing | https://github.com/Kheopsian/Hydranos/pull/330 | On a selection |
| Sequential, first and last piece first, seed only | doing | https://github.com/Kheopsian/Hydranos/pull/330 | On a selection |
| Duplicate or move to another engine or node | doing | https://github.com/Kheopsian/Hydranos/pull/333 | |
| Export: .torrent files, hash list, CSV | doing | https://github.com/Kheopsian/Hydranos/pull/335 | |
| Remove, with or without files | doing | https://github.com/Kheopsian/Hydranos/pull/328 | On a selection |

## Torrent panel

| v4 feature | Status | PR | Notes |
|---|---|---|---|
| General, speed and connections | doing | https://github.com/Kheopsian/Hydranos/pull/332 | |
| Pieces map | doing | https://github.com/Kheopsian/Hydranos/pull/332 | The daemon gives a count, drawn as a bar |
| Peers | doing | https://github.com/Kheopsian/Hydranos/pull/332 | |
| Trackers | doing | https://github.com/Kheopsian/Hydranos/pull/332, https://github.com/Kheopsian/Hydranos/pull/334 | Announced peer ID still to do |
| Files | doing | https://github.com/Kheopsian/Hydranos/pull/332, https://github.com/Kheopsian/Hydranos/pull/396, https://github.com/Kheopsian/Hydranos/pull/397 | Priority and recheck of one file. Files to download or not, by folder. Missing files matched with those on disk under another name, found by size |
| Workflows that apply | doing | https://github.com/Kheopsian/Hydranos/pull/346 | |
| Race timeline | doing | https://github.com/Kheopsian/Hydranos/pull/339 | In the torrent panel. Not the speed of each peer, nor the list of announces |

## Adding torrents

| v4 feature | Status | PR | Notes |
|---|---|---|---|
| Files, magnets, server paths | doing | https://github.com/Kheopsian/Hydranos/pull/336 | The folder fields, here and elsewhere, open a browser of the folders of the server |
| Drop files anywhere on the page | doing | https://github.com/Kheopsian/Hydranos/pull/336 | |
| Content preview | doing | https://github.com/Kheopsian/Hydranos/pull/336, https://github.com/Kheopsian/Hydranos/pull/397 | Of files, and of magnets on demand: a new daemon route asks the trackers and peers without adding. The files to download are chosen there |
| Engine, category, default folder | doing | https://github.com/Kheopsian/Hydranos/pull/336 | The default folder of an engine is used, not set yet |
| Magnets waiting for metadata | doing | https://github.com/Kheopsian/Hydranos/pull/337 | In the Add window. Not drawn in the design |
| Import from qBittorrent | doing | https://github.com/Kheopsian/Hydranos/pull/363 | |
| Import from Transmission | doing | https://github.com/Kheopsian/Hydranos/pull/363 | |

## Other pages

| v4 feature | Status | PR | Notes |
|---|---|---|---|
| Categories: list and form | doing | https://github.com/Kheopsian/Hydranos/pull/342 | Beside the list. Folders are suggested as you type |
| Workflows: list, editor, preview, activity | doing | https://github.com/Kheopsian/Hydranos/pull/345 | |
| RSS: feeds, articles | doing | https://github.com/Kheopsian/Hydranos/pull/347 | |
| RSS: rules | doing | https://github.com/Kheopsian/Hydranos/pull/348 | |
| Trackers: figures, chart, errors | doing | https://github.com/Kheopsian/Hydranos/pull/343 | |
| Trackers: passkeys, moving host, hidden trackers | doing | https://github.com/Kheopsian/Hydranos/pull/344 | |
| Nodes: other nodes, enrol, declare, test, rotate key | doing | https://github.com/Kheopsian/Hydranos/pull/349 | A node opens in v4, signed in: v5 does not read the key in `/#key=` yet |
| Nodes: add or remove an engine | doing | https://github.com/Kheopsian/Hydranos/pull/349 | No graph for each engine yet |
| Jobs | doing | https://github.com/Kheopsian/Hydranos/pull/352 | |
| Logs: filter, live, copy, export | doing | https://github.com/Kheopsian/Hydranos/pull/351 | |
| Benchmark: live figures, history, A/B comparison | doing | https://github.com/Kheopsian/Hydranos/pull/353 | No chart of the torrents that upload, of the failed announces or of their delay. The comparison and the announces are those of the main engines |
| Benchmark: speed test | doing | https://github.com/Kheopsian/Hydranos/pull/354 | A table and no chart |
| Changelog | doing | https://github.com/Kheopsian/Hydranos/pull/350 | |

## Config

| v4 feature | Status | PR | Notes |
|---|---|---|---|
| Account: password, API key | doing | https://github.com/Kheopsian/Hydranos/pull/355 | |
| All settings: search, advanced, save, reset | doing | https://github.com/Kheopsian/Hydranos/pull/356 | |
| Network per engine | doing | https://github.com/Kheopsian/Hydranos/pull/360, https://github.com/Kheopsian/Hydranos/pull/361 | |
| WireGuard | doing | https://github.com/Kheopsian/Hydranos/pull/362 | |
| IP filter and bans | doing | https://github.com/Kheopsian/Hydranos/pull/357 | |
| Watched folders | doing | https://github.com/Kheopsian/Hydranos/pull/358 | |
| Duplicate data | doing | https://github.com/Kheopsian/Hydranos/pull/359 | `[dedup] path_collision` is still only in the file |

## Simple mode (parked)

Still being thought about, see PLAN.md, section 3. Do not start these rows, and do
not hold 5.0 for them.

| Screen | Status | PR | Notes |
|---|---|---|---|
| Daemon: mode without the race engine | todo | | Adds without a category must go to hoard |
| Going from Full to Simple | todo | | Refused while a workflow or RSS rule uses race |
| First start | todo | | |
| Sign in | todo | | |
| Nothing here yet, My torrents | todo | | |
| Add, open and remove a torrent | todo | | |
| Technical details | todo | | |
| Settings, switch to the full version | todo | | |

## Before deleting the old UI

| Item | Status | PR | Notes |
|---|---|---|---|
| v5 version of each Rust test that reads `web/` | todo | | `web.rs`, `rules.rs`, `deadkeys.rs`, `api_access_tests.rs` |
| `web/tests/` replaced | todo | | |
| `docs/WEB-UI.md` rewritten | todo | | |
| README screenshots | todo | | |

## v4 UI changes to port

Filled in at each sync.

| v4 change | Status | v5 PR | Notes |
|---|---|---|---|
| `78274a8b` no backdrop blur inside the torrent panel | not needed in v5 | | v5 has no backdrop blur |

Open v4 PRs to watch:

- https://github.com/Kheopsian/Hydranos/pull/288: uploaded column, wider search,
  tracker alerts
- https://github.com/Kheopsian/Hydranos/pull/298: skipping files in a torrent

## Sync log

| Date | `main` synced up to | PR |
|---|---|---|
| 2026-12-28 | `88fb955e` | Starting point, `v5` equals `main` |
| 2026-12-28 | `29c4b842` | https://github.com/Kheopsian/Hydranos/pull/309, fast-forward |
| 2026-12-31 | `856f0050` | https://github.com/Kheopsian/Hydranos/pull/368 |
