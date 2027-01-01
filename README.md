# Hydranos

[![CI](https://img.shields.io/github/actions/workflow/status/Kheopsian/Hydranos/ci.yml?branch=main&label=CI)](https://github.com/Kheopsian/Hydranos/actions/workflows/ci.yml?query=branch%3Amain)
[![Line coverage enforced by CI](https://img.shields.io/badge/dynamic/regex?url=https%3A%2F%2Fraw.githubusercontent.com%2FKheopsian%2FHydranos%2Fmain%2Ftyphon-engine%2F.coverage-floor&search=(%3Fm)%5E(%5Cd%2B)%5C.%5Cd%2B&replace=%E2%89%A5%20%241%25&label=line%20coverage&color=brightgreen)](typhon-engine/.coverage-floor)
[![Weekly fuzzing](https://img.shields.io/github/actions/workflow/status/Kheopsian/Hydranos/fuzz.yml?branch=main&label=fuzzing)](https://github.com/Kheopsian/Hydranos/actions/workflows/fuzz.yml)
[![Latest release](https://img.shields.io/github/v/release/Kheopsian/Hydranos)](https://github.com/Kheopsian/Hydranos/releases/latest)
[![Docker pulls](https://img.shields.io/badge/dynamic/regex?url=https%3A%2F%2Fgithub.com%2FKheopsian%2FHydranos%2Fpkgs%2Fcontainer%2Fhydranos&search=Total%20downloads%3C%2Fspan%3E%5Cs*%3Ch3%20title%3D%22%5Cd%2B%22%3E(%5B%5E%3C%5D%2B)&replace=%241&label=docker%20pulls&color=blue)](https://github.com/Kheopsian/Hydranos/pkgs/container/hydranos)
[![License: AGPL-3.0](https://img.shields.io/github/license/Kheopsian/Hydranos)](LICENSE)

**Seed over a million torrents from one box.** Hydranos is a self-hosted BitTorrent client for very large libraries, with a live web UI and its own REST API. It also speaks qBittorrent's API, so your `*arr` / autobrr / cross-seed setup keeps working unchanged.

In production it seeds 1.05 million torrents with 6.6 GiB of memory, and announces faster than a library that size needs ([how we measured it, and what still runs late](docs/scale-1m.md)).

Here is how four clients did on the same machine with about 290,000 torrents. Each was run once, so read these as rough figures ([method and caveats](docs/scale-290k.md)):

| | Hydranos 4.2 | Transmission 4.1.3 | qBittorrent 5.2.3 | rtorrent 0.16.24 |
|---|---|---|---|---|
| Startup time | 95-125 s | 48 min | 91 min | 15 h 21 min |
| Memory once loaded | 2.8 GiB | 12.3 GiB | 15.6-18.3 GiB | 31.3 GiB |
| Announces per second | 146-155 | 13.6 default, 61 raised | ~15 default, 86 raised | ~4-12 |

It is built for libraries that outgrow other clients. For a few hundred torrents, qBittorrent or Transmission does the job with less to learn.

![Overview of a million-torrent library, with made-up data](docs/img/hydra_01_overview.png)

*Demo data*

## Quick start

```sh
docker run -d --name hydranos --restart unless-stopped --stop-timeout 150 \
  --ulimit nofile=1048576:1048576 \
  -p 8199:8199 -p 16171:16171/tcp -p 16171:16171/udp -p 16172:16172/tcp -p 16172:16172/udp \
  -v "$PWD/config:/config" -v "$PWD/data:/data" \
  ghcr.io/kheopsian/hydranos:latest
docker logs hydranos | grep 'setup code'
```

Prefer Compose? Start from [`docker-compose.yml`](docker-compose.yml). To choose when you upgrade, see [Upgrading and rolling back](#upgrading-and-rolling-back).

- Open <http://localhost:8199>, enter the one-time **setup code** from the log and create the admin account. This first screen only opens from the same machine or a private network. On a remote server, set the password from its shell with `hydranos reset-password` ([Security and Access](https://github.com/Kheopsian/Hydranos/wiki/Security-and-Access)).
- Settings and the database are in `./config`, downloads in `./data`. The BitTorrent ports are 16171 (race) and 16172 (hoard).
- For your first torrent, set the destination folder to `/data` in the add dialog: a fresh install has no category or default folder yet.
- For scripts, the API key is in `config/default.toml`; send it as `X-Api-Key` ([`docs/API.md`](docs/API.md)).
- Without Docker: unpack the Linux tarball (amd64 or arm64) from the [releases](https://github.com/Kheopsian/Hydranos/releases) and run `sudo ./install.sh` (systemd, see [`packaging/install.sh`](packaging/install.sh)). Windows: the zip from the same page, see [`packaging/README-windows.md`](packaging/README-windows.md).
- Full walkthrough: [Installation & First Run](https://github.com/Kheopsian/Hydranos/wiki/Installation-and-First-Run).

## What sets it apart

- **Two engines, two jobs.** Each has its own port and settings, and a torrent's category decides where it goes ([`docs/API.md`](docs/API.md)).
  - **Race** (the default) is for fresh releases, where every second counts. If the tracker doesn't know the torrent yet, it tries again every 5 s, for up to 6 minutes. Afterwards you can see how each race went. Remove a torrent once your tracker's rules allow it, or let it **graduate** to hoard.
  - **Hoard** is for everything you keep seeding: cross-seeds, imports and your long-term library.
- **Light at scale.** With 1.05 million torrents, each one takes about 6.6 KiB of memory ([`docs/scale-1m.md`](docs/scale-1m.md)).
- **Your automation keeps working.** Sonarr, Radarr, autobrr and cross-seed talk to it as if it were qBittorrent. You can also import your qBittorrent or Transmission library ([`docs/API.md`](docs/API.md)).
- **It plays by the trackers' rules.** What it sends to trackers is documented and tested, including against real tracker software and qBittorrent ([`docs/BITTORRENT-CONFORMANCE.md`](docs/BITTORRENT-CONFORMANCE.md)).
- **Workflows.** Write rules such as "once this has seeded for two days, stop it", and preview what they would do before turning them on ([`docs/API.md`](docs/API.md)).

## Upgrading and rolling back

`:latest` follows each release, so an image auto-updater upgrades you as soon as one is out. To upgrade only when you decide, pin a tag from the [releases](https://github.com/Kheopsian/Hydranos/releases) (`ghcr.io/kheopsian/hydranos:vX.Y.Z`) and change it on purpose. Read the [`CHANGELOG.md`](CHANGELOG.md) first: a *major* number change means the upgrade needs more than replacing the binary.

**Back up before you upgrade:** stop the container (`docker stop hydranos`, or `docker compose stop`; this saves the state of your torrents) and copy the whole `config/` folder (without Docker: `/etc/hydranos` and `/var/lib/hydranos`; Windows: the folder holding `hydranos.exe`). It holds `default.toml` (API key, password hash), `hydra.db` and `bench.db`. There is no automatic backup yet. To go back, stop, restore that copy and start the previous tag. Only the latest release gets fixes, and only the 10 most recent releases keep their images and archives ([`SECURITY.md`](SECURITY.md)); for an older one you have to build it from its tag. There is no documented way to downgrade in place, so that backup is your way back.

---

## Also in the box

- **VPN and proxy for each engine**: built-in WireGuard with port forwarding,
  gluetun, SOCKS5, a relay on a VPS, or a network interface of your choice. A
  kill switch keeps an engine offline when its VPN or proxy is down. I2P-only
  engines are experimental ([`docs/I2P.md`](docs/I2P.md)).
- **HTTPS for the web interface**, with your own certificate
  (`[daemon] tls_cert` and `tls_key`).
- **qBittorrent's day-to-day features**: the download queue (including
  "do not count slow torrents"), share limits, speed limits, RSS feeds with
  automatic download rules, file priorities, sequential download, magnets,
  UDP trackers and LSD.
- **Several machines in one UI**: connect Hydranos on other machines and move
  torrents between them.
- **Files you already have**: when you add a torrent whose files are on disk,
  Hydranos checks them instead of downloading them again.
- **Monitoring**: Prometheus metrics, and a benchmark tab with a connection
  speed test and before/after comparison.
- **An MCP server** for AI assistants.
- **Linux (with or without Docker) and Windows.**

---

## For tracker operators

What Hydranos puts on the wire is documented, rule by rule, in
**[`docs/BITTORRENT-CONFORMANCE.md`](docs/BITTORRENT-CONFORMANCE.md)**. Every
claim there names the test that asserts it: the unit suite runs offline in
seconds, and `tools/interop/run.sh` runs the client against opentracker,
Torrust in private mode and qBittorrent/libtorrent, reading the verdict from
their state rather than ours. Both run on every push. In short:

- **Session counters.** `uploaded`/`downloaded` count from `started`, never
  the lifetime total; `left` comes from the pieces held.
- **BEP 3 events per tracker.** `started`, `completed` (once, to every tracker
  that saw us leech, retried if one is down) and `stopped`; a cross-seed is
  never a snatch.
- **Your floors hold.** `min interval`, BEP 31 `retry in` and `Retry-After` are
  obeyed per tracker, races included. Only a re-announce a person forces
  crosses `min interval`, as qBittorrent's does. An unregistered race is
  retried every 5 s for 6 minutes (`registration_retry_minutes`). BEP 12
  tier order is respected, and `tracker id` is echoed back.
- **One identity per torrent.** Each torrent has its own peer id
  (`-HY####-` and 12 random characters), the same to its trackers and to every
  peer, kept across restarts. `User-Agent: Hydranos/<version>` and a secret
  `key`. No client spoofing.
- **Private torrents stay private** (BEP 27): no DHT, PEX, hole punching or
  LSD, and peers named by other peers are ignored.
- **Scrape only for what is not announced yet.** Swarm counts come from the
  announce response; a torrent no tracker has answered for (queued at boot,
  stopped) is scraped (BEP 48 / BEP 15) for its counts and nothing else. A
  public torrent without a tracker count can show an estimate from the DHT
  (BEP 33), marked as one.

---

## Screenshots

This is the real web UI with **made-up data**. The figures are samples, not
measurements. The Overview is at the top of this page.

**Race** — one finished race in detail: where it placed in the swarm, how
the download went, which peers it came from, and what it has uploaded since.

![Race](docs/img/hydra_02_race_timeline.png)

**Hoard** — the long-term seeding library, with filters by state, tracker,
category and tag.

![Hoard](docs/img/hydra_03_hoard.png)

**Trackers** — each tracker you use, with its passkey, IPv4/IPv6 choice,
minimum seeding time and the errors of the last hour.

![Trackers](docs/img/hydra_06_trackers.png)

**Benchmark** — traffic, disk and cache health, and whether announces keep up
with your library, over fifteen minutes to thirty days. It also has a
connection speed test and a before/after comparison for when you change
something.

![Benchmark](docs/img/hydra_05_benchmark.png)

**Workflows** — rules that run on your library, with a preview. This one tags
videos and books whose files are used by nothing outside Hydranos (no other
hardlink), so you can delete them without losing anything.

![Workflows](docs/img/hydra_07_workflows.png)

---

## Documentation

Install steps, architecture, every networking mode and the edge cases live in
the **[Wiki](https://github.com/Kheopsian/Hydranos/wiki)**:

- [Installation & First Run](https://github.com/Kheopsian/Hydranos/wiki/Installation-and-First-Run)
- [Migrating from qBittorrent](https://github.com/Kheopsian/Hydranos/wiki/Migrating-from-qBittorrent)
- [Architecture](https://github.com/Kheopsian/Hydranos/wiki/Architecture)
- [Networking Modes](https://github.com/Kheopsian/Hydranos/wiki/Networking-Modes)
- [Deployment Topologies](https://github.com/Kheopsian/Hydranos/wiki/Deployment-Topologies)
- [Categories & Routing](https://github.com/Kheopsian/Hydranos/wiki/Categories-and-Routing)
- [Adding Torrents & Existing Data](https://github.com/Kheopsian/Hydranos/wiki/Adding-Torrents-and-Existing-Data)
- [qBittorrent Shim & Automation](https://github.com/Kheopsian/Hydranos/wiki/qBittorrent-Shim-and-Automation)
- [Queue, Share and Speed Limits](https://github.com/Kheopsian/Hydranos/wiki/Queue-Share-and-Speed-Limits)
- [RSS & Automatic Downloads](https://github.com/Kheopsian/Hydranos/wiki/RSS-and-Automatic-Downloads)
- [VPN & Egress](https://github.com/Kheopsian/Hydranos/wiki/VPN-and-Egress) · [Managed WireGuard](https://github.com/Kheopsian/Hydranos/wiki/Managed-WireGuard)
- [Prometheus Metrics](https://github.com/Kheopsian/Hydranos/wiki/Prometheus-Metrics)
- [Configuration Reference](https://github.com/Kheopsian/Hydranos/wiki/Configuration-Reference)
- [Troubleshooting](https://github.com/Kheopsian/Hydranos/wiki/Troubleshooting) · [Known Limitations](https://github.com/Kheopsian/Hydranos/wiki/Known-Limitations)

RSS feed types, Torznab URLs and where the API key goes:
[`docs/RSS-FEEDS.md`](docs/RSS-FEEDS.md). Adding torrents, filtering trackers by the red and amber
counts, and reading the exit-IP panel: [`docs/WEB-UI.md`](docs/WEB-UI.md). API reference:
[`docs/API.md`](docs/API.md). Contributing: [`CONTRIBUTING.md`](CONTRIBUTING.md). Companion VPS relay:
[hydra-relay](https://github.com/Kheopsian/hydra-relay).

---

## License

Hydranos is licensed under the **GNU Affero General Public License v3.0** (AGPL-3.0).
See [`LICENSE`](LICENSE). In short: you're free to run, study, modify, and
share it, including self-hosting a modified version, but if you offer a modified
Hydranos to others over a network, you must make your source available under the
same license.
