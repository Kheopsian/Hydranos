# Seeding a million torrents from one server

The [290,000-torrent comparison](scale-290k.md) stops where the other clients
stop. This page is the scale Hydranos runs at in production: about a million
torrents seeded by one process on one server.

## What was measured

Production, Hydranos 4.11.0, read on 1 December 2026 from its own API and from
the kernel, over the window since its last restart (29 November 2026, about
2.6 days). The numbers are one installation's, on live private and public
trackers, not a lab run.

| | |
|---|---|
| Torrents | 1,053,565 in the long-term (hoard) engine, plus the race engine |
| Announced at least once since the restart | 1,024,351 |
| Memory of the process (resident) | 6.6 GiB, about 6.6 KiB per torrent |
| CPU | 2.5 cores for the million-torrent catalogue and its swarms; one race torrent uploading at 6 Gbit/s adds 5.2 |
| Announces needed | 365 per second on average (the sum of 1/interval over the catalogue) |
| Announces made | 380 per second on average; up to 1,766 per second while catching up after the restart |
| Torrents past their announce deadline | 0.37% of the catalogue on average |

## How to read it

**Memory.** The resident memory of the process is what Hydranos holds: 6.6 GiB
for a million torrents. A long-term seed keeps no piece-hash table, only what it
needs to answer peers and trackers. A container's memory counter shows far more
on the same machine (around 60 GiB here): that is the kernel's file cache of the
data being seeded, which the kernel gives back when anything else asks for
memory. It is not the client's.

**Announces.** At this size the announce rate is a correctness constraint, not a
statistic: a torrent a tracker has not heard from within its interval drops out
of the peer lists it hands out, silently. The catalogue needs 365 announces a
second; Hydranos makes 380 on average, and several times that after a restart,
when the whole catalogue is due at once.

**What is late, and why.** The torrents past their deadline are almost all on
trackers that answer in tens of seconds. Hydranos sends a limited number of
announces at a time to each tracker host, and lowers that number when the
tracker's latency rises: sending more to a tracker that is already slow made it
slower, without announcing more. Torrents on trackers that answer promptly are
announced on schedule.

**CPU.** About 2.5 cores keep a million torrents announced and serving the peers
that come for them: 2.46 on average over five minutes with the one busy race
torrent stopped, read from the process's own CPU time. Over five minutes with
that torrent uploading at 6 Gbit/s (750 MB/s), the same reading gives 7.69: the
5.2 cores between the two are the price of the transfer (reading, encrypting and
sending the data), not of the catalogue. The other clients in the
[290,000 comparison](scale-290k.md) were not run at this size: at 290,000 their
announce rates were already below what that catalogue needs.

## Not measured here

Cold start time at this size was not re-measured for this page; the 290,000
comparison has the figure for that size. The announce ceiling of the client on
its own, without real trackers in the way, is a separate benchmark.
