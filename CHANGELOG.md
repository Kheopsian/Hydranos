# Changelog

All notable changes to Hydranos are documented here.

Versions read `major.release.patch`. This is not semantic versioning, and the
numbers do not promise what semver's would:

- **release** goes up by one for each weekly release, whatever it contains --
  new features, fixes, or both. Releases are cut on Saturdays.
- **patch** goes up for anything published between two weekly releases,
  whatever it is. It says "not a Saturday release", nothing about the content.
- **major** goes up when upgrading needs more than replacing the binary: a
  configuration, API or storage change an existing install has to act on.

This file is compiled into the binary and served at `/api/changelog`, so a
release with no entry here is a release that cannot describe itself. CI checks
that the top entry matches `HYDRANOS_VERSION` (`.github/scripts/version_guard.py`).

A change is not written here: it is a file in `changelog.d/`
(`<zone>-<slug>.<type>.md`, see its README), so that open pull requests never
conflict on this file, and CI refuses a pull request that edits it. The number
is decided when the release is cut, by looking at what went in: whoever tags it
runs `sh packaging/changelog-assemble.sh v<major>.<release>.<patch> "title"`,
which writes the section below this header and removes the fragments, and sets
`HYDRANOS_VERSION` in the same commit. A build made between two releases adds
the fragments not yet released to the page it serves, as a `## Unreleased`
section; this file never holds one.

## v4.15.1 -- a torrent the store fails to read at startup is kept

### Changed

- A release candidate (`vX.Y.Z-rc.N`) can be published without touching what
  everyone else gets: it is marked as a pre-release on GitHub, `latest` stays on
  the newest release of `main` (the image and `hydranos-update` alike), and it
  takes none of the 10 places kept for the images and downloads of releases.

### Fixed

- A torrent whose metainfo the store failed to read at startup was taken for
  one without metainfo: the read error was not logged, it stayed out of its engine until
  the next start, and its store row could then be removed as an orphan. The
  read is now tried again, once at once and once after the other torrents, a
  failure is logged, and the row of a torrent that could not be loaded is kept.

## v4.15.0 -- a second security pass, faster transfers with distant peers, encrypted connections on less CPU, graduate between engines of the same mode

### Security

- An HTTP error, or a page that is not an announce, now counts against the
  tracker URL that was asked, not against its whole host and port: the other
  torrents of that tracker keep announcing. A tracker whose own URL keeps
  failing, or that does not answer at all, is still set aside.

- Masking the secrets of a tracker address in an announce error is done in one
  pass over the message, whose size no longer depends on how many parameters
  the address has. A tracker address over 8 KiB in a torrent is ignored.

- Taking the addresses out of a long tracker message now takes time in
  proportion to its length.

- A tracker answer without `complete` and `incomplete` leaves the swarm counts
  of the torrent unknown. It read as 0 seeds and 0 leechers, which a workflow
  could match. The same goes for a scrape answer.

- A tracker that refuses a torrent, or answers with an HTTP error, is asked again
  after half an hour (five minutes for a race still downloading), or its own
  interval if shorter, even when another tracker of the torrent states a shorter
  one. It was asked at every pass, up to once a minute. A forced re-announce, the
  retries of an unregistered race and `retry in` are unchanged.

- `GET /api/benchmark/range` with an infinite `end` returned every sample ever
  taken. It is bounded like any other window.

- `POST /api/settings` applies the rules on changing the API key to every
  spelling of the key the config editor accepts, and checks them again on the
  edited file.

- `POST /api/import/check-paths` answers a path outside the folders the node may
  name like one that does not exist.

- The qBittorrent import no longer repeats the answer of a server that refuses
  the login, only its status. It refuses an address with a `?` or a `#`, and
  does not follow a redirect to another host.

- Resetting the settings keeps `tls_cert` and `tls_key`, `trusted_proxies`,
  `allowed_hosts`, `announce_cleartext_passkey = "refuse"`,
  `dns_no_host_fallback = true`, `private_files = true` and
  `exit_probe = false`. The answer names, under `reset`, every setting that went
  back to the template.

- An open event stream or log tail ends when the session or the API key that
  opened it is revoked. It used to run on until the client left.

- An API connection whose client takes nothing of its response for ten minutes
  is closed and gives its place back. A slow reader and a quiet event stream
  are not affected. One address (an IPv6 /64) holds at most 512 of the 1024
  places, and a request body has to keep up the minimum rate all along.

- The check for "the same torrent under the same names" reads a torrent's file
  list exactly as the engine does.

- `rand` is updated to 0.8.8 and `lru` to 0.16.3, versions that fix two upstream soundness advisories (GHSA-cq8v-f236-94qc, GHSA-rhfx-m35p-ff5j). Hydranos did not use the affected paths.

- A DHT `find_node` search now sends at most 1000 requests, reads at most 32
  nodes from one reply, and at most four routing table buckets are refreshed at
  once. The torrents' own lookups keep their share of the traffic.

- A node of the DHT routing table is now judged only by what the host at its own
  address does.

- Setting the system clock forward no longer adds the jump to the seeding time
  of the torrents that were seeding.

- One value of the wrong type in an engine's own `[engine.session]` block no
  longer makes the whole block ignored, its `bind_interface` included. Only that
  key is left out, and the log names it. When it is a key that decides how the
  engine leaves (interface, proxy, tunnel, `enable_ipv6`, `allow_direct`), the
  engine is kept off the network until the file is corrected. `POST
  /api/settings` refuses such a value.

- Bringing a torrent here from a node adds it only when the `.torrent` the node
  sent has the info hash that was asked for.

- The answers of a node to the torrent lists are read up to 16 MiB instead of
  1 GiB, and its selection list (Ctrl+A on a filter) up to 256 MiB, about
  two million torrents, without building a JSON tree of it.

- The check that refuses a loopback address for a node reads the host exactly as
  the HTTP client does.

- A node that enrols at the address of an already declared node, with another
  certificate or with none, is refused and its token is kept. When two stored
  nodes share an address, the one declared first says which certificate is
  expected there.

- A node's engine whose full name would read as another declared node is shown
  with a leading `/`, and its rows take no action.

- An I2P destination is now kept under one spelling, rebuilt from its bytes, so
  a tracker or a peer stays reachable whichever spelling it was learnt from.

- On an I2P engine, tracker names are resolved before the peers' waiting ones, so
  announces do not wait behind peers.

- `packaging/install.sh` now creates `/etc/hydranos/default.toml` and sets its
  mode as the `hydranos` account, which owns that folder, instead of as root.
  A config that is not that account's own file is left as it is, with a
  message.

- A block list URL that answers with something that holds no address range (an
  error page, an empty body) is a failed load: the IP filter keeps the last
  copy. It used to take the answer as an empty list. A local list file you
  emptied yourself is still accepted.

- The download of an IP filter list from a public host no longer follows a
  redirect to an internal address, and a list of more than 5,000,000 entries is
  refused.

- The IP filter keeps the last copy of each downloaded list in
  `<data_dir>/ipfilter-cache` and applies it at startup, before the download. A
  source that fails to load is tried again after a minute, then at growing
  intervals up to an hour, instead of after `refresh_hours`.

- An existing log file readable by other users is brought to mode 0600 before a first-run setup
  code is written in it. Once the admin account exists, its mode is left alone as before.

- A magnet whose tracker URL holds a key is no longer looked up in the DHT
  whatever the shape of the key: digits only, hex letters, a long run of
  letters, or a short one in a parameter named like a key (`passkey`, `authkey`,
  `torrent_pass`...).

- A magnet now looks for its metadata under a peer id of its own, and the
  torrent it becomes keeps that id and its announce `key`. Until now every
  magnet used the engine's id, which tied them together, and a tracker saw two
  clients for one torrent. After a restart, a magnet still waiting takes a new
  id.

- The MCP tool `add_torrent` cleans the torrent name it returns, like the other
  tools do.

- The MCP tools `torrent_detail` and `torrent_files` clean the names, paths and
  error messages they return, like the list does. Direction marks and invisible
  tag characters are now removed too, in every tool.

- The last pieces of a download no longer wait for peers that send them below
  4 KiB/s: after 2 minutes another peer is asked too, and a piece taken back
  from a stalled peer is offered to the others first.

- The peers of one torrent can no longer fill its engine's dial queue. Once the
  queue is half full, a torrent adds at most 200 tracker peers a minute, and the
  last quarter is kept from DHT, LSD and PEX peers. The surplus is dropped and
  comes back with the next announce; a queue with room takes every peer as
  before.

- The download memory is shared between peer addresses: one address (a /56 in
  IPv6) may use up to three quarters of it when nobody else needs it, and
  leaves the last quarter to the others. A block that does not match the
  request no longer counts as an answer to it.

- Incoming uTP and TCP connections in their handshake are counted apart, each
  with its own places. A private address, which several peers may share behind a
  port mapping or a relay, may hold up to half of them instead of 32.

- Deciding whether a peer has something to offer no longer goes through every
  piece of the torrent at each message it sends.

- Incoming connections from IPv6 are also limited per /56 and per /48, on top
  of the existing limit per /64.

- Bad pieces and bans are held against an IPv6 /64 instead of a single address.

- Under a download cap, the blocks a peer was asked for and will not send (it
  chokes us, refuses them, stalls or leaves) are given back to the cap: the
  other peers no longer wait for them.

- A peer connection now ends once the peer has taken no byte of what is written
  to it for 2 minutes, so removing or pausing a torrent always closes its
  connections. Only time without progress counts: a slow peer that keeps
  reading is not affected.

- The race drain and the share limits wait for the minimum seeding time of every
  tracker a torrent lists, not only the first. A private torrent that lists one
  tracker with no `announce_min_seed_hours` is protected, as with a single
  tracker; the undeclared backup trackers of a public one change nothing.

- An `announce_min_seed_hours` too large to count in seconds is never served,
  where it could read as already served.

- What a feed writes in an article is kept within bounds: 4 KiB for a title, an author or a
  category, 16 KiB for a description, 8 KiB for a page link, and at most 10,000 articles per
  reading. An article whose torrent link is over 64 KiB is left out.

- An article's link is judged by the address its feed was actually read from: a feed read from a
  public address stays public for its links, whatever its name resolves to later. A feed whose
  name moves from a public address to an internal one is judged anew after a restart.

- The share limits and the download queue do nothing on a pass where the
  database cannot be read in full. A torrent's exemption from the limits, or a
  stop made by hand, was read as absent when the read failed. A torrent
  whose own limits cannot be read is exempt; the others keep theirs.

- Reading a torrent or a magnet's metadata no longer copies a folder's name
  without bound for every file below it. A name longer than any filesystem
  holds (over 1023 bytes), or a file list whose paths pass 128 MiB in all, is
  refused when the torrent is added. A torrent already held keeps loading.

- A torrent that gives the same key twice inside an entry of its file list is
  refused when it is added, as one that repeats a key of its info dict already
  was. A torrent already held keeps loading.

- A `tracker id` over 1 KiB is ignored instead of being kept and sent back in
  every later announce.

- A tracker's refusal is kept to its first 500 characters, cut between two
  words, and its control characters are escaped, over HTTP, UDP and in a scrape.

- A tracker scrape, over HTTP or UDP, leaves from the same address family as the
  announces: IPv4 only when the engine has `enable_ipv6 = false`, and whatever
  `announce_ip_modes` says for that tracker.

- The `data-on-*` attributes that stand for the page's buttons call only the
  functions listed by name in `inline-handlers.js`, those the page's own buttons
  use.

- Incognito left the tracker's host readable in an error that names it outside
  a URL, such as a failed DNS lookup: in a torrent's trackers, the Trackers
  tab, its error samples and the lists. It is masked to the name its row shows.

- A torrent row from another node of the fleet is now held to its types (a
  known state, text only in the text fields), and the State cell, a peer's
  port, the race timeline, the tunnel figures and two error messages are drawn
  as text.

- The Settings page escapes the id of each field, like the rest of the row.

- The web seed address of each file is built when its request goes out, instead
  of all of a piece's addresses at once, and a `url-list` entry over 4 KiB is
  ignored.

- Windows: the uTP and DHT sockets skip a datagram longer than their read
  buffer and go on.

- A WireGuard `Address` wider than /16 (/48 in IPv6) is added without the route to its network, so
  it no longer changes the host's main routing table. Ordinary addresses are added as before.

- A `for` condition under a `not` ("none of: seeding for 7 days") no longer
  matches while the condition is true and its duration is only not known yet.
  It matches when the condition is false, or when the age of the torrent or of
  the tag proves the duration has not been reached.

- A workflow that deletes torrents whose files are missing keeps them when the
  disk the files were on is not mounted, was never recorded, or is part of a
  FUSE pool (mergerfs): the files must be proven deleted.
  The link scan records the disk of the files it finds when nothing else has.
- `data_missing` of a torrent the link scan has not measured yet is unknown, as
  documented, and no longer reads as `false`.

- A workflow no longer acts on a torrent whose tags, category or pause state
  could not be read from the database: the torrent is left out, or the whole
  pass is refused and says so in the activity. The check made just before a
  delete refuses it too when it cannot read the torrent.

### Added

- A piece is checked against its hash before it is sent, when nothing says it
  is good: the torrent was added without a check, or the file's size or date
  changed since. Each piece is read once, the result is kept across restarts.
  A piece that does not match is not sent: the torrent goes in error, with the
  piece's number, until a recheck. `[daemon] verify_on_upload = false` turns it
  off. After the update, pieces already on disk are checked as peers ask for
  them; a full recheck does it in one go.

- A piece that is lost (a recheck finds it bad, a file is gone or unreadable) is
  now announced to the peers that speak BEP 54 `lt_donthave`, instead of leaving
  them to ask for it and be refused. They are told again when it is back. The
  same message from a peer is read: the piece is asked of somebody else. Public
  torrents only, as a private one offers no extension.

- A private torrent set to seed only, and still incomplete, now tells its peers
  it is a partial seed (BEP 21 `upload_only`), as public ones already did.

- The "graduate" action of a workflow can name the engine it moves the torrent
  to, including one of the same mode: from a hoard engine to a second one, or
  from a race engine to another. Without an engine, it goes to the engine of
  the other mode, as before.

### Changed

- The API also answers, with nothing to configure, under names ending in `.home`,
  `.localdomain` and `.ts.net` (Tailscale), as it already did for `.local`, `.lan`,
  `.home.arpa` and `.internal`. Any other domain name, a router's `*.fritz.box`
  included, still goes in `[daemon] allowed_hosts`.

- `/api/v2/sync/maindata` of the qBittorrent-compatible API costs much less
  CPU: the torrents are written straight to the answer instead of being
  gathered in one JSON object first. The answer is the same.

- The qBittorrent listing (`/api/v2/torrents/info`) costs much less CPU: each
  torrent is read straight into its row instead of through two intermediate
  JSON objects, and only the page asked for is written out. The answer is the
  same.

- A move to another disk keeps the files' dates.

- **An encrypted peer connection costs less than half the CPU it did to
  open.** The padding of the handshake is read in a few reads instead of one
  per byte, and its two key calculations run where they are needed, on
  arithmetic written for the one size they use.

- The limit on simultaneous key calculations for incoming encrypted
  connections is gone: each one now takes a fraction of a millisecond.

- Downloading from a peer that is far away is faster. At most 32 blocks were
  asked of a peer at a time, which held one 50 ms away to about 10 MB/s
  whatever its line. The number now follows what the peer delivers, up to what
  it says it accepts and 2000 blocks at most (500 when the engine has less than
  2 GB of download memory). A torrent with pieces under 1 MiB stops earlier, as
  one peer is still asked for at most 32 pieces at a time. A slow peer, or one
  that does not say, is still asked for 32 blocks.

- Uploading to a peer that is far away is faster. On a public torrent it was
  told it could keep 250 requests waiting with us, which bounds what one 50 ms
  away can take. It is now told 2000, as other clients do, and that many are
  kept when an upload limit makes them wait.

- On a private torrent, peers are now sent the extension handshake, as
  qBittorrent and Transmission send theirs: the client's name and port, and how
  many requests it takes. It offers no peer exchange, hole punching or metadata,
  so peers still come from the tracker only. Between two Hydranos 50 ms apart, a
  private torrent with 4 MiB pieces downloads at about 175 MB/s instead of 10.

- The encryption of peer connections (RC4) is about twice as fast on a block, for the same bytes on the wire and the same memory per connection.

- On Linux, a block served by zero-copy (sendfile) now leaves with its 13-byte header instead of after it, in a packet of its own: less CPU and fewer packets per block.

- Data read from disk for a peer goes straight into the buffer it is served from, instead of into a zeroed one that was then copied. Serving peers that cannot use zero-copy (encrypted, uTP, ZFS) costs less CPU.

- "Remove + delete files" in the torrent menu now always asks for confirmation
  and says how many torrents it is about. It used to ask above 500 torrents
  only. Removing a torrent and keeping its files works as before.

### Fixed

- Each address family of a dual-stack announce keeps its own schedule: its own
  events, interval, `min interval`, `retry in` and `Retry-After`. Both families
  used to share one, so the IPv6 half came back at the IPv4 pace. A family the
  tracker has not registered (no AAAA record, no IPv6 route) is never sent
  alone: it goes with the other one, at its time, even when that one was told
  to wait before it could register.
- A 429 on one address family is kept on that family when the other answered,
  instead of being dropped with no wait, and the scheduler slows down for that
  tracker.
- A `completed` a tracker refused is no longer sent again before the wait it asked
  for (`retry in`, `Retry-After`) has passed.

- After a refusal, a 429 or a timeout inside a tracker's interval, a torrent is
  announced again when that tracker expects it (the interval of its last
  accepted answer) instead of 30 minutes later.

- A tracker that gives each torrent its own announce URL is set aside again when
  its server is down (502, 503, 504, or 520 to 524): five torrents told so, on five URLs with
  no success in between, pause it for ten minutes. Each URL was counted alone, so
  every torrent kept announcing. One URL, or one torrent, that fails this way
  does not pause the tracker for the others.

- A torrent reads `dead` in `tracker_error_class` only when no address family of
  a tracker says otherwise: IPv4 unreachable and IPv6 "unregistered" reads
  `unreachable`, so a workflow that deletes on `dead` leaves it alone. An IPv6
  half that never connected does not count, and neither does a family that is
  no longer announced.
- A `udp://` tracker whose name does not resolve is classed `unreachable`, not
  `other`.

- A `Retry-After` given as an HTTP date is honoured; only a number of seconds
  was.

- An announce a tracker holds back for coming too soon (a warning, no peers and
  both counts at zero) no longer shows the torrent with no seeder and no
  leecher until the next answer: the counts of the last real answer stay.

- `[daemon] allowed_hosts` written as a single string (`allowed_hosts = "hydra.example.net"`)
  stopped the daemon at startup with a TOML type error. One name is now read as a
  list of one, and the 403 for an unknown host gives the exact line to write:
  `allowed_hosts = ["hydra.example.net"]`.

- A bulk start or stop sent to one engine no longer changes the saved state of
  the copies other engines hold, and its `failed` count is right for a torrent
  held twice. When the store refuses the write the answer is a 500 and nothing
  is started or stopped.

- A category field that was `null` or of the wrong type (`save_path`,
  `graduate_to`, `transit`, `min_free_bytes`...), or a category made without a
  `save_path`, reset the whole category and answered success. A wrong type is
  now a 400, `null` clears an optional field alone, and editing one category no
  longer resets another whose stored entry lacks a field.

- `POST /api/network/mode` refuses a body that is not a JSON object. An empty or
  cut one counted as a save, and confirmed the network mode.

- Resetting the settings when the config file does not parse keeps the API key,
  the login, the data folder and the folder lists, taken from the running
  configuration.

- `POST /api/{hoard,race}/torrents/:hash/tags` with a body that names no list of
  tags cleared every tag and answered success. It is now a 400; an empty list
  still clears them.

- Adding or removing a tag through the qBittorrent API or a workflow, on a
  torrent held by several engines, wrote the tags of one copy over the others. A
  tag set on one copy only, such as one a rule spares it for, is now kept.

- A setting the daemon refuses at startup (a negative `memory_alert_mb`, an
  unreadable `node_trusted_networks`, `trusted_proxies` or
  `[network.interface_dns]` entry) is refused when it is saved, instead of
  stopping the next start.

- A peer's request for a small piece of an incomplete torrent could put the
  whole torrent in error, when the 128 KiB read around it reached a file not
  created yet. Only held pieces are read around a request now, and only the
  bytes a request asks for can put a torrent in error.

- A torrent added with `skip_checking` that a recheck then found incomplete
  became a complete seed again after a stop and a start, or once its disk was
  back. It stays the download the recheck made it, web seeds, DHT searches and
  quick saves included, and its start is checked against other torrents' files
  like any download's.

- Saving another setting of the Network tab no longer replaces, in the config
  file, an engine's network key that could not be read. The file keeps what its
  owner wrote, the engine stays off the network until the key is corrected, and
  the tab names the engine and the key. Picking an interface for the engine
  still corrects its `bind_interface`.

- Moving a torrent to a node: a piece the node could not prove it holds is now
  asked for again, on every pass and across restarts, until the node proves
  it. The local copy was dropped as soon as one later random sample happened
  to miss the damaged pieces.

- Moving a torrent to a node waits for a move or a graduation of its files on
  this node to end before it drops the local copy. It could end as failed, or as
  done with the local copy still seeding.

- Moves to several nodes are followed side by side: a node that is slow to
  answer, or lists very many engines, no longer holds up the moves to the
  others or the 6-hour limit of its own.

- An import from qBittorrent or Transmission keeps the date each torrent was
  added there, and the date it completed when its data is trusted complete.
  Every imported torrent used to carry the date of the import. Workflow
  conditions on a torrent's age now see its real age: check such rules before
  importing an old library. Torrents already imported keep the date they have.

- A move or a graduation is refused when a file the torrent had data in is not
  there, for instance because its disk is not mounted, instead of ending as
  done with nothing moved. One picked up after a restart puts the torrent back
  and names the file.

- A graduation or tracker move cancelled just before a restart stays cancelled: it used to start
  again as if nobody had stopped it.

- A torrent added on the same files while a move or a graduation is under way
  keeps them: every copy is made before any original goes, and the originals
  only go if no other torrent reads them by then. A graduation to another disk
  now frees the source at its end, not file by file.

- A move or a graduation is given up, originals kept, when another torrent
  names the same files at the destination with other content, even one added
  while the files are copied. A graduation cancelled across a restart removes
  what it had copied before it.

- The race drain counts the graduations still queued or being copied as space
  on its way out: it no longer picks, or deletes, more torrents at each check
  until the first copy ends. A torrent with a file missing from the disk is
  reported instead of being queued again at each check.

- The files of a torrent being moved still count as its own while it is in no
  engine: a torrent of the same names and other content is set apart. A move
  that is given up never replaces a file that appeared at the source since; the
  torrent then comes back stopped, to be checked.

- Moving one copy of a torrent held by several engines no longer rewrites the
  folder recorded for the other copies.

- A move or a graduation is also refused when the destination holds a file
  under the name of one the torrent has not downloaded yet.

- Removing a torrent whose files are being moved is refused until the move
  ends, instead of being acknowledged and leaving it seeding without a row.

- A move to another disk is given up, with the source intact, when the torrent
  received data while its files were being copied.

- A move to another name of the same folder (a symbolic link, a second mount),
  picked up after a crash, no longer removes the files.

- A move given up after a restart no longer removes copies that a cross-seed
  added at the destination reads.

- Magnets already given up are no longer read again every two seconds; they stay listed until they
  are retried or removed.

- With an upload or download limit set, a connection could go quiet with
  requests still waiting, until the other side sent something. The waiting
  blocks now go out when their turn comes.

- The messages a peer packed behind its handshake when opening an encrypted
  connection (extended handshake, bitfield...) were dropped without a word.
  They are now read like any other.

- An encrypted connection no longer pauses in the middle of a block when the
  peer reads slowly and sends nothing meanwhile.

- A peer we dialled over an encrypted connection could announce up to 65,535
  bytes of handshake padding and have us set that much aside and read it all.
  More than the 512 bytes the protocol allows is now refused on its length, as
  it already was on incoming connections.

- The qBittorrent routes that change every torrent (`addTags`, `removeTags`, `deleteTags`,
  `setCategory`, pause, resume, `setForceStart` with `hashes=all`) write 10,000 torrents at a
  time and let other requests through in between; each packet is applied whole or not at all.
  Deleting many tags reads the catalogue once instead of once per tag.

- `sync/maindata`, and `torrents/info` without a category or hashes, take one of the two places the
  native lists without a `limit` already share, and wait for one when both are taken.
  `torrents/count` counts without building the list.

- The race drain no longer removes a torrent whose files cannot be reached (its
  disk is not mounted). It stays, is counted as stuck, and the log names its
  category. Files deleted from a disk that is mounted are treated as before
  when Hydranos had recorded the disk they were on.

- The race drain leaves a torrent whose graduation failed in the last six
  hours for last: the other torrents go first, and it no longer keeps the
  volume full on its own by being copied again at each check.

- The race drain deletes nothing when its low watermark is only in reach if
  graduations that have just failed succeed.

- `POST /api/drain/now` without a volume skips the volumes whose drain is turned
  off. Naming the volume still drains it.

- The race drain and the transit sweep no longer remove, or graduate, a download
  that is not finished or a torrent being checked. If only unfinished downloads
  keep a volume over its low watermark, it stays there: the Race tab, the
  drain history and the log say so.

- The race drain skips a volume whose own policy or quota cannot be read, and
  says so in the log, instead of following the global default. It also skips
  the pass when it cannot read which graduations are under way. Editing one
  mark of a volume whose saved policy cannot be read is refused: send all three.

- `POST /api/announce/min-seed` refuses a body with neither `hours` nor `clear`.
  It was saved as 0 hours, which lets the torrents of that tracker be removed.

- A torrent far behind its own rate cap no longer delays the other torrents of
  a capped engine or client: its bytes are booked there at once, not at the end
  of its own queue.

- The inactivity share limit is measured on time that went by: a system clock set forward no longer stops or removes a seed that was active a moment ago.

- Two torrents saved in one folder by two different paths (a symbolic link, a
  second mount, another case on a volume that ignores it) are now known to
  read the same files: removing one with its files keeps those the other reads,
  and an add or a move takes the other into account.

- A request that fails while reading the store no longer makes every later read fail until the
  restart.

- Removing a torrent with its files no longer deletes a file that holds data
  when the .torrent lists it with a length of zero. The engine never writes
  such a file, so it was not the torrent's; an empty one still goes.

- After a file of a torrent was renamed, a new torrent using the old name could
  write its data into the renamed file until the next restart. It now gets a
  file of its own.

- Torrents saved in a folder typed with a slash at the end (`/downloads/tv/`,
  as a category folder may be) are now seen as being in that folder when
  another torrent is added, moved or removed there: removing one with its files
  keeps the files the others read. Torrents already stored that way are covered.

- Deleting tags looks for the torrents wearing them in an index, not in the
  table that holds every .torrent file.

- A torrent that lists two files with data under the same path is refused when
  it is added: it used to read as complete with the wrong content on disk. A
  torrent already held keeps loading.

- A v2 torrent already held whose piece layers are missing or false no longer has
  its whole metainfo read again, and an error logged, for every piece of a check.

- A v2 torrent whose piece layers are missing or do not match its files is
  refused when it is added, instead of being taken and never passing a check.

- The RSS feed and tracker editor requests encode the id they put in their
  address, as the others do.

- The folder list under a path field (Add Torrent, category form) could
  reappear after you left the field and stay over every other tab until a
  reload. A listing that arrives after the list was closed is now dropped.

- An action on a Ctrl+A with rows taken out sent the count of the whole filter
  as the count confirmed, so as many torrents that had joined the filter since
  went through without the "the filter now matches" question. It sends the
  count shown.

- A Ctrl+A in the hoard list whose count came back after another row was
  picked, or after the actions menu was opened, replaced that selection with
  the whole filter: "Remove + delete files" under a menu that said "1 torrent
  selected" could then apply to every torrent of the filter. A later gesture
  now wins over a Ctrl+A still waiting for its count, and an open menu closes
  when Ctrl+A changes the selection.
- Remove, Stop, Start, Set location, Limit rate, Share limits and the .torrent
  export act on what was selected when they opened their question, not on what
  is selected when it is answered.

- Under a low download cap, a web seed no longer makes peers wait minutes for
  their next block, long enough to lose the pieces they had started. A piece is
  paid for before it is asked of the mirror, half a second's worth at a time.

- Web seeds obey the download caps (client, engine and torrent). They ignored
  them: with a cap set, a torrent fed by a mirror downloads more slowly than
  before, at the rate asked for.

- Under a download cap, a web seed that failed midway was charged for all it had
  been asked, and the torrent went on paying after it was paused or removed. The
  bytes received are what counts, and a stopped torrent pays no more.

- A tracker list that cannot be fetched is not asked for again for 10 minutes when there is a copy
  to use, for a minute otherwise, and a webhook receiver that failed three tries is left alone for
  a minute: a workflow pass no longer waits for the same dead host once per torrent. A torrent
  added or finished meanwhile waits up to 10 minutes for the receiver or the list; a scheduled
  workflow reports the action as failed and tries again at its next pass.

## v4.14.0 -- a wide security pass, HTTPS for the web interface, swarm sizes from the DHT, experimental I2P engines

### Security

- Removing many started torrents at once could send a burst of `stopped`
  announces to a tracker that was down or had asked us to wait. A departure now
  skips a tracker the engine's circuit breaker has set aside or that is still
  under its `Retry-After`, sends at most 8 at a time to one tracker, and never
  waits past the stop budget. Departures of I2P engines have a pool of their
  own, so their long waits no longer hold up the others.

- One tracker's short `interval` brought the whole torrent back on its cadence
  and re-announced every other tracker of the torrent at that pace, even
  though each had asked for a longer wait (and a UDP tracker has no `min
  interval` to hold it back). Each tracker is now left alone for its own
  `interval` after it answers; a person's forced re-announce, the events owed
  and a change of announced port still reach every tracker at once.

- A tracker's failure reason or warning that quotes back a short or letters-only
  key from the announce address is now masked in the journal and in the error
  shown for the torrent. The pieces masked follow the tracker address rule
  (everything but `announce` and `scrape` in the path, and the query values),
  not a minimum length of twelve characters.

- New opt-in setting `[daemon] allowed_hosts`. When it is set, a request whose
  `Host` is not listed, not an IP address, not `localhost` and not the host of
  `public_url` is refused with 403. Absent, nothing changes. A single warning
  is now logged at start when the API listens beyond this machine over plain
  HTTP while `/metrics` or the detail of `/health` answer without a key.

- A web session without the API key no longer changes the credentials on its
  own. Changing the admin password then needs the current one
  (`old_password`), and the settings route refuses to write `[daemon] api_key`
  or `[auth]` for such a session. A caller holding the API key is unchanged.

- The cross-origin check on cookie writes now also compares the scheme when the
  deployment's is known (the proxy's `X-Forwarded-Proto`, or the scheme of
  `public_url` for a request sent to that authority). With no scheme known it
  behaves as before. Host names are compared in lower case without a trailing
  dot or a default port.

- Deleting a torrent with its files now holds its folder while it works out
  which files another torrent still reads, as adding a torrent already does.
  A torrent added at the same time is either seen and its files kept, or waits
  until the delete is done.

- Refreshing the exit address (`?refresh=1`) now measures at most once every 10
  seconds, and a link from another website no longer triggers it.

- "Remove trackers" on a `.torrent` download only removed the announce URLs: web
  seed URLs, the comment and other fields that can name your account or server
  stayed in the file. They are now removed too; the info hash is unchanged.

- The check that keeps fetches off internal addresses now also covers IPv6
  forms that carry an internal IPv4 address (NAT64, 6to4, Teredo,
  IPv4-compatible), site-local IPv6 and `0.0.0.0/8`.

- An IP-filter list that fails to download is logged with its URL masked. The
  account and PIN often carried in those URLs went into the log in full.

- Many wrong passwords sent at the same moment were all checked before the
  failed-login block could apply. One address now has its logins checked one at
  a time, so a burst gets the same five tries as any other.

- A web page you visited could send wrong passwords to your Hydranos and lock
  you out of signing in. Logins sent by a page of another origin are now
  refused; scripts and the *arr apps are not affected.

- Failed logins are now also counted per IPv6 /48, on top of the per-/64 count,
  with a higher ceiling (20 failures in 15 minutes, against 5 for a /64), so a
  routed prefix no longer gives every /64 of it a fresh budget. IPv4 is
  unchanged.

- A login with a wrong username now takes as long as one with a wrong
  password. The difference in response time told a stranger the admin's
  username.

- The MCP tools now cut torrent names, tracker and torrent error messages and
  log lines to a bounded length and replace control characters and line breaks
  with a space, and the server instructions say that such text is data, never
  instructions.

- The network check no longer follows a redirect from an `echo_url` named in
  the request, and no longer repeats any of that service's reply in its
  answer. The echo service from the configuration is asked and quoted as
  before.

- `hydranos reset-password` and `hash-password` took the password only as an
  argument, where other users of the machine and the shell history can read it.
  With `-`, or no password, they now ask for it or read it from standard input;
  passing it as an argument still works.

- Resetting the settings on an install whose kill switch was armed now writes
  `[daemon] kill_switch = true` into the reset file, so the daemon's own
  requests stay off the network instead of falling back to the default route
  when the network mode returns to direct. The answer of the reset says so. An
  install in direct mode with the switch off is reset exactly as before.

- The qBittorrent session cookie now carries `Secure` when the login arrived
  over https (a proxy sending `X-Forwarded-Proto: https`, or a request to the
  host of an https `[daemon] public_url`); plain-HTTP logins are unchanged. A
  session now also ends seven days after it was created, however often it is
  used, on top of the idle hour; a client logs in again.

- `GET /api/settings` masks agent tokens, webhook URLs and Radarr and Sonarr
  keys left over from 3.x, and the password in `gluetun_url`, `public_url`,
  `exit_probe_url`, `radarr_url` and `sonarr_url`.
- `GET /api/network/mode` masks the password in `gluetun_url`.

- The backup a settings reset writes (`<config>.bak-reset-*`) is now readable
  by the daemon's user only. It holds the API key, the password hash and proxy
  credentials, and was created world-readable. Backups already there are
  restricted at the next start.

- A tracker list, and the answers read from qBittorrent during an import, are
  read up to a fixed size. A server that kept sending could exhaust the
  daemon's memory.

- A zip uploaded for a Transmission import stayed unpacked in the data folder
  for good, readable by other local users, passkeys included. It is now written
  for its owner only, and removed once the import has nothing left to retry, or
  at the next upload. Only a folder named `transmission-` and digits is
  removed: a config you copied into the import folder yourself is left alone.
- A `.torrent` or `.resume` file over 64 MB in an imported Transmission folder is
  skipped instead of being read into memory.

- The list routes called without a `limit` build the whole list in memory, and
  several at once could multiply that. Two such requests are now built at a
  time; the others wait their turn and are all answered. A request with a
  `limit` is not held.

- The workflow that prunes old release downloads could be started by hand with
  `keep` set to 0, removing the files of every release. It now keeps at least
  five, and only the repository owner can delete from a manual run.

- The release and image workflows no longer build with a write token in reach:
  the build jobs are read-only and hand their archives and image over as
  artifacts to a separate publishing job, which compiles and runs nothing.
  The Windows assembler (NASM), `cargo-llvm-cov` and `cargo-fuzz` are installed
  at a named version. The pin check now refuses an unversioned install and a
  write-token job that builds.

- CI now checks that the two vendored crates in `third_party/` are the
  upstream release (by its pinned sha256) plus the patches `PROVENANCE.md`
  lists, and audits the fuzz workspace's `Cargo.lock` like the engine's. The
  fuzz lock moves to the patched releases of `url`, `serde_json`, `cookie`,
  `quinn-udp` and `anyhow`.

- The DHT now answers each source address at most 30 queries in a burst, then 10 a second; the excess gets no reply. The table of sources is bounded in memory. Our own lookups are not limited.

- Addresses that other DHT nodes list as nodes or peers are now ignored when they are unusable (port 0, multicast, broadcast, reserved), and so are local and private-network addresses unless the node that listed them is on a private network itself.

- The DHT peer store now forgets peers that have not announced for 30 minutes,
  keeps at most 100 peers per info hash (the oldest makes room) and answers a
  `get_peers` with at most the 50 most recent. It used to keep announced peers
  for good and answer with all of them.

- The DHT routing table keeps one node per IP address, and drops a node that
  answers under another id than the one it was listed with (it is also no longer
  offered an announce). Each DHT query to a node found by a lookup is now sent
  once instead of twice.

- With `preallocate` on, the space a torrent still has to reserve is now compared with the free space before anything is reserved. A set that does not fit fails with the same "not enough space to reserve" error, and the files that would have fit are no longer left reserved. The option stays opt-in and nothing else about it changes.

- The check that compares a piece with a file already on disk, before writing
  over it, took any failure to look at the file for "the file is not there" and
  remembered that answer. Only a file that is really absent is now written
  without the comparison; any other failure compares, and is not remembered.

- On Windows, a data file reached through a junction or a link is opened only if
  its target is under the download roots, as on Linux and macOS, and the check
  is made on the file that was really opened. The Windows CI job now runs the
  tests for this and for sparse data files.

- On Windows, a data file the daemon creates without preallocation is now marked sparse, so a piece far into it leaves a hole instead of making NTFS write zeros over the whole gap first. A volume that refuses the mark is said once in the log and the file is written as before. With `preallocate` on nothing changes.

- On Windows, the tests that a new data file is marked sparse now run in the CI Windows job.

- During the first seconds after a start, before the check that tells a file
  another torrent names from the torrent's own was in place, a piece could be
  written into an existing file without being compared. Writes now wait for
  that check, then proceed or are refused as usual; nothing errors in between.

- Peer addresses from trackers and the DHT that no peer could be at (this
  machine, link-local, multicast, port 0) are no longer dialled. Local-network
  peers still are.

- A tracker's error text can no longer set a retry delay or disable the tracker
  for a torrent: only its `retry in` field and `Retry-After` header do.

- Hole-punch introductions made on a peer's behalf are now limited to ten a
  minute, both per peer asking and per peer being told to connect, and are
  refused when the asking peer's own address is not a public one.

- A stopped torrent, or one at its connection limit, no longer answers an
  encrypted incoming connection, so a stranger cannot learn that it is held.

- Peer exchange no longer passes loopback or local-network addresses to peers on
  the internet, and a host that connects to us is advertised on one port however
  many it claims.

- An unknown `[daemon] gluetun_verify` value is now read as `warn` instead of
  `off`: the exit is compared with gluetun's tunnel and said, never blocked.
  With `off`, the kill-switch line for an engine inside gluetun's network says
  the coverage is not verified.

- The enrolment command a controller gives now names its own release, and
  `install.sh` refuses to install a release older than the one already on the
  machine unless `--force` is given (the way back after a bad release).

- A graduation to another engine now looks at each destination file again
  just before it moves onto it. A file that has appeared there since the plan
  was checked is left untouched: the graduation is refused and the torrent goes
  back to its source engine as before.

- A move of a torrent's data no longer writes over, renames onto or deletes a
  file that appeared at its destination after the move was planned: each file
  is checked again just before it is copied or renamed, a file that is not the
  torrent's own refuses the move and stays untouched, and a failed copy removes
  only the file it created.

- A magnet link's `x.pe` peer hints are now filtered like peers learned from other peers: loopback, link-local, multicast and port 0 addresses are no longer dialled, and a repeated hint counts once.
- Removing or restarting a magnet now stops the resolution that was running for it, which could otherwise keep going and overwrite the new one's result.

- A magnet whose tracker URL carries a passkey, as private trackers' links do, is no longer looked up in the DHT while its metadata is being fetched: that sent the info hash of a private torrent to strangers. Such a magnet finds its peers through its trackers only.

- The tracker addresses the MCP `torrent_detail` tool hands to a model are now
  masked by a dedicated rule: only the host and the path words `announce` and
  `scrape` stay, every other path segment is replaced, whatever its length or
  characters.

- With `dns_no_host_fallback` in effect, an engine pinned to an interface that Hydranos did not set up no longer looks the DHT bootstrap routers up through the host's DNS. Its DHT does not bootstrap unless that interface has a DNS server configured.

- Replies from the router, the IP echo services and the release check are read
  up to a fixed size, so an oversized one can no longer exhaust the daemon's
  memory.

- Saving a network mode that takes the WireGuard tunnels down no longer lets the still-running engines look tracker names up through the host's DNS. Those lookups now fail until the restart.

- A mistyped WireGuard private or preshared key is no longer quoted in the log
  or in the tunnel's error shown by the API.

- The WireGuard tunnels to remove are read from `wireguard/managed.list`, and
  any routing table written there had its rules deleted. A line naming a table
  or a device Hydranos does not create is now ignored, with a warning.

- Answers from a fleet node are now read within a size cap (16 MiB for JSON
  answers, 128 MiB for a fetched `.torrent`, 1 GiB for a relayed listing)
  instead of being held whole whatever their size. An answer past the cap is
  refused with an error that says so.

- A fleet node declared over plain `http://` is now refused unless its host is
  loopback or inside one of your WireGuard networks: declaring it, opening it,
  and every call to it (status, listings, adds, moves, key rotation) answer with
  a message instead of sending its API key or a .torrent, and a move no longer
  trusts what such a node says. A node already stored that way stays in the list
  and says why it is refused; to use it, declare it again over `https://` or
  reach it through a WireGuard network.

- At start, a warning now names each fleet node declared over cleartext
  `http://` whose host is neither loopback nor inside a managed WireGuard
  network, since its API key and the torrents sent to it cross the network
  unencrypted. Nothing is refused and no setting changes.

- A move to a node (`POST /api/selection/handoff` with `then: "remove"`) now deletes the local copy only once the node has proven it holds the data, by hashing a few randomly chosen pieces read from its disk with a fresh nonce (`POST /api/torrents/:info_hash/proof`) that this side checks against its own copy; a node of an older version, without that route, therefore keeps the local copy, and the move ends at its deadline.

- A node enrolled with `install.sh` now answers over `https://` with a certificate
  it makes for itself (ten years; the key stays readable by its owner alone; the
  script needs `openssl` and stops with what to do when it is missing) and
  registers with the SHA-256 fingerprint of that certificate. The controller
  keeps the fingerprint with the node and calls it with that certificate and no
  other: no public certificate and no other self-signed one is accepted. The
  Nodes page and `GET /api/nodes` show the fingerprint. A fleet node on a plain
  LAN is therefore no longer refused, and nothing has to be configured. A node
  enrolled over `https://` with a fingerprint is never moved back to `http://`,
  and an `https://` node cannot register without a fingerprint.
- The first contact can be in clear: when `--register-to` is `http://`, the
  fingerprint the script sends is readable and replaceable by a machine on the
  path. The script prints the fingerprint it sends and says so; compare it with
  the one the Nodes page shows for the node. An `https://` `--register-to`
  avoids the doubt.
- A node that changes its certificate is called again by declaring the new
  fingerprint through the API (`PATCH /api/nodes/<name>`
  with `{"fingerprint": "<new>"}`, which needs the API key; it is checked against
  the node before it is saved). A node already declared over `https://` with a
  public certificate and no fingerprint is called as before; one declared over
  `http://` follows the cleartext rule (refused outside loopback, the managed
  WireGuard networks and `node_trusted_networks`). Re-running `install.sh` on an
  existing node adds the certificate to its config and restarts it; then
  declare its `https://` address and fingerprint on the controller (the same
  `PATCH`, with `url` and `fingerprint`).

- A node address is read the way the HTTP client reads it (decimal, hexadecimal and short IPv4 forms, the IPv6 form of an IPv4 address) before it is judged as this machine's own loopback, at declaration, registration and editing; the cleartext check reads addresses the same way.

- Calls from this controller to a fleet node now follow a redirect only when it
  stays on the same host, and never from HTTPS to plain HTTP. Any other
  redirect is returned as the answer instead of being followed, so a node's API
  key is only ever sent to the host it was declared for. The "test a node"
  route also refuses a loopback address, like declaring a node does.

- The bans and bad-piece counts held against peers that sent corrupt data are
  no longer wiped when a torrent completes: they are kept for 24 hours, in a
  table bounded at 4096 addresses, so a recheck that reopens the download does
  not start from a clean slate.

- Pieces that failed their hash and came from one peer alone are now counted per
  address across its connections, so a peer that reconnects after each one is
  cut off and banned like one that stays connected.

- With the choker on, a peer that never said it was interested stayed
  unchoked outside every slot. The choker now chokes such peers on its next
  pass, and a block is served only to an interested peer while the choker
  rations a seeding torrent's upload. Nothing changes with the choker off.

- Each torrent now presents its own peer id, to its trackers and in every peer
  handshake, instead of one id shared by all the torrents of the engine. The
  id keeps the client's prefix (`-HY` and the version) and is kept in the
  torrent's saved state, so a torrent stays the same peer across restarts and
  engine moves. On an engine with several bindings, a torrent presents the
  same id on all of them. A torrent added before this version takes its own
  id at the first restart on this version, from the `started` that restart
  sends anyway: no extra announce. Nothing to do.

- Once more than three quarters of the global budget of inbound handshakes is
  in use, one source may hold at most 4 of them instead of 32. The whole
  inbound handshake now also shares a single 30 s deadline instead of 30 s per
  step. Nothing is refused under normal load.

- Failed inbound handshakes (an encrypted handshake that does not complete, a
  refused PROXY v2 header) no longer write one warning each: they are counted
  and summed up in one line per minute, with the detail at debug level.

- Inbound MSE handshakes now share a global limit (twice the number of cores)
  on concurrent Diffie-Hellman computations; beyond it they wait within the
  handshake deadline instead of computing. No handshake is refused for it.

- An encrypted (MSE) handshake is now dropped when the peer's Diffie-Hellman
  public key is 0, 1, p-1 or not below p. Such a key made the shared secret
  predictable, so the stream could be read by someone on the path.

- Peers learned from PEX now go through the torrent's swarm dial quota like
  those from the DHT and LAN discovery, and an address on a private network
  is taken only from a peer that is on one itself.

- A panic in one task holding the piece picker or the store no longer turns the
  next lock into a second panic: a session's cleanup on drop goes through a
  poisoned picker lock, and the store's lock keeps answering (its unfinished
  transaction is rolled back). The health probe still reports the poison.

- A `trusted_proxies` entry written as an IPv4-mapped range
  (`::ffff:192.0.2.0/120`) never matched a v4 source. It is now read as the v4
  range (a prefix below 96 is refused). The Network tab's PROXY-v2 card has a
  "Trusted proxies" box for the option: empty removes the key (it is never
  written as `[]`), and a save that leaves the box alone keeps the file as it is.

- When the table that tracks sources of unknown-info_hash handshakes is full,
  the oldest entry now makes room for a new source, which keeps being counted.

- The port mapping asked the gateway of a later default route when the first one, a tunnel's, had none, so the request could go to the local network instead of through the tunnel. The first default route now decides, and without a gateway no mapping is attempted.

- The port forward asked of the home router (UPnP or NAT-PMP) is now removed when the daemon stops or an engine changes its listen port. It used to stay open for up to an hour.

- A NAT-PMP reply is accepted only from the gateway that was asked, with the
  right version, opcode and internal port, and a lease never longer than the
  one requested. A forged datagram could fake a mapping, make trackers be told
  a port nobody opened, or stop the lease from ever being renewed.

- The UPnP port-mapping request no longer follows HTTP redirects. A device on
  the LAN that answered the router search could redirect it to any address and
  have the daemon POST there.

- The link of an RSS article is now judged by the address of its feed, not by
  its own: a feed on a public host can no longer make the client fetch a
  `.torrent` from an address of the machine or its LAN. A feed on an internal
  host (a Prowlarr by its Docker name) keeps its internal links.

- An `http://` RSS feed URL or article link that carries a key now follows
  `announce_cleartext_passkey` like a tracker's announce URL: `refuse` skips it
  with an error, `warn` (the default) logs one line per host and fetches as
  before, `allow` is silent.

- `bench.db`, which keeps the addresses and client names of race peers, is now readable by the daemon's user only, even with `private_files` off. An existing one is restricted at the next start.

- Removing a torrent with its data (the delete route, the qBittorrent shim, a workflow, the race drain) now deletes only the files that lie under the download roots, judged by their resolved folder: a file outside them, or in the daemon's own folders, is left on disk, said in the log and in the workflow's activity, and not counted as freed by the drain. A data file that is a link still goes, never what it points to.

- The config file, the store `hydra.db` (with its `-wal`/`-shm`/`-journal`) and
  the per-engine resume records are now created readable by their owner only
  (0600) on Unix, and ones an earlier run left with wider permissions are
  restricted at startup (the config and the store) or when the records are
  loaded. They hold the API key, the password hash and the announce URLs, so
  this no longer depends on `private_files`, which still decides the rest. A
  backup tool, script or monitor that read these files as another user loses
  access: run it as the daemon's user, or use the daemon's own export. The
  image's first-run config is seeded 0600 as well.

- The per-engine state database (`state.db` and its `-wal`/`-shm` files) is now
  created readable by its owner only (0600) on Unix, and one an earlier run left
  with wider permissions is restricted at startup. It holds the announce URLs of
  the torrents, so this no longer depends on `private_files`. A backup tool or
  script that read these files as another user loses access: run it as the
  daemon's user, or copy the database through the daemon's own backup.

- A `.torrent` made of millions of tiny nested values could make the daemon allocate gigabytes of memory when it was added. Decoding now stops at four million values and the document is refused.

- Removing a torrent together with its files now deletes only the files that
  carry at least one piece the torrent verified (plus its empty files). A file
  the torrent only names, and never verified, stays on the disk, and the
  removal logs how many were kept. A torrent added with skip_checking counts
  all its pieces as verified.

- A torrent whose `private` flag was a number other than 1, or was given twice with a 0 last, was treated as public: it now counts as private, so it stays off the DHT and peer exchange.
- Adding a `.torrent` whose info dict gives the name, the files, the piece data or the private flag twice is now refused, since other clients may read it as a different torrent.

- The tracker announce `key` is now a SHA-1 of a 128-bit per-process secret, the peer id and the info hash, instead of a 32-bit FNV that could be reversed. It stays stable for the process and per torrent, as before.

- `announce_cleartext_passkey` now covers `udp://` trackers, which send the
  announce URL's path unencrypted too: with `refuse`, a UDP tracker whose URL
  carries a passkey, or would receive your configured one, is no longer
  contacted. The default `warn` logs it.

- A scrape answer now updates only the torrents that were asked about. A
  tracker could list any other info hash and overwrite the seed and leech
  counts that rules read for that torrent.

- A tracker's warning message is cut to 256 characters, with control
  characters escaped, before it is logged. A tracker could send up to 1 MiB of
  anything with every announce.

- Links in the Changelog tab are limited to http(s) and relative addresses, and
  quotes are escaped. A crafted entry could run script in the web UI.

- Incognito mode now masks the tracker name in a torrent's Trackers list, and
  its tooltip, which showed the full announce URL with the passkey.

- A link carrying `#key=...` could silently replace the API key saved in your
  browser. The interface now asks before replacing a saved key with another one.

- On Linux, `hydranos-update` (even with `--check`) ran whatever file named
  `hydranos` was in `--dir`, the current folder by default, to ask its version.
  It no longer runs one that another account owns or can write to, and reports
  the installed version as unknown.
  A file that is missing is never run either. A file or folder a group other
  than root's can write to is refused too, even when that group is the
  caller's own, since it may be one that others share, like `users`.
  When it cannot ask, because of that, it stops with a message instead of
  installing again on every run, unless `--tag` names the release.

- When the proxy the engine uses (`announce_proxy`, the peer SOCKS5 proxy or the
  environment one) is on a local address (loopback, private, or a name with no
  dot) and `webseed_allow_internal` is off, a webseed mirror or a redirect given
  by a name is no longer followed; one line per host says so. Mirrors written as
  an address keep the check they had, and a remote proxy changes nothing. To use
  such a mirror anyway, set `webseed_allow_internal = true`.

- Behind a proxy the webseed guard against internal addresses judges mirrors
  and redirects as written, since the proxy resolves names. The
  `webseed_allow_internal` documentation now says so, and the client logs it
  once at startup when it is proxied and the guard is on.

- Webseed errors name a mirror by its host only, so a key carried in its URL no
  longer reaches the log. Redirects no longer send that URL on as the referrer.

- A WireGuard tunnel whose address another interface already holds is now reported as degraded, with the reason, on the network page and in the API, instead of covered.

- Workflows: just before a `delete` action, the torrent's facts are read again and the rule is judged again on them (with the same record of `for` conditions as the pass). A torrent that no longer matches is skipped and the pass report says so (`stale_skipped`, and a "skipped" line in the workflow activity).

- Workflows: a `for` condition no longer counts the time the daemon was stopped. When a pass comes after a gap longer than twice the workflow's interval (at least 10 minutes), the dates of its record move forward by the gap minus one interval: what was already earned is kept, the downtime is not credited. The time of each workflow's last pass is kept in the database; seeding time is unchanged.

- A tracker list fetched by the "add trackers" workflow action from a public host
  can no longer add trackers at URLs that name `localhost` or a private network address (written in full, short or as one number; a DNS name is not resolved), and no
  list adds more than 8 URLs for the same host. A list hosted on your own
  network can still name local trackers.

- A torrent name can no longer mention a channel or disguise a link in a
  workflow webhook's message. `@everyone`, `<!channel>` and markdown links are
  defused and long names are cut; `torrent.name` is sent unchanged.

- A workflow webhook that points at a host on the internet can no longer be
  redirected to an internal address. A webhook that names a LAN host itself
  works as before.

### Added

- `tracker_refuse_internal` (default `true`): no announce, scrape or magnet
  lookup goes to a tracker whose URL writes a loopback, private or link-local
  address (or `localhost`). If a tracker of yours is on your LAN, set
  `tracker_refuse_internal = false`. A public torrent that announces to such an
  address is logged once, whatever the setting.

- New `[daemon] tls_cert` and `tls_key` (paths of a PEM certificate chain and a
  PEM private key): when both are set the API answers https on its port, so the
  key, the password and the session cookie no longer cross the network in clear.
  Absent, the API stays plain http, with the same start-up warning as before.
  A path that cannot be read, a certificate without its key or a key that is not
  the certificate's stops the daemon at start with the reason, instead of
  serving http. With https on, a client that still calls `http://` on that port
  gets no answer.

- Estimate the size of a torrent's swarm from the DHT (BEP 33). A torrent whose peers come
  from the DHT no longer shows 0: the panel gets "DHT swarm seeds / leechers (estimate)", and
  the Seeds / Leechers columns show the estimate with an asterisk (`1225*`, `≥7800*` when the
  filter is full) where no tracker has answered with a count. The estimate is display only: the
  tracker figures, the workflow rules, the qBittorrent API and the sorting stay on the trackers'
  counts. Once a search has found its nodes, the eight closest are asked for their filters in
  separate queries, only for a torrent no tracker has counted, at most every 10
  minutes per torrent and 60 a minute for the whole engine; the peer search itself is unchanged.

- Add experimental I2P-only Race/Hoard engines through an external SAM 3.1 router,
  with tracker and peer transport under one destination, persistent network
  separation and no direct Internet fallback. Destinations are transient; restart
  after router loss. I2P magnets, RSS targets, cross-node transfers, DHT, PEX and UDP
  trackers are unsupported. See `docs/I2P.md` for setup and limits.

- New option `trusted_proxies` (a list of addresses or CIDR ranges, IPv4 and
  IPv6) for the PROXY v2 listener. When it is set, only those sources are
  believed as a relay: the private ranges and `proxy_v2_trusted_sources` no
  longer count, and an empty list trusts none. When it is absent nothing
  changes. An entry that is not an address or a range is refused when the
  config is loaded. The peer address a header declares must now be a usable
  one (a real port, not unspecified, multicast or broadcast), or the
  connection is refused.

- WebUI: persist a default add folder per local engine, show it in the Add form and use it for files, drops, paths and magnets without a category or explicit folder. Keep category placement server-side and explicit paths first. Reject control characters and preserve quoted paths across edits; status reads defaults without rebuilding sessions. Default-folder actions name their engine and stay hidden without one; the engine list refreshes on opening Add Torrent.

- Show physical storage volumes beside the Hoard engine tabs, with unavailable-first ordering, low-free-space priority, a 90% warning and responsive +N expansion. Add the authenticated storage-volumes API without scanning torrents, skip uncreated category folders and keep unavailable roots explicit. Measurements use parallel per-path 3-second probes and a shared 5-second cache; refresh only while Hoard is open. An existing empty mountpoint after unmount reports the parent filesystem, as documented. Namespace storage probe keys separately from engine resume probes; document separate ZFS datasets and btrfs subvolumes.

- New workflow condition `shared_blocks` ("blocks shared with another file
  (reflink)"): true when one of the torrent's files shares disk blocks with
  another file, as a copy made with `cp --reflink` does on btrfs and XFS. Such a
  file keeps a single name, so `external_links` cannot see it. It is an option:
  nothing changes for a workflow that does not use it, and `external_links`,
  `freeable_bytes` and the check made just before a deletion are unchanged.
  The link scan measures it with one pass per file, only on btrfs and XFS, and
  only while an enabled workflow uses the condition: otherwise no file is opened
  for it and the scan is the plain `stat` it was. When a workflow adds it, the
  scan starts measuring at its next cycle, and until a torrent has been measured
  the value is unknown. A workflow that uses it also measures again right before
  it deletes, and refuses if the files now share blocks or cannot be measured.
  Limits: the filesystem does not say whose clone it is, so clones made by
  Hydranos itself or between cross-seeds count as shared; on btrfs with
  snapshots almost every file reads as shared. Where blocks cannot be measured (ZFS, tmpfs and other filesystems),
  or until the scan has measured a torrent, the value is unknown and this
  condition is never true: `= true`, `= false`, `!= true` and a `not` around
  them all fail to match. `/api/status` `storage` gains `cloned_files` and
  `clone_unmeasurable_files`.

### Changed

- `/metrics` and the detail of `/health` (uptime, store, engines, problems) now
  need the API key by default. Without it `/health` still answers the status
  word and the version with the same status code, so a Docker or Kubernetes
  healthcheck keeps working. A Prometheus scrape must send `X-Api-Key` (or
  `?apikey=` with `api_key_in_query = true`); to keep the old behaviour, set
  `metrics_require_key = false` and `health_detail_requires_key = false` under
  `[daemon]`.

- The API now answers only under a `Host` it knows: an IP address, `localhost`,
  a name without a dot (a container name such as `hydra-go`), a name ending in
  `.local`, `.lan`, `.home.arpa` or `.internal`, the host of `public_url` and the
  names in `[daemon] allowed_hosts`. Any other name, on every route including the
  qBittorrent shim, gets a 403 that says which name to add. If you reach Hydranos
  by a public domain name, put it in `allowed_hosts` (or in `public_url`).

- `[daemon] gluetun_verify` now defaults to `warn` (it was `off`): in gluetun
  mode the exit address is compared with gluetun's tunnel at startup and a
  mismatch is said in the log and on the Network tab, nothing is blocked. To
  keep the old behaviour, set `gluetun_verify = "off"`; to keep engines off the
  network on a mismatch, set `"block"`.

- A new system-mode node install (`install.sh`, root, no docker) now runs the
  daemon as the `hydranos` account in a systemd sandbox: no new privileges, a
  read-only system, no access to `/home`, a private `/tmp`, and only the
  capabilities it uses. It can write in `--dir` only; to keep downloads in
  another folder, pass `--rw-path <folder>` at install time, or add
  `ReadWritePaths=<folder>` with `systemctl edit hydranos`. An install that
  already exists is not touched: one that runs as root stays root, and one
  without a sandbox keeps its unit. To move an existing install to the
  `hydranos` account, run `install.sh --migrate-user` (the older
  `--drop-root` does the same): it checks that the account can reach the
  data folder and changes nothing else.

- New `[daemon] node_trusted_networks` (a list of addresses or CIDR ranges, empty
  by default): a fleet node declared over plain `http://` on one of these
  networks is no longer refused, for a WireGuard or Tailscale network you run
  yourself or a LAN you control. A value that is not an address or a CIDR stops
  the daemon at start and names the setting. The refusal message now says so.
- A node that enrols itself (`install.sh`) over plain `http://` outside loopback,
  the WireGuard networks Hydranos manages and `node_trusted_networks` is now
  refused by the controller with the reason, before the enrolment token is
  spent, and the script shows that reason and exits with an error instead of
  saying the node is in the fleet. Run the same command again once the address
  is fixed.

- `max_unknown_infohash_per_ip` now defaults to 20 (it was 0, no limit): a
  source that names more than 20 info_hashes we do not have in a minute is
  ignored for ten minutes. A config that sets the key keeps its value; set it to
  0 to turn the limit off.

- Saving many torrents at once (the hourly seeding time, the first save after
  an upgrade) no longer holds up adding, removing or editing a torrent until
  it is done.

- The top of the Benchmark tab is more compact: one table with a row per engine
  (upload, download, peers, torrents; an engine that counts no torrent is dimmed),
  and Disk, Read cache and Announces as one framed line each beside it, so the
  figures use the width of the screen. Percentages show one decimal, the read
  cache budget stays on the line of its size, and "not measured yet" is said once.
  The new labels are translated in French.

### Fixed

- Removing or rewriting a tracker URL on a torrent left the session that
  tracker held open: it never heard `stopped`, because the announcer only walks
  the current list. A tracker dropped by an edit while it held our `started` is
  now told `stopped` once, on the torrent's next pass, or with its departure if
  the torrent leaves first.

- Pausing a torrent and resuming it before the announcer had sent the queued
  `stopped` opened a new announce session: the bytes moved since the last
  announce and a `completed` still owed were never reported, and the tracker
  heard a second `started`. The session now goes on when the departure was
  never taken, and a new one opens only when it was.

- Removing many started torrents at once sent every `stopped` announce to the
  trackers at the same moment. At most 16 are now in flight at a time, the
  others wait their turn, and each one is still sent.

- Pausing, resuming, tagging, categorising or force-starting many torrents
  through the qBittorrent API wrote them one by one, which could freeze a large
  library for minutes. Each action is now saved in one go.

- A reply to a BEP 33 DHT scrape no longer polls unrelated requests waiting for their own wakeup. The node combines the filters as they arrive.

- Two engines holding the same torrent in different folders no longer serve each other's data from the read cache, and data cached before a torrent is moved, renamed or rechecked is no longer served. Peers could receive pieces that failed their hash check.

- A container given `NET_ADMIN` or `SYS_ADMIN` whose `PUID` matched an account
  of the image (33, 65534...) ran in that account's group instead of `PGID`. It
  now runs as `PUID:PGID`, with or without the capabilities.

- Dead ports listed on a tracker's host no longer pause announces to that
  tracker on its real port.

- An encrypted incoming connection is refused unless it sends a BitTorrent
  handshake for the torrent it asked for. A missing or garbled one was accepted
  as a peer with an empty ID.

- A second connection from the same address and port now closes one of the two,
  instead of leaving a hidden connection that held a slot but was missing from
  the peer list.

- A finished piece is no longer requested again while it is being checked and
  written to disk, so the end of a download no longer fetches pieces twice.

- A seeding torrent now waits five minutes before connecting again to another
  seed whose connection just ended, instead of redialling every seed the DHT
  lists about once a minute. A peer that still wants pieces is dialled again at
  once, and so is every peer of a torrent that is stopped, removed or no longer
  complete.

- The engine now tells a peer it is no longer interested once it holds every
  piece that peer has, so the peer can give its upload slot to someone else.

- `install.sh` decides whether the new node's sandbox hides `/home` by where each
  `--rw-path` really is, not by how it was written: a download folder given as a
  link to a folder under `/home` or `/root` now keeps it reachable, like the folder
  itself would.

- Two jobs queued in the same second for torrents whose hashes start alike no
  longer get the same id. The second one was dropped without an error and never
  ran.

- A magnet whose metadata turned out to be a v2-only torrent was added under a different info hash than the magnet's. It is now left as failed, with a message asking for the .torrent file.

- Engines using the same interface and proxy now share one exit measurement per pass, so a failed request cannot leave them showing conflicting results. Hydranos retries once if neither address family answers.

- The tunnel DNS cache keeps at most 4096 answers, dropping expired ones first.
  It grew by one entry for every tracker host name ever resolved.

- An encrypted outgoing connection now refuses a reply that carries our own
  peer id or another info hash, as the plaintext one already did. A tracker
  handing us our own address could otherwise connect an engine to itself.

- The encrypted (MSE) handshake now offers and accepts RC4 only. A peer that
  answered with the plaintext method, or with a method that was never offered,
  used to leave a connection that the engine still wrapped in RC4 on its side;
  the handshake is now refused with a clear error, on both the dialled and the
  incoming side.

- An RSS feed whose `.torrent` downloads were slow or never answered held up
  every other feed: their articles waited for it, and no feed was fetched again
  until it was done. Each feed's rules now run on their own.

- An edit made while a torrent downloads (rate limit, download order,
  seed-only, trackers, save path, file rename) saved the resume record from the
  live bitfield without first syncing the pieces written since the last sweep.
  The files are now synced first, as in a sweep or a completion, and a file
  that will not sync stops being counted as held before the record is built.

- The in-memory queue of changed torrents kept for the list view stops growing
  past 100 000 entries. A setup driven only through the qBittorrent API never
  asks for that list, so the queue grew for as long as the daemon ran.

- A magnet that is being resolved now announces `started` once to each of its
  trackers per attempt, instead of again every round, and says `stopped` when
  the attempt ends, whether it resolved, failed, timed out or was forgotten.

- The torrent detail panel shows real Avg Download and Avg Upload figures instead of a constant 0: upload over the time since the torrent was added, download over the time it took to complete. The qBittorrent API reports the same averages.

## v4.13.0 -- links and folders kept inside the download roots, graduate in workflows, a Config tab that no longer freezes

### Security

- A local IP-filter source is read only from a folder the daemon allows: the download roots, or the `ipfilter/` folder under the data folder, which is meant for list files. A path anywhere else, one that does not exist and one that cannot be read all get the same status, "cannot read this file", with no count; the cause goes to the log. A list kept outside those folders is no longer loaded: move it to `<data_dir>/ipfilter/`.

- In rescue mode, the status and setup answers that need no key name the store without saying where it lives. The repair, which wants the key, still reports the copy it made.

- A watched folder and the folder of a Transmission import follow the download roots, like a save folder or a listing: outside them (or holding the daemon's own files) the folder is refused with the same 403 and the same text whether it exists or not, and the Transmission import no longer tells apart a folder with no torrents in it from one that is not allowed. A watched folder saved earlier that now lies outside the roots is not scanned. An uploaded Transmission archive is still read from the folder it is unpacked into.

- A data file that is reached through a symbolic link (the file itself or a folder above it) is checked when its descriptor is opened: the link is resolved and its target has to lie under `[daemon] download_roots` (with no list, outside the config, data and engine state folders), the same rule as for any folder the API names. Data reached through a link to somewhere allowed, such as cross-seeding in `symlink` mode, keeps opening, reading and writing as before; a link to anywhere else is refused with a reason in the log and the torrent errors. A link that leads nowhere is refused too, and a file the engine creates is created with `create_new`, which a link put in its place cannot redirect. On Unix, once the file is open, its path is resolved again and the descriptor is compared (device and inode) to what the path names, so a link put in place meanwhile is caught; a file this call created and that is refused is removed again while it is still empty. The comparison made before a piece is written into a file that another torrent or hardlink shares goes through the same check. Folders that a download has to create are checked the same way before they are made. So is a file opened again to be synced to disk: if it is refused, the pieces written to it since the last sync are no longer counted as held. The check runs each time a file is opened, never per block. On Windows links are followed as before.

- Removing a torrent with its data no longer follows a link while it tidies the empty folders left behind: a link in the tree is left alone and nothing behind it is touched.

- A torrent of several files whose `name` is empty is refused at the add, since it would make the download folder itself the torrent's folder; a torrent already added stays readable and keeps seeding.

- The store repair of rescue mode keeps at most two copies of the database instead of one more for every repair: the oldest, from before any repair, and the one made before this repair, which replaces the ones in between once it is complete.

- Removing with its data a torrent of several files whose `name` is empty, held since before such a torrent was refused at the add, no longer tidies the whole download folder: its own files go, then the folders those files named if they are left empty. The save path and every other folder stay, and the tree is not walked.

- A name from a `.torrent` that Windows cannot write faithfully (a device name such as `CON`, `NUL`, `COM1` or `LPT1`, with or without an extension; `:` or another character Windows forbids, which includes a stream suffix like `name:stream`; a trailing dot or space) is refused when a torrent is added on Windows, with a message naming the problem; a torrent already added stays readable. On Linux and macOS those are valid names and are taken as they are: nothing is renamed, silently or otherwise.

- The web interface page is served with a Content-Security-Policy that no longer allows inline script: `script-src 'self'` replaces `'self' 'unsafe-inline'`, and `connect-src 'self'` limits requests to the daemon's own origin. The theme choice and the buttons' handlers moved out of the page into `theme-init.js` and `inline-handlers.js`; buttons now carry `data-on-click` (and `-change`, `-input`, `-keydown`, `-contextmenu`) calls that the latter runs, only against functions the interface itself defines. Styles are unchanged (`style-src` is not set). The API key is still kept in the browser's `localStorage`; clients of the API are unaffected.

- `hydranos-update` finds the daemon's config where the installers put it (`/etc/hydranos`, `/opt/hydranos`, the user's config folder), not only beside the binaries, so its requests follow the proxy, the tunnel and the kill switch on those installs too; the Windows tray names the config the daemon runs on. **When no config is found, when several are, or when the file cannot be read, it now sends nothing and says so**: pass `--config <file>`, or `--no-config` to use the machine's default route. The config belongs to the service account, so run it with `sudo` on a packaged install.

- A webseed address with no host, such as `http://`, is refused.

### Added

- `[network.interface_dns]` gives DNS servers to an interface managed outside Hydranos, for the engines bound to it, for example `vpn0 = ["10.0.0.1"]`. Names are resolved through that interface and never by the host's DNS, even when the interface is absent at startup. Restart to apply.

- The exit-IP badge opens a panel with, for each engine, the way out it is set to use (VPN, proxy, interface or direct route) beside the IPv4 and IPv6 addresses measured. The path is what the configuration says: it proves neither that peers can connect in nor that nothing leaks.

- Sort the Trackers table by tracker, torrent count, status, passkey, minimum seed time, announce mode or recent errors, with browser persistence, keyboard controls and accessible sort direction.

- A workflow action `graduate` (`{"type":"graduate","to":"<category>","allow_breaking_hardlinks":false}`) moves a torrent's data to the engine of the other mode, into the category named, and files it there: "when a race torrent has done its course, hoard it and keep seeding". It queues the job the graduate route queues, after the same checks (unsafe path, files another torrent reads, hardlinks unless the box is ticked, free space), never inside the pass. A torrent already in the category is left alone; a category that does not exist, that is of the same mode as the engine holding the torrent, or that files into an engine this node does not run is refused for that torrent, with the reason, in the activity. A pass that graduates queues at most 20 graduations, and tries at most 200: a graduation that is refused (hardlinks without the box, space, a folder outside the roots...) takes none of the 20 places, is `failed` in the activity with its reason, and the pass goes on to the next match, so refused torrents at the head of the order cannot block the rule. When a limit leaves matches unreached the report says `capped`, and the next pass takes them as the queued ones finish. A dry run and the preview list the matches without trying them. The editor offers it as "move to the other engine (graduate)".

### Changed

- The launch notice about an empty `download_roots` now says what the rule leaves out: the configuration folder, the data folder and an engine's state folder, not only the configuration folder. The translated texts follow, so their lookup keys are the new English sentence.

- A new system-mode install made by `install.sh` runs the daemon as a `hydranos` account instead of root. **That account can only write in its own folder (`--dir`, `/opt/hydranos` by default): a download folder elsewhere has to be given to it** (`chown -R hydranos: <folder>`). An existing install that runs as root stays so unless `--drop-root` is passed, and the same then applies to its download folders. A `--dir` that is not Hydranos's own folder is refused. The unit keeps `CAP_NET_ADMIN` for managed WireGuard and `CAP_NET_BIND_SERVICE` for ports below 1024.

- Tracker alerts name the engine concerned and keep the most severe one, whatever the order of the engines: a tracker can answer one engine while another cannot reach it. Timeouts, DNS errors and refused connections read as a short sentence, and the detail keeps the original message without its URL.

- The figures at the top of the Hoard tab now follow the engine picked in the
  tabs, and add up every hoard engine on "All". Ratio, Announced and Avg Share
  are recomputed from their totals rather than summed. The line of numbers
  under the tabs is gone, the strip says it. `GET /api/engines` gives each
  engine a `figures` object with the parts those figures are made of.

- A workflow action `set_category` (a label, which moves nothing) is now refused where it would put a torrent in a category of the other mode than the engine that holds it: it used to leave a race torrent labelled hoard, with its data on the race disk, with no warning. A workflow whose condition limits it to one engine (`engine is X`, alone or among the conditions that must all hold) is refused when it is saved, and `POST /api/workflows/preview` refuses it too, with the way out: the `graduate` action. It can still be saved switched off. A workflow that may reach both engines is judged torrent by torrent as it runs: for a torrent of the other mode the action fails, with the same reason in the activity, and the label is not written; the others are done. A workflow stored before this that does it fails the same way, torrent by torrent, instead of mislabelling. `GET /api/workflows` gives each workflow a `problem` (the reason it cannot run as written -- a body that no longer compiles, or such a label -- or `null`), which the Workflows tab shows beside it, and a pass that cannot compile leaves a `pass` / `failed` line in the activity. A label inside the mode, or for a category that does not exist, is unchanged.

### Fixed

- Opening the Config tab on a large library could freeze the whole interface and the API: the duplicate-data figures were counted while holding the database every request needs, for over a minute and a half at a million torrents, and each reload queued another count. They are now counted in the background, one count at a time, without holding the database. Torrents that were removed no longer count as duplicates, so the figures can drop a lot. `GET /api/dedup/stats` answers `"pending": true` while the first count runs.

- `/api/fs/browse` (the save-path picker) read a folder whole, however many entries it held, and the listings (`/api/fs/list`, `getDirectoryContent`) were bounded only by an entry count. Both now also stop after 3 seconds and answer what they have, marked `"truncated": true` (the picker returns at most 10 000 folders), and at most four listings are read at once (a fifth that waits more than 5 seconds for its turn gets 503), so a folder of hundreds of thousands of entries on a slow disk can no longer hold up the rest of the API. The qBittorrent shim keeps refusing a listing that is not whole.

- Adding a magnet from Sonarr or Radarr through the qBittorrent API was refused with a bare 400 and nothing in the log. Their client sends a link with no file as a urlencoded form (`application/x-www-form-urlencoded`), and `/api/v2/torrents/add` only read multipart. It now reads both. Every 400 of that route is also logged as a `warn` with its reason and the names of the fields received, never their values.

- Sonarr and Radarr no longer import a torrent while Hydranos moves its files to another folder: the qBittorrent API reports it as `moving` until the move is done, as qBittorrent does, which they treat as still downloading. It read as seeding, and they hardlinked the files from the folder being emptied.

- A `hashes` value too short to name one torrent could select another one. A hash is now resolved only from at least 6 hex digits that match exactly one torrent; anything else matches nothing.

- `serde_json` raised from 1.0.149 to 1.0.157, which answers RUSTSEC-2026-0649.

- The exit address of an engine allowed to use a direct route (`allow_direct`) is measured even when the kill switch blocks the daemon's own default route. A blocked engine is still never probed, and turning `exit_probe` off stops these requests too.

- An address added to the IP filter or banned while it was connecting could stay connected until the list changed again. A session now checks its peer against the list as it starts.

- A peer whose `-TR` peer id held a multi-byte character in its version made the session task panic. Such an id is now treated as following no convention.

- A tracker that refuses for a reason waiting cannot change -- an invalid passkey, a client it does not allow, a disabled account -- no longer gets the race registration retries. Those retries (every 5 s for up to 6 minutes, about 72 announces per torrent) are for a tracker that has not registered a new upload yet; a refusal that will not change was getting them too. A torrent "unregistered", "not registered", "not found" or "unknown" keeps them, whatever else the message names, and so does any refusal not recognised as permanent.

- What a backup tracker answers -- a 429, a timeout, its latency -- is now charged to that tracker. It was charged to the torrent's first tracker, whose announce limit shrank for another host's slowness; a pass that never reached the first tracker still counted against it.

- With one address family refusing for another reason and the other answering 404, a torrent was classed `dead`, which a delete rule acts on. `dead` now needs the tracker's own `failure reason` saying so; a bare 404 is `unreachable`, in the rules and in the torrent list alike.

- A tracker error is classed from the message alone, no longer from words or numbers in the announce URL it quotes: a DNS failure on a URL holding `passkey` was taken for an authentication error.

- On the Daylight theme, the right-click menu, the dialogs, the network paths panel and the result banner of the Timeline tab were dark with dark text, hard to read. They now take the theme's colours, like the rest of the page.

- Moves and graduations queued together now share the free space of the volume they land on. Each one checked the disk as if it were alone, so a script queuing many graduations to the same pool saw all of the free space every time and overflowed it halfway through the copies. A copy is now refused with `reason: "space"` (and `reserved_bytes`, what the moves already queued to that volume will still write) when it does not fit beside them. The check is the one every route shares: the graduate route, the category move, the location move. The check and the queuing of the job (with the room it reserves) now happen under one lock, so two requests arriving together can no longer both read the same free space and both be queued when only one of them fits.

- A rule such as `not(external_links > 0)` matched every torrent whose links had not been measured, so it could delete them. A condition on a value the torrent does not have (never happened, not measured, a tag not worn) now matches neither as written nor under `not`. A rule that counted on `not` to catch those torrents no longer does.

- A seeding-time or inactivity limit too large to count in seconds wrapped negative and was reached at once, stopping or removing the torrent. It is now never reached. `nan` sent with a qBittorrent add is ignored instead of becoming a limit of zero minutes.

## Unreleased -- fewer idle peer connections, and 11 KiB less memory for each one

### Fixed

- A seed-only torrent that was not complete kept every seed it was handed. A seed-only torrent never asks for a piece, so a peer that holds all of them has nothing to take from it and nothing to give it, and a complete torrent already dropped such a peer. But an incomplete seed-only torrent keeps the status `Downloading`, which the drop did not look at, so each one held every seed its trackers, the DHT and PEX returned, for as long as it ran: on a node with a few hundred of them, about 28,000 open connections that never moved a byte, which held about 750 MB. The drop now covers a seed-only torrent whatever it holds. A peer that is missing pieces is kept and served, and a torrent that downloads keeps its seeds.

### Changed

- A peer connection costs about 11 KiB less memory. Its read and write buffers started at 8 KiB each, whatever the connection did; they now start at 1 KiB and grow when a frame needs more, and the write buffer of a connection that sent a block through the buffered path (encrypted peers and uTP) is released once the block is out, instead of staying at 16 KiB for as long as the connection idles. Measured with the same 1,400 idle seeding connections: 26 KiB each before, 15 KiB after. A connection that moves data behaves as before.

## v4.12.0 -- download roots bound every path the API names, with race drain and endgame fixes

### Added

- A bulk action, "Replace announce URL", replaces one announce URL with another on every selected torrent of this node. Only that URL is changed; the rest of each tracker list is kept. A job error never repeats a tracker URL, since one can carry a passkey, and torrents held by another node are refused.

- With one torrent selected, "Copy passkey" copies the passkey of one of its trackers to the clipboard, picked by tracker host.

- A "Select all" button beside the filter count of the Race and Hoard lists, for a phone, which has no Ctrl+A. It selects what Ctrl+A would (on Hoard, every torrent the filters match, not only the rows on screen) and, once something is selected, reads "Clear selection (n)" and clears it. Beside it, while something is selected, an "Actions" button opens the menu a right-click on a row opens, which iOS offers no other way to reach (it fires no long-press context menu).

- Drop `.torrent` files anywhere on the WebUI to preview them and optionally override category placement with a local destination engine before adding. File uploads, server paths and magnets share the engine selector.

- Personalisation can select the page opened without an explicit visible URL tab, including Hoard. The browser-local preference respects hidden tabs and resets with personalisation.

- A notice at launch. `GET /api/notices` lists what the person should know about this install, computed from the daemon's state: `[{"id", "level", "title", "body"}]`. There is one for now: while `[daemon] download_roots` is empty, a warning (`download-roots-unset`) says that the API can name any folder except the configuration one, and that setting the list limits where torrents can be added, moved and listed. The WebUI shows what has not been acknowledged yet in a window with a "Got it" button, remembered per notice in the browser, so it does not come back, and it is gone anyway once the list is set. The daemon also logs one `warn` line at start while the list is empty, for installs driven by the API alone.

- Torrents can be born seed-only, so they can never download, even when added started: set `seed_only` on a category (every torrent added into it from then on, by any route: upload, magnet, qBittorrent API, RSS, watched folders, workflows) or send `seed_only=true` with one add (`/api/torrents/upload`, `/api/torrents/add`, `/api/v2/torrents/add`). The flag is set and saved before the torrent is registered, so there is no moment when it runs without it. A seed-only add ignores `skip_checking`/`seed_mode`: its data is always checked, and it serves only the pieces that pass. Setting it on a category does not change torrents already in it. Limit: an incomplete seed-only torrent is not credited by many private trackers (it never reports everything held) and stays incomplete until the flag is cleared. A magnet still fetches its metadata.

### Changed

- Duplicate-data statistics recognise existing hardlinks using the background file-identity index, and display cross-seed-tagged/category members separately. Different save folders are no longer presented as proof of duplicated disk usage. Missing, moved or stale measurements remain unknown; reflinks are not mistaken for proven disk waste. Existing links are recognised even with automatic deduplication Off.
- The notes of a GitHub release are now that version's section of this changelog, grouped as Added / Changed / Fixed, instead of the list of commits since the previous tag. A tag whose version has no section here, or an empty one, stops the release instead of publishing empty notes.
- **Recommended: set `[daemon] download_roots`** to the folders your torrents and categories use, then restart. Without it, the API may name any folder except the configuration folder, the data folder and an engine's state folder; with it, adds, moves and listings are limited to those roots.
- **Download roots.** Paths named through the API (a save path, a category's folder, a `.torrent` read by path, a move, a folder listing) are judged against one rule. Set the list in the config file, `[daemon] download_roots = ["/path/one", "/path/two"]`, and restart: it is read at startup, and no API route can write it (a settings reset keeps it). A non-empty list limits every such path to those folders (the data folder is never one of them). While it is empty (the default), any absolute path is allowed except what lies in the folder of the config file, in `[daemon] data_dir`, or in the state folder of an engine (where its `state.db` is), whether it is reached through a link, a `..` or a second mount of the same folder; a folder that contains one of those is refused as a destination (an add, a move, a category, the default save path), since a torrent's own root folder could then write inside it, but it can still be listed. There is no list of system folders, since it would differ from one install to the next. A fresh install can therefore add into any category folder and use the import wizard at once, and a graduation into a folder no torrent is saved in yet is queued.

### Security

- A save path named by an add (native add by file, URL or magnet, native upload, qBittorrent API add, agent endpoint) must be allowed by the download roots rule; otherwise the add is refused with a 403 (one text for every reason: the folder holds the daemon's own files, or lies outside `[daemon] download_roots`). A folder that does not exist yet is judged by its nearest existing parent, with links and `..` resolved first.
- Moving a torrent's data (`POST /api/{hoard,race}/torrents/:hash/location`, qBittorrent `setLocation`, the workflow move) is confined to the download roots like an add: one 403, the same text for every reason, checked before the destination is read. It used to accept any absolute folder.
- A torrent can no longer be placed or moved into a folder outside the download roots through a category stored before the check existed: every add (whoever names the folder, a stored category included) and every move or graduation job (category move, `graduate_to` target, location, the graduation worker) is judged at the one place that creates it. This keeps a listed root from being widened by a request.
- `torrent_path` on the native add is read only where the download roots rule allows, only a regular file within the size cap, off the async runtime, and every refusal gives the same 403, so the answer does not tell whether a path exists.
- `GET /api/fs/browse` and the qBittorrent `getDirectoryContent` list only what the download roots rule allows, with the same answer for every other path.
- Creating or editing a category (native or qBittorrent API) or setting the default save path through `setPreferences` with a folder outside the download roots is refused, so a request can no longer make another folder listable or addable. Categories and a default save path already stored are kept.

### Fixed

- Skip IPv6 uTP fallbacks on the IPv4 engine socket before dispatching a SYN. TCP attempts and IPv4 uTP remain available; incompatible peers no longer produce address-family errors or failed-uTP counts.

- A torrent added from outside the web interface (API, qBittorrent clients, RSS, watched folders) now shows up in the Race or Hoard list without reloading the page, even when a refresh of that list is already under way.
- Torrent detail drawers and their collapse control use theme surfaces and borders, fixing dark text on a hardcoded dark background in Daylight for both Hoard and Race.
- A download could stall for hours a few pieces from the end while hundreds of complete peers were connected. Each missing piece was reserved by a different slow peer trickling a few KiB/s, so no other peer was given anything to fetch, and Hydranos did not even tell the complete peers it was interested. The end-of-download race now starts as soon as no piece of the torrent is free (every piece still missing is reserved by someone), whatever the number of pieces remaining (it used to need 16 or fewer): a peer then takes a piece already being fetched, preferring the one with the fewest fetchers, up to 4 at once, and never the piece it is already fetching. A peer that merely has nothing free for it, while other pieces are still free, is not sent to duplicate someone's piece. And as soon as a piece is in, the other peers still asked for it are sent a Cancel for their outstanding requests, so duplicates stop at once instead of being downloaded for nothing.
- **Changed default:** `[race_drain] add_block_enabled` is now on when the file does not set it: a race that does not fit the race volume's projected free space (free space, minus what downloads in flight still have to write, minus `reserve_free_gb`) is refused at add instead of being left to the drain. An install that wrote `add_block_enabled = false` keeps that choice.
- `POST /api/workflows/:id/run` reads its `dry` parameter instead of looking for one exact spelling: `dry=1`, `dry=true`, `dry=on`, `DRY=1` and the like all preview, and only an explicit `dry=0`, `false`, `no` or `off` runs for real. A bare run, which is what the button sends, is unchanged.
- A workflow condition with a blank or unrecognised value is refused when the workflow is saved, instead of compiling into a test that holds for nearly every torrent: a flag that is not true/false (or a flag compared with anything but is / is not), a blank tag, a blank text value for contains, starts with, ends with, matches or (outside category and tracker fields) is / is not, and a number that is `nan`, infinite or negative. A blank category or tracker error stays valid, since "no category" is a real state. A workflow already stored with such a condition now reports a compile error on its next pass instead of acting.
- Saving or previewing a workflow compiles it off the async runtime, a `matches` pattern is capped at 1 MiB of compiled size (as RSS rules are), and a workflow may hold at most 200 conditions and groups.
- A workflow `cap` is held to 5000 torrents per pass, at save and when a stored workflow is read. A delete workflow that would take more than half of a catalogue of 20 torrents or more is stopped whole and reports `breaker: true`, instead of being applied up to its cap. The preview of an "on add" or "on completion" workflow judges each torrent alone, as the event does, so it no longer reports `would_apply: 0` for a delete rule the event will carry out.
- The Transmission import answers one thing, "no torrents folder found there, or it cannot be read", whatever stops it from reading the folder, and names a `.torrent` it cannot parse by its file name rather than its full path. It no longer repeats the folder it was given or the operating system's error.
- The IP filter shows one answer, "cannot read this file", for a local source that is missing, is not a regular file or cannot be read, instead of the operating system's own error. The reason is kept in the log.
- A node whose name is `local` or starts with `local-` (one already saved keeps working) can no longer have its rows read as this instance's own: its rows are labelled `node.<name>-<engine>`, and an action aimed at them goes to that node.
- Benchmark range queries return a bounded number of rows however wide the window: a bucket finer than the window allows (at most 10 000 rows per series, above the 4 000 points the graphs ask for) is coarsened instead of returning every sample.
- A race larger than the whole volume (its quota when it has one, the disk otherwise) is refused on every add, whatever `add_block_enabled` says. It can never fit, and until now a default config let it in: the drain then tried to make room for it and went through the volume deleting and graduating everything it was allowed to. A race that fits is unaffected, and `add_block_enabled` still decides on the projected free space as before.
- The race drain no longer starts a pass it cannot finish. Before deleting anything it adds up what every torrent it may remove (deletable, or graduatable; not the stuck ones) would free: when even all of them leave the volume above the low watermark, it deletes and graduates nothing, and logs at error level which torrents alone exceed the low watermark. Until now it walked the whole volume oldest first, deleted every torrent whose seeding obligation was met, and ended on "could not free enough", again on every tick: the data was lost and the volume still overflowed. A drain whose target is reachable behaves as before.
- The drain history says what happened. Each pass now records `alloc_pct`, the allocation (occupancy plus what downloads still have to write) that fired it, and `deleted_bytes`, the declared size of what it deleted, beside `before_pct` (occupancy only), `freed` (the disk delta) and the counts, all in `GET /api/drain/history`. Until now a pass that deleted torrents while downloads were writing read as "0 B freed" on a volume that looked 19% full, a drain that ran for no reason. Rows written before show 0 for both. The Race tab's history table does not show the two new columns yet.

## v4.11.0 -- a round of security hardening across the engine, with one look for every tab and a complete French interface

### Added

- The Race tab says beside "TRIM after drain", as soon as it is switched on, when this daemon is not allowed to TRIM, before any drain has tried: without CAP_SYS_ADMIN (a Docker container without `cap_add: [SYS_ADMIN]`), or on a system with no TRIM call (Windows, macOS). Until now the switch could be turned on and look fine until the first drain came back refused. The volumes of `GET /api/drain/status` carry `trim_blocked`: `"no_cap"`, `"unsupported"`, or `null` when nothing the daemon can see forbids it (the filesystem may still refuse, as the last attempt then says).
- RSS rules can pick articles by more than the title. A rule has an optional tree of conditions, groups that match all or any of their rows and nest up to 8 deep, over the article's title, category, author, description, link, size and age (text: contains, does not contain, is, is not, matches or does not match a regular expression; size and age: greater than, less than, between). A size range is a size row, so it can be combined with OR. The rule form edits the tree, the preview marks matches whose size the feed does not give, and the rules table summarises it. When the feed gives no size the article passes the size tests, and a `.torrent` is judged on its real size once fetched: out of range, it is refused with the reason and not fetched again. A magnet has no size before it is added, so it is taken. The rule document stays qBittorrent's: `conditions` is an extra key, written only when set and ignored by a qBittorrent client, a `setRule` that leaves it out (as a qBittorrent client does) keeps the stored one, and a rule without it matches as before.
- The qBittorrent import carries each torrent's per-torrent settings it used to drop: share limits (ratio, seeding time and inactive seeding time), upload and download speed caps, and download order (sequential, first/last piece priority). A ratio or time limit of 0, and the qBittorrent "use global" default, map to the engine's own rule rather than an immediate stop; force start, super seeding, auto-manage and a queue position are named in the preview as not carried. A failed settings write after the add is logged and does not fail the add. (#170)

### Changed

- The French interface is complete: about 330 strings were still shown in English. Some had no French entry (the Nodes, Workflows and Trackers pages, the drain history, the tunnels, the add options, the Benchmark announce figures, the settings tab "Other"); others were written by the page in English whatever the language, never looked up at all (the Hoard state pills, "No race torrents" and the other empty lists, the login and import dialogs, the Edit / Delete / Remove buttons of the lists). "Import" and "Jobs" are translated too ("Importer", "Tâches"), and the drain is "vidange" everywhere. German, Spanish, Italian, Portuguese and Dutch are complete too: each translated about a hundred strings out of some 1,400, typed without accents ("Loschen", "Categoria"), and a few showed a raw placeholder ("{id}") their English text does not have.

- The web interface builds every tab the same way, with the same colours and themes. Each page has a title with its actions grouped on the right (the action the page is for drawn as the accent button), a description under it, and titled blocks further down (This node / Other nodes, Activity, Automatic download rules, Per-tracker stats). Every list sits in a card with a single frame: Categories, Nodes, Trackers and Jobs drew bare tables, Workflows and RSS a table framed twice. Empty lists read the same everywhere. Inline forms open with an accent edge and end the same way, Save first and Cancel on the right. Benchmark, Logs and Changelog get the same page title as the rest. Buttons are one size and one style across the interface, a little larger than the 11px ones before, and "+ Add Torrent" reads as a button in the tab bar.
- Race and Hoard open on the same summary strip, one figure per cell with the engine's colour on its edge. Hoard said it in one sentence at the right of its title ("10 torrents: 0 uploading, 0 with peers..."), Race in a row of "label: value" pairs. Hoard's cells are Torrents, Uploading, With peers, Peers (out of the swarm) and Announced (a percentage, with the count beside it until every torrent is announced).
- The Config tab has a row of shortcuts to its six cards (Account, IP filter, Watched folders, Personalisation, Duplicate data, Advanced settings).
- The advanced settings have one Save button, held at the bottom of the screen, instead of one under each tab: it saves every changed setting, whichever tab it is in. A search shows its results grouped under the name of the tab each one belongs to (General, Session Race, Network...), where it used to repeat each tab's note and Save button between the groups. The Network tab keeps its own "Save this mode", and Import has no Save.
- Live numbers follow the event stream: the Overview and Performance cards, and the Race rows, patch in place from the stream instead of a request per second, each refresh in its own single-flight lane so a slow one holds up only its own screen. The Performance charts fold a long span to about one point per pixel with each bucket's peak kept, so a month is a couple of thousand points instead of hundreds of MB of raw samples (`bucket=5` still returns the raw samples). The row ratio is measured against bytes held by the same 1% rule as everywhere else. (#154)

### Security

- Hardening across the download and file-handling paths: a name from a `.torrent` is validated before it reaches the disk and path names are compared whole (trailing dots or spaces, a default-stream suffix and the like no longer slip a collision past the shared-file guard); the watched folder writes its refusal note and moves files without following a planted symlink; a move to another filesystem waits until the torrent is stopped or complete, so a copy no longer races the writer.
- Hardening of the peer, webseed, DHT and LSD paths: a peer that stops reading is dropped on a write-time floor; one source cannot hold every established connection slot; a single session cannot reserve the whole engine download budget; an oversized declared piece length is refused; a webseed is paced, deduplicated and capped, its memory bounded and its mirror walk given a deadline, and it is no longer charged for a block a peer poisoned; a flood of DHT/LSD peers for one torrent is bounded before it reaches the dial queue; and a torrent of a blocked (kill-switched) engine is refused a dial instead of borrowing another engine's route.
- Hardening of the API and web interface: the request body is timed, so a stalled upload frees its connection slot; the fleet page escapes the swarm-count columns and keeps non-numeric values out of numeric node-supplied fields.
- Hardening of configuration and enrolment: a WireGuard interface `Address` must be an IP literal; enrolment no longer passes the one-time token or the node's key on a process command line (the request body goes to `curl` on stdin, and the controller hands out the command with the token in the environment).
- Hardening of bulk actions and the race: a value that was never measured no longer reads as a measured zero -- a swarm no tracker has answered for, a volume that is unreachable, and a tag past the set's ceiling all fail safe, so a rule or the race does not act on an empty measurement; a single torrent that declares more than a volume holds no longer counts toward its committed space.
- Hardening: the log file (`hydranos.log`), which carries the first-run setup code, is now created owner-only (0600) by default, whether or not `private_files` is on. Anything that reads the log as another uid (a log collector, a container host, another application) must be given access explicitly, for example by running as the same user or adjusting the file's group and mode after startup. A log left at another mode by an earlier run keeps that mode until `private_files` is turned on.
- Hardening: a node marked `[daemon] enrolled = true` no longer offers first-run setup: it draws no setup code and `/api/setup` answers 409 instead of creating an account and returning the API key. Access model of such a node: it is managed by its controller through its API key; to open its own web UI, the operator sets a password on the host with `hydranos reset-password <password>`.
- Enrolment closes first-run setup on the node: `install.sh` now writes `enrolled = true` under `[daemon]` when it enrols a node (added once, also to an existing config; no password is set). The node's own web UI is reached with `hydranos reset-password <password>` on the host if needed.
- Upgrade note: nodes enrolled before this version do not have the flag, so their first-run setup stays available after the update. For such a node, either add `enrolled = true` under `[daemon]` in its config, or set a password with `hydranos reset-password <password>`.

### Fixed

- qBittorrent import: a cross-seed whose files at that path have other bytes than an earlier torrent's (a repack under the same name) was put in a folder of its own, as it should, but counted as "complete, data found" and, with "import stopped" unticked, started downloading its whole payload there. It is added stopped now, with a note on the torrent, and the import's final report lists each one and its folder. The preview counts the torrents at the same path as an earlier one of another size, which is when this happens. The progress frame carries `isolated` and `isolations`, the preview `likely_isolated`. (#99)
- The qBittorrent import can reach a WebUI on HTTPS with a self-signed certificate. Such a certificate is still refused by default, but the wizard now says so ("an HTTPS certificate this system does not trust", with the reason) instead of "cannot reach qBittorrent: error sending request", the same words as for a host that is down. A new box under the password, "Trust this qBittorrent's certificate (self-signed HTTPS)", accepts it without checking it, for that import's connection only; `POST /api/import/qbit/preview` and `/api/import/qbit/start` take it as `"insecure": true`. A retry of the failed torrents connects the same way. Nothing else Hydranos connects to stops checking certificates.
- The qBittorrent import preview looked for the data at the paths qBittorrent reports, without the path mapping: with qBittorrent in Docker (`/downloads`) and Hydranos seeing the same data at `/data`, the wizard said no data was found and every torrent would restart from zero, though the import would have found it all. The preview now samples through the same mapping as the import, and "Re-check paths" runs the sample again with the mapping as edited, after ticking each mapped folder. `POST /api/import/qbit/preview` and `/api/import/transmission/preview` take the same `path_map` as the start.
- "TRIM after drain" works in the Docker image when the container is given `cap_add: [SYS_ADMIN]` and runs as PUID/PGID (the default). The entrypoint kept only NET_ADMIN when it dropped to that user, so SYS_ADMIN was lost and every TRIM was refused whatever the container was granted. It is now kept the same way as NET_ADMIN, when the container has it; `HYDRANOS_CAP_SYS_ADMIN=0` drops it anyway. A `--privileged` container has every capability, so it now keeps SYS_ADMIN as well as NET_ADMIN after the drop to PUID/PGID: set `HYDRANOS_CAP_SYS_ADMIN=0` to keep it as before, with NET_ADMIN only.
- Benchmark: "Run now" of the speedtest also counted as a chart range button, so clicking it unselected the chart range and redrew the charts over an invalid span.
- The Daylight theme: the Logs tab, the Incognito and Sign out icons, the footer, and the frames of cards and tables kept colours made for a dark background (white icons on white, a GitHub-dark log pane).
- The search box of the settings found nothing: as soon as a letter was typed it stopped on the first setting of the Network tab (the SOCKS5 proxy fields, the interface per engine), which it could not read. Those settings are found by their name now, like the others.
- The torrent detail drew its piece map inside the Connected Peers card, between the card's title and its table. It is a card of its own, above the peers.
- qBittorrent import: a torrent qBittorrent had not finished, kept in its incomplete folder (`download_path`) with files ending in `.!qB`, came in with a note asking to put its data where Hydranos looks, which could not be followed without knowing about the ending. A single file of that kind came in with no note at all and downloaded again next to its partial copy, and one in an incomplete folder inside the save path was taken in as living there. These torrents are now added stopped and untrusted at their save path, with a note saying where qBittorrent keeps them and what to do: move them to the save path, take the `.!qB` ending off their file names, then recheck, or start them to download again. Hydranos still never moves nor renames the files itself. The import preview counts them apart, as `data_incomplete`.
- qBittorrent import: "Retry the failed" replayed the failed job's snapshot, however old, with its path mapping. It now lists qBittorrent again and takes each torrent as it is there now (save path, category, state, counters), and the progress screen shows the mapping so a wrong path can be fixed before retrying (`POST /api/import/retry` takes an optional `path_map`). A torrent removed from qBittorrent since is reported as "no longer in qBittorrent" instead of "http 404", and is not offered for another retry.
- The import wizard no longer offers itself again on a page reload during an import, or after an import in which every torrent failed: the offer now also looks for an import job, not only for a recorded provenance (which is written only once a job has added something). Finished import jobs are no longer kept in memory for the life of the daemon: the newest three are kept, and only the newest keeps what "Retry failed" needs (its qBittorrent password included).
- Import from a qBittorrent older than 4.2 run on another platform than Hydranos (a Windows client imported by Linux Hydranos, or the other way): the data path was built with Hydranos' own separator (`C:\dl/Name`), so torrents whose data sat where expected were flagged as a different layout and imported stopped. The path now takes the client's own separator, and the layout check reads it on the client's rules.

## v4.10.0 -- batches of adds sent straight to hoard, less memory per torrent, and rechecks that no longer fight over the same disk

### Added

- `GET /api/trackers` returns what each tracker answers as re-announce interval: `interval_s`, `min_interval_s` (0 = none in the response, `null` for UDP, which has none), the smallest and largest `interval` seen (`interval_min_s`, `interval_max_s`) and when (`interval_seen_at`, epoch seconds), all `null` until the tracker has answered. Kept in memory, one entry per tracker host, updated once per announce response and never per torrent.
- A guide to RSS feed types, [`docs/RSS-FEEDS.md`](docs/RSS-FEEDS.md), and the same help in the RSS tab's feed form (**URL help**): which feeds are accepted (RSS 2.0, Atom, Torznab), how to build a Torznab URL, that the API key goes in the URL because Hydra sends no auth headers, the Torznab `t=` values, and what each feed error means. The URL templates fill the URL field.
- A category can spread its new torrents over several engines, here and on nodes, as 3.x did and 4.x had lost: an install with one engine per VPN tunnel (`vpn1`, `vpn2`...) no longer puts everything on the first engine of the role. Three new keys on the category, in `categories.json` and in `POST`/`PUT`/`GET /api/categories`: `targets` (`"vpn1"` for a local engine, `"nas:vpn1"` for the engine `vpn1` of the node `nas`; with `spread` or `reserve_bytes` set and no `targets`, every local engine whose role is the category's mode), `spread` (`count`, `bytes`, `fill` or `free_space`; `bytes` when `targets` or `reserve_bytes` is set without it) and `reserve_bytes` (a target with less free space than that at the category's folder is never picked; when every target is below it the add is refused instead of going to the fullest disk). A target that cannot be measured, a node that is down for instance, stays a candidate and ranks last. An `engine=` given at the add still wins, a torrent already placed never moves, and a category with none of the three keys files exactly where it always did, by its mode alone (race or hoard), even when several local engines share a role: the spread starts when at least one key is set. Two things to know. Only the native add routes (`/api/torrents/upload`, `/api/torrents/add`) can send a torrent to a node: the qBittorrent API lists this node's engines only, so a client that adds and then follows the hash would lose it; the qBittorrent add, RSS, watched folders and the others use the local targets only. An RSS article of a spread category is downloaded by the exit of the engine chosen to add it (its tunnel or proxy), so a passkey tied to an IP is fetched and announced from the same one; the choice is made before the download, so the size of the new torrent does not enter a `bytes` choice. A torrent that a local engine already holds, whichever engine and whatever the category's targets, is never added to another one: the add goes to the holder and is refused as already added, exactly as before the spread existed (a re-grab by an *arr, a watched folder, an RSS article seen twice, a magnet, an upload); an RSS article checks again once its `.torrent` is downloaded and the hash is known. Nodes are not searched for the hash, only this host's engines. The four 3.x keys (`placement`, `agents`, `strategy`, `min_free_bytes`) are still read by nothing; a real `categories.json` that still holds them behaves as before. New read-only routes: `GET /api/engines/:id/measure?category=` (what an engine holds, asked of nodes) and `GET /api/categories/targets` (every engine, here and on nodes, in the strings `targets` takes).
- A torrent can be set to **seed only** (`POST /api/torrents/:info_hash/seed-only` with `{"seed_only": true}`, a bulk `seed_only` selection action, and "Seed only (never download)" in the torrent menu). It keeps serving every piece it holds, but never declares interest, never asks a peer or a web seed for a piece and never writes to its files, so an imported torrent that is not whole stays as it is instead of being completed. It can be set on a stopped torrent before its first start, is kept across restarts and engine moves, and an incomplete one is shown as `seed_only` (qBittorrent clients see `stoppedDL`, so Sonarr and Radarr neither wait for a download nor import it) and still announces what it lacks. Clearing the flag lets it download again. Two things to know: an edit that makes a file longer shifts every later byte, so the pieces after it no longer match and are not served; and many private trackers credit seeding time only for a torrent with nothing left to download, which an incomplete one never reports.
- The qBittorrent `torrents/renameFolder` (`hash`, `oldPath`, `newPath`) renames every file below a folder of a stopped torrent, the torrent's own folder or one inside it, as `renameFile` renames one: all of them or none. With it, a torrent added stopped can be pointed at a library whose folders were renamed since, then rechecked. The API reference no longer lists `renameFile` among the routes that answer 404: it has worked since v4.6.1.
- The qBittorrent add (`/api/v2/torrents/add`) takes Hydranos' own `mode` (`race`/`hoard`) and `engine` fields, as `/api/torrents/upload` already did, so a client can send a batch of `.torrent` files straight to hoard in one request. Without them the category decides, as before, and an uncategorised add still goes to race. A `mode` or `engine` that does not exist refuses the whole request with `Fails.` and adds nothing, rather than landing in race. qBittorrent ignores fields it does not know, so a client can send them to both. Until now a client that wanted a batch in hoard without a hoard category added it to race and then moved it; a move made while the add's recheck was still queued dropped the check, and hoard took the torrent as a download at 0% and fetched again data already on disk, which held memory for every such torrent until a restart.
- `/api/torrents/upload` takes several `.torrent` files in one request. They are added with the same fields, and the answer has one result per file, in the order sent: `added` (with its engine), `present` (already held) or `refused` (with the reason), plus the counts. A client no longer has to list the torrents afterwards to learn which ones went in. `batch=true` gives a single file the same answer; without it, one file answers as before.
- The three recheck limits are settings, under General: `recheck_torrents` (checks reading at once across every disk, 0 = no cap), `recheck_per_disk` (checks reading one disk at once) and `recheck_pieces` (pieces each one has in flight), in `[daemon]`. A value out of range is refused by the settings tab and at startup. Applied live: a lower count takes effect as the running checks end, none is cut short, and the pieces change from the next check on. Absent, the `TYPHON_RECHECK_*` variables still apply, then the defaults.
- On Linux, an SSD is checked harder than a hard drive: four checks of eight pieces at once instead of one of four (measured on an NVMe drive: 1.5 to 1.8 GiB/s, against 0.5 to 0.9 with one of four), when `recheck_per_disk` and `recheck_pieces` are left at 0 (the default). The kind of each disk is read from `/sys/block/<disk>/queue/rotational` and said once in the log. A disk Linux cannot describe (FUSE, mergerfs, NFS, SMB, ZFS, btrfs over several disks) counts as a hard drive: taken for an SSD, a hard drive would lose half its speed to seeks. Windows and macOS are not asked, every disk there counts as a hard drive: Windows tells it through `IOCTL_STORAGE_QUERY_PROPERTY`, not wired yet, so set the two values by hand for an SSD there. A USB adapter may report an SSD as a hard drive, with the same result.
- A torrent whose check waits for its turn on the disk reads "Waiting for check" instead of "Checking 0.0 %". A selection recheck of 16 000 torrents showed them all checking at their old progress while two were actually reading. With the Checking chip selected, three pills at the right end of the state chips split it: All, Reading and Waiting, counted over the whole library; "select all, stop" on Waiting clears the backlog without touching the checks under way. The rows carry `check_queued`. The qBittorrent API still reports a waiting check as `checkingUP` / `checkingDL`: qBittorrent has no state of its own for it.
- The qBittorrent API reports a torrent parked because its disk is not mounted as `missingFiles`, as qBittorrent does, instead of `error`; `filter=errored` lists both, as in qBittorrent. Rows carry `files_absent`.
- `[daemon] read_cache_mb` sets the memory for the data read to serve peers, one budget for every engine of the daemon: absent = 256, 0 = no cache, 0 to 65536. Applied live: a smaller value frees memory at once. In the settings tab, under Advanced. `/metrics` shows what the cache does: `hydra_read_cache_requests_total` by `result` (`hit`, `read`, `joined`, `bypass`), `hydra_read_cache_stale_total`, `hydra_read_cache_bytes` and `hydra_read_cache_budget_bytes`.
- The side panel of the Race and Hoard tabs can be resized by dragging its left edge, and folded to the right side with the arrow on that edge. While it is folded, clicking a torrent only selects it, so a range can be shift-clicked; only the arrow opens the panel again. The width and the folded state are kept by the browser. On a narrow screen the panel stays full width.

### Changed

- Outbound dials spend `max_dials_per_sec` only on peers worth dialling. A peer already connected to the torrent, or already being dialled for it, is dropped from the dial queue before it takes a slot of the dial rate: re-announces mostly return peers already held, and each of them used to cost one. A peer whose dial failed (refused, timed out, failed the handshake) is left alone for five minutes, per torrent and per engine, instead of being dialled again by every tracker, DHT, LSD or PEX answer that names it; the table remembers at most 32,768 such peers per engine and forgets the oldest first. A peer added on purpose (qBittorrent `addPeers`, a pull from a node) is dialled even while it is backing off.
- A seeding public torrent is announced to every tracker tier, not only to the first that answers. Many public torrents put each tracker in a tier of its own, and the leechers on the other trackers never saw the torrent. Private torrents still stop at the first tier that answers: their trackers share one swarm and would count the upload once per tier. The top-level key `announce_tiers` sets it: `auto` (default, as described), `all` or `first`. The next announce comes after the shortest interval any answering tracker asked for, and each tracker's `min interval` is still respected. Within a tier, the first tracker that answers still ends it, and a race announces to every tracker as before.
- Serving peers reads less and copies less. Requests for a 128 KiB slice that is being read from disk wait on that read instead of each reading it again: peers fetching the same pieces of a new release at once cost one read per slice, not one per peer. A served block is no longer copied out of the cache, and the wire codec writes it straight into the socket buffer instead of copying it twice: one copy per 16 KiB block where there were four. The read cache is now one for the whole daemon, 256 MiB by default, where each engine had its own 256 MiB: an install with one engine per tunnel holds less, and should raise `read_cache_mb` if it relied on more. A slice older than a minute no longer keeps its memory until pushed out.
- A peer that asks for a piece block after block, in order, gets the next 128 KiB of that piece read ahead into the read cache while the current part is sent, so its next requests come out of memory instead of each new part of the piece waiting a seek: upload from a hard drive to a fast peer is no longer held to one seek per 128 KiB. At most eight read-aheads run at once per engine, none past the end of the piece, and none for data already in memory or already being read. The read is the same buffered one, so on ZFS the data still goes through the ARC. `/metrics` counts them: `hydra_read_cache_prefetch_total` by `result` (`issued`, `hit`, `wasted`).
- On Linux, the zero-copy send (sendfile) is only used for a block whose first and last page are both in the page cache. Asking only the first let a block with a cold tail through, and the send then waited on the disk inside an async worker, holding up every peer on that worker. Measured in a test on ext4: a block with its head cached and its tail dropped was taken as cached before, and is not now.

- Under a check, the Progress bar and the file list of the Content tab follow the check: the bar climbs with the pieces read, a check still waiting for its disk shows 0 %, and each file shows how much of it the check has read, instead of the 100 % the torrent holds until the verdict. The "Checking n %" figure is sent with the live updates, once a second, and no longer waits for the 30-second refresh. The file list refreshes every 3 seconds while a check runs.
- Each torrent costs less memory, which on a large library is most of what the daemon holds: a seeding torrent with no peer connected measured 2,152 bytes before and 1,352 after (jemalloc, 100,000 torrents), and by their type sizes the announce scheduler, the announce cache and the resume save shed about 450 bytes more per torrent between them. On a node of 290,000 torrents that is an estimated 340 to 375 MiB less. The list of a torrent's peers is only allocated while it has one, what the write path keeps is built at the first write and dropped when the torrent seeds, the tracker list and the tracker hosts are kept once instead of once per torrent and per copy, info hashes are held as their 20 bytes instead of 40-character strings, and the record of the files on disk a torrent in a folder of its own reused by hardlink is only allocated for a torrent that reused one: v4.9.2 gave one to every torrent, 232 bytes each (by type size, in jemalloc's size class), about 67 MB on 290,000. Nothing changes in the API, the configuration or the stored state.
- Rechecks go one torrent at a time per disk, with four pieces in flight instead of sixteen. Up to four torrents used to be checked at once on the same drive, and a hard drive spent its time seeking between them: measured on USB drives, 32.7 MiB/s with the old pattern and 64 MiB/s with the new one. Torrents on different disks are checked side by side, every disk at once: the cap of four checks in all is gone by default, since each disk is now protected by its own lock and the cap only left a fifth disk idle (`recheck_torrents` puts one back). A disk is what the OS reports as one device (one filesystem), so two partitions of one drive count as two. `TYPHON_RECHECK_PER_DISK` (1) and `TYPHON_RECHECK_CONCURRENCY` (now 4) change them without a rebuild; on an SSD or NVMe drive, raising both is safe.
- The proof that a torrent sharing files with another torrent holds the same bytes (before a recheck, a start, or an add over existing files) takes the same turn on its disk as a recheck, and reads four pieces at a time instead of one. Up to four proofs used to read one drive together, each one piece after the other; a selection recheck of thousands of torrents spent most of its time there, the disk busy and the ordinary checks waiting.
- The recheck that follows the proof of a torrent sharing files with another one no longer reads again the pieces the proof has just read and verified: they count as verified, and only the rest of the torrent is read. On a cross-seed add, where most of the torrent is the shared files, that is most of the reading.

### Fixed

- A slow disk no longer freezes the whole daemon. Piece reads and writes ran on the thread pool that the store, the API and file moves also need, with no limit per disk: a drive that took writes slower than they came in (a USB SMR drive behind hundreds of downloads) ended up holding nearly every thread of that pool, and the API and everything else stopped responding, once for about 18 hours. Each volume now gets at most 32 of those threads for its piece reads and writes. The extra pieces wait for a free thread without holding one, so only the torrents on the slow disk slow down. A volume is a mount on Linux, and a drive letter or a network share on Windows. On macOS, piece I/O stays uncapped as before. (#133)
- A torrent added over files that are hardlinked elsewhere no longer downloads while its check waits for the disk. Those torrents are held stopped while their files are proven, then checked and started; with the disk busy the check waited in its queue and the start made the torrent a download, which fetched data that was already on disk until the check finally ran. A torrent whose check is asked and not over now stays under it, whatever pause or start came before, and becomes a seed or a download only on the check's verdict, with nothing fetched meanwhile. A torrent the operator stops still stays stopped.
- The Categories tab no longer holds up the whole daemon while it is open. Listing the labels that no category defines grouped every labelled torrent of the library, 16 to 23 seconds on a million torrents during which the API, the qBittorrent clients and the workers waited, and the tab asked again on every refresh. The labels are now read through an index of their own (built once, at the first start), skipping the configured categories, on the read-only connection; the tab asks when it opens, after a change to a category, and otherwise once a minute.
- Editing a category opens the form already filled with what the table shows, instead of an empty form that waited for the server. The server's answer then refreshes a form nobody has touched yet, and never one being typed in, closed, or reopened on another category. Adopting an orphaned label fills the form at once too.
- A qBittorrent import of a large library no longer times out while listing it. The listing asks for a compressed response (it used to come uncompressed) and gets 10 minutes for the whole list, body included, instead of the 30 seconds that every other request to qBittorrent gets.
- Peer exchange (PEX) works both ways. Peers a connected peer named over PEX were counted and then dropped; they now go to the dial queue, at most 50 a minute per sending peer, and peers we are already connected to are skipped. Hydranos also advertised `ut_pex` but never sent a PEX message; a peer that speaks it is now told, at most once a minute and 50 peers at a time, which other peers are connected and which have left (only peers that gave their listen port in the BEP 10 handshake are named, at that port). Private torrents still neither send nor act on PEX, and neither does any torrent with PEX turned off.
- The choker (`choking = true`, off by default) takes interested peers of a seeding torrent in turns instead of ranking them: each gets a slot for 30 s, then waits behind the others, and one of the slots is optimistic (a random waiting peer for 30 s). The old score ranked by how little a peer held, so a peer at 99% could stay choked forever behind newcomers with nothing, and the same peers kept the slots. `unchoke_slots` and `max_uploads` still count every peer let through. A peer that waits its turn, choked and still interested, is no longer dropped after `peer_timeout` for sending only keep-alives.
- When the forwarded port changes after the first one, every tracker is told the new port now instead of at each torrent's next announce. This covers a NAT-PMP renewal on a WireGuard tunnel (Proton, for instance), gluetun's port rotation, and a listen port moved from the API or the settings. Before, after a VPN reconnect, trackers kept handing leechers the dead port for up to a whole interval (30 to 60 minutes), on every torrent at once. The re-announce is spread over at most ten minutes (100 torrents a second below that), each tracker's own limit still paces it, and no tracker is asked again before its `min interval`. The DHT is not covered here.
- A seed that trackers can reach no longer waits forever for leechers that never connect. It still announces `numwant=0` as a rule, but when the tracker's last count shows leechers and the torrent has fewer than three peers connected, the next announce asks for 30 peers and dials them. One engine's seeds ask for at most 600 peers a minute between them, so a large hoard does not start a connection storm. The self-check and the unreachable-seed rule are unchanged.
- A torrent that is paused but still has a check queued or running offers Stop in the torrent menu again, next to Start. The menu took it for stopped and offered only Start, so the check could not be called off.
- A batch of `.torrent` files past 2 MB sent to `/api/v2/torrents/add` lost the files after the 2 MB mark without a word: the torrents read before it were added and the client was told `Ok.` for all of them. Both `.torrent` add routes now accept up to 64 MB per request, published as `upload_limit_bytes` in `/api/status`. The limit is per request, not per torrent: a client sends its files in groups that fit under it, a large torrent on its own if need be. A request past the limit is refused with 413 and says so (`Fails.` on the qBittorrent route, `{"error","upload_limit_bytes"}` on `/api/torrents/upload`); one cut off or malformed is refused with 400. Either way nothing from it is added, not even the files read before the cut.
- The "tracker outage" anomaly looked at the trackers the .torrent listed, not at the ones the torrent announces to: a tracker removed from a torrent could still flag it, and one added could not. It now reads the live tracker list. So does the one-time pause, at startup, of torrents that were announcing under a borrowed client identity.
- The "Today" upload and download totals no longer go back to zero when Hydranos restarts. Today's bytes are saved in the database every minute and at shutdown, and a process that starts on the same local day picks them up; one that starts on a later day begins at zero, as before. "This session" still starts at zero at every start.
- Stopping a torrent whose recheck is waiting for its turn, or under way, calls the check off. It used to stay under Checking at its old progress, offer Start in its menu, and be checked later anyway. It now reads as stopped at once; the check publishes no verdict, so what the torrent held before stays, and a recheck asked later runs normally. The same goes for the proof of a torrent sharing files with another one: a stop releases it, and it neither rechecks nor starts the torrent afterwards. Only a stop the operator asks for (the interface, a selection, the qBittorrent API) does this. A stop made by a workflow rule, a share limit or the queue managers does not: it stops the torrent and leaves a recheck the user asked for running.
- The qBittorrent API's `filter=checking` lists the torrents being checked (`checkingUP`, `checkingDL`, `checkingResumeData`), as qBittorrent does. It was not known and listed the whole library; `filter=moving` likewise, and now lists nothing, since nothing here is ever moving.
- A torrent missing a single piece no longer reads 100 %. Progress was rounded to one decimal, so 99.95 % (one piece of 2 006 that fails its hash, with no seed to fetch it again) showed as "100.0%" in a torrent left under Downloading, and a recheck brought it back the same. Percentages are now rounded down, as qBittorrent does: 99.9 %. The file list shows which file holds the piece.
- The qBittorrent API's `completed` and `amount_left` say what the torrent holds and lacks. They were taken from the bytes downloaded, which count a piece fetched a second time after it failed its hash and leave out data held from before: that torrent read one piece over its size, with a negative amount left. `amount_left` is never 0 on a torrent that is not complete. The bytes held are exact too: the last piece, shorter than the others, was counted full.
- A disk that is not mounted no longer costs its torrents their pieces. A start with a disk unmounted took its files for deleted: every piece they held was dropped and saved so, and once the disk was back every torrent on it had to be rechecked, hours of reading for a full drive. Now they are parked as missing files, their pieces kept, and they come back by themselves within a minute of the disk being mounted, with no restart and no recheck (Start brings one back at once). Hydranos tells an unmounted disk from deleted files by the filesystem the data was found on at its last good check: absent on another filesystem (the empty mount point belongs to the disk below it) is a disk not mounted; absent on that very filesystem is deleted, and those pieces still go. A disk is judged once for all its torrents, before the first announce, so none of them is announced as a seed it cannot serve, and the log says it in one line per disk. A disk that does not answer within 3 seconds (a stale network mount) is taken as not mounted instead of holding up the start. On a FUSE pool (mergerfs), missing files are always taken as offline, since a branch can be out while the mount stays up. A torrent with no filesystem recorded yet (until its first check with this version, and on Windows) is judged by its folders as before.
- A proof waiting for its turn no longer keeps a thread of its own. A selection recheck of thousands of torrents sharing files put the process at hundreds of threads and climbing; the proofs now wait as tasks, and only those reading files, one per disk, hold a thread.
- A torrent added over data already on disk whose check was still waiting its turn when the daemon restarted came back as a download at 0 %, with no check queued, and downloaded again data that was already there. The same happened to any recheck still queued or under way at a restart. A recheck now marks the torrent's stored record (new `recheck_pending` column in the state database, `recheck_pending` in the JSON resume files) as soon as it is asked, and its verdict clears the mark; the next start rechecks the torrents that still carry it, and only those. The mark is written off the runtime and in batches, so a selection recheck of a large library does not wait on the database one torrent at a time. A recheck that cannot read the disk keeps the mark, so the start after the volume is back runs it again. A check left owed on a disk that is not mounted at the next start does not run there: the torrent is parked as missing files with its pieces kept, as any torrent on that disk, and its check runs once the disk is back (within a minute, or at Start). A stop the operator asks for calls the check off and clears the mark with it, so the check does not start again by itself at the next restart; a stop made by a rule, a share limit or a queue manager leaves it. An engine move carries the mark too, and the adopting engine runs the check: a torrent moved from race to hoard right after it was added over its data no longer arrives at 0 % and downloads it again. An older build reading the database ignores the column.
- A torrent moved to the other engine while the files it shares with another torrent were waiting to be proven (a cross-seed add moved from race to hoard at once, behind a selection recheck) landed stopped at 0 %, and was never proven, checked or started: the proof was tied to the engine it left and found nothing there when its turn came. The proof now follows the torrent. From the move on, the copy that landed reads as waiting for its check, a stop asked of it calls the proof off, and when its turn comes the proof links, checks and starts it where it landed. A move made while the proof is reading is finished there too when the files are where they were; otherwise the torrent is proven again on its new engine. A graduation or a move of its data waits instead: it is refused, nothing touched, until the proof has ended, since it would move the files the proof is reading.
- Two rows could look selected at once: the torrent whose panel was open kept its highlight after a Ctrl or Shift click moved the selection elsewhere. Only the selection is highlighted now.
- An engine at `max_connections` refused every new incoming peer, and nothing was ever dropped to make room: on a hoard, long-lived peers that only trade Haves held every slot while a leecher that wanted data was turned away. Now the oldest session that wants nothing from us, is not wanted by us and has taken nothing for two minutes is closed and the new peer takes its place. A torrent never loses a peer this way below two, so one busy swarm cannot empty the others. The peer is refused, as before, only when no session may go. Counted as `inbound_evicted` in the diagnostics' engine counters, next to `inbound_refused_cap`.
- Public torrents are announced to the DHT. The engine searched the DHT for peers but never sent `announce_peer`, so a peer that finds swarms only through the DHT (most magnet users) never learned our address, seeds included. Every lookup now announces the engine's announced port (the external one behind NAT-PMP), and a search is reopened when that port changes (a forwarded port that arrives or moves, a rebind). Nothing is announced while `start_paused` holds the engine, while a forwarded port is pending, or for a torrent that is stopped or whose data is gone, as with the trackers. With `dht_follow_seeds` off, a finished torrent still stops searching, but is now announced once every 15 minutes instead of leaving the DHT, the first time at a moment of its own so the seeds do not all go at once; started again with pieces to fetch, it searches at once. Private torrents stay off the DHT (BEP 27).

## v4.9.2 -- an import from qBittorrent that finds a single file in its own folder

### Fixed

- Importing from qBittorrent, a single-file torrent that qBittorrent kept in a folder of its own ("Create subfolder" layout) is added in that folder. It used to be added at qBittorrent's save path, trusted as complete, and went into error over a file it could not find until it was moved by hand. A torrent whose data qBittorrent keeps in a layout the import does not reproduce -- a renamed file, a multi-file torrent without its folder -- is now added stopped, its data not trusted as complete, whatever the wizard's start choice, with a note on the torrent saying where its data is, instead of going into error or downloading everything again. A torrent whose data is gone altogether goes in as before. The wizard's "data found" counts only data the import will find, and names the others. The note is kept in memory: a restart forgets it, the torrent stays stopped.
- An RSS or Atom feed with a malformed date is read again: such a date is taken as no date, and the rest of the article is kept, instead of the feed no longer being read.

## v4.9.1 -- a reset configuration that stays off the network, preallocation on Windows, a tracker that answers 429 left alone, and isolated torrents that reuse their files

### Changed

- A configuration Hydranos writes from its own template -- the file created at first start, or the one a reset to defaults produces -- now carries `[network] mode_unconfirmed = true`, because the template chooses no network mode and Hydranos then reads it as "direct". While that mark is present and the store already holds at least one torrent, every engine is kept off the network at startup (no listener, no dial, no announce, no DHT, no LSD), whatever the kill switch setting, and `/health`, the anomalies and the log say why. To lift it, open the Network tab, choose a mode (direct included) and save, or `POST /api/network/mode`; the save removes the mark and asks for a restart (`restart_required`), which is what unblocks the engines. `GET /api/network/mode` reports the state as `mode_unconfirmed`, and the tab shows a banner.
- Nothing changes for an existing install: a configuration without the mark behaves as before, a new install with an empty store starts normally and drops the mark at that start, so adding torrents later blocks nothing, and a network override set in the environment (`TYPHON_ANNOUNCE_PROXY`) counts as a choice. A configuration restored from a backup or rewritten by hand does not carry the mark, so this protection does not cover it.

### Added

- A torrent in error now shows its error under its name in the torrent list, on one line cut by an ellipsis (the full text in the tooltip): red for a torrent error, orange for a tracker error. The `ERR` and `!` badges stay.
- The card of a bulk action that ended cleanly now closes itself 30 seconds after the page saw it finish, as if its x had been clicked. A card that failed, was cancelled, was lost, or carries an outcome to read or act on (refused, not applicable, waiting for an answer) stays until closed, and so does one with a note that asks for a gesture ("follow it in Jobs"); a note that only reports a success ("Moved 12 torrents", "Sent ...", "Seeding ...") no longer keeps it. A card opened in the middle past its 30 seconds goes to the dock when minimized and closes 30 seconds later, instead of vanishing at once.
- Disk preallocation (`[daemon] preallocate`) now works on Windows too, not only Linux: a torrent's wanted files are reserved by growing each file to its declared size, as qBittorrent does, so the space stays taken after the last handle is closed (an allocation size alone is given back by NTFS then). A file not yet downloaded therefore has its final size on Windows too, as on Linux. A full disk fails on the first piece with the same "not enough space to reserve" message, and a volume that cannot reserve is said once in the log and left as it is. `GET /api/network/mode` carries `preallocate_supported`, and the Settings tab disables the switch, with "Not supported on this system", on a platform where it does nothing.
- Disk preallocation (`[daemon] preallocate`) can now be turned on from the Settings tab: a "Pre-allocate disk space" switch sits beside the duplicate-data method, and saving it creates the key in the file when it is absent. It is read at startup, so the tab asks for a restart. Until now the option could only be set by editing the file.

### Fixed

- A tracker marked "needs action" now says why when you point at its row: which address family it dropped (IPv4 or IPv6), or a refused passkey.
- A tracker that answers HTTP 429 and has several addresses in one tier of the announce list (two host names for the same backend, say) is no longer asked on the next address in the same pass. The 429 is an answer, not an outage: the tracker is up and asks us to wait, and its other names often lead to the same server, which used to receive a second request at the very moment it said to slow down. The pass now stops for that tier, the next attempt waits for the `Retry-After` it gave, and the other tiers are still announced to, as are the `completed` and `stopped` events owed to every tracker. Any other failure (timeout, DNS, refused connection, 5xx) still moves on to the next address of the tier.
- A tracker with no error at all could show "needs action" on the Trackers tab, in its badge and in the anomalies, only because the announce self-check did not find our own address in the peer list it returned. A tracker usually leaves the announcing peer out of its answer, and a swarm of one has nobody else to list, so that is no fault. Only a self-check that finds us in one address family and not the other (the tracker dropped an address) still counts as one, with a refused passkey.
- A bulk add (cross-seed injection, a qBittorrent import) no longer starts one full read-back per torrent at once. Each torrent added over a path of the same size as another torrent's is proven by reading the existing files in full, and every such proof ran in parallel: two of them read about 200 MB/s each and saturated the disks. At most `TYPHON_RECHECK_TORRENTS` (default 4) of them run at once, sharing that limit with the ordinary checks, so proofs and checks together never exceed it. A torrent waiting for its turn stays checking, and the log says once that its proof is waiting.
- A torrent that is given a folder of its own because one of its files has the same name and size as another torrent's file now also reuses its other files that are already on the disk at the path it asked for and that no torrent names, by hardlinking them into that folder, instead of downloading them again. A file is reused on the same proof as the files another torrent names: every piece that lies wholly inside it must verify against the torrent. The pieces at its edges that it shares with a file the torrent does not have yet (its `.nfo`) cannot be checked then, so they are checked when they arrive: if the reused file already holds those bytes, nothing is written into it; if it does not (a preallocated leftover stopped just short of its end), the torrent removes its own link to it, never the original, counts its pieces as missing again and downloads it into a new file of its own folder, instead of stopping in error. A file with a wrong piece of its own (a leftover of zeros, a truncated copy completed with zeros) is not linked at all and is downloaded the same way. The original is never written. After a restart before such an edge piece arrives, a reused file with wrong edge bytes stops the torrent in error as a shared file would, nothing written; deleting the file from the torrent's folder and rechecking downloads it. Only a file of exactly the size the torrent declares is considered (another release or a truncated copy is downloaded on its own), and never one that has another name on the disk (a media library copy, which a download must not rewrite). A file another torrent names (whatever its size, including one that started naming it while the proof waited for its turn), a symbolic link and a folder are never linked this way.

## v4.9.0 -- disk preallocation, listen ports changed without a restart, and tracker errors that read as words

### Security

- `quinn-udp` goes from 0.5.14 to 0.5.16 (RUSTSEC-2026-0538: its receive loop could spin after a truncated datagram) and `anyhow` from 1.0.102 to 1.0.104 (RUSTSEC-2026-0190).

### Added

- `[daemon] preallocate = true` (default `false`, read at startup, Linux only) reserves a torrent's files when it first writes in this process, like qBittorrent's "Pre-allocate disk space for all files": every wanted file shorter than its declared size is reserved at that size with `fallocate`, so a disk that is too small fails on the first piece with a message naming the file and the size, not half way. A file that was not wanted (priority 0) is left alone and reserved at the next write once it is. Nothing is ever written as zeros: a file system that cannot reserve (some FUSE ones) is left as it is and the log says so once. It does not guarantee space on ZFS or btrfs. A file not yet downloaded then already has its final size, so for such files use a recheck, not skip checking, when adding the torrent: skip checking would pass the size check and announce data that is not there.

### Fixed

- A tracker error answered with an HTML page (a proxy's `429 Too Many Requests`, a `403` challenge page) was shown as its raw markup, which filled the error and cut off whatever the page actually said. The error now quotes the page's title and first heading, without the one that only repeats the status, or its text when it has neither: `http 429 Too Many Requests [retry-after 60s]` instead of `http 429 Too Many Requests: <html> <head><title>...`. A plain-text answer is quoted as before. The tracker error list will show the new, shorter messages as new entries for the first hour after the upgrade.
- With managed WireGuard and a provider that grants the port (Proton, any NAT-PMP one), the Network settings counted the hidden listen port box of that engine as changed to 0: leaving Settings always asked to save, and "Save and restart" was refused (port out of range), so the question came back after every restart. A hidden port box now keeps the stored port. The same check no longer gives up on the whole Network form when it is the race engine whose port box is hidden.
- Changing only a listen port in the Network settings no longer asks for a restart. Saving moves the port of each running engine on its live listener (TCP and uTP, announces and port mapping follow), exactly as `POST /api/engines/:id/listen-port` does, and the answer lists what was moved in a new `applied_live` field (`[{"engine", "port"}]`, empty when nothing was). The page says "Applied live, no restart needed" and the "Unsaved settings" window offers "Save and leave" instead of "Save and restart". Any other change in the same save, an engine whose port comes from gluetun or a WireGuard port forward, a port another engine holds, or a port that cannot be bound keeps the restart (the last two say why in `warnings`).

## v4.8.4 -- a tracker that changed its announce format, and a qBittorrent import that stops asking a dead qBittorrent

### Added

- The tracker move can now follow a tracker that changed the shape of its announce URL, not only its host (the passkey going from `?passkey=...` to a path segment, say). In the Trackers tab, open a host with Edit and use "Advanced: change the announce format": write the old and the new format with the passkey as `{passkey}` (the old one is filled in from a real URL of the host when it can be told), press Preview to see how many torrents would change, how many on the old host do not fit the old format, and up to 5 examples with every value cut after its first characters, then Save. An announce URL is rewritten only when it fits the old format exactly (scheme, host, path, and its query parameters by name, in any order); one with another parameter, an empty or unusual value is left as it is and counted, nothing is guessed. Tiers, order, duplicates, resume after a restart, cancel and the copy of the host's settings work as for a host move. `POST /api/trackers/rehost` takes `from_template` and `to_template` (with `dry_run`), see `docs/API.md`. The passkey is never shown in the preview, the answer or the job's log.

### Fixed

- A tracker passkey set on the Trackers tab (`[announce_passkeys]`) was applied only to a key in the last path segment, so for `/<key>/announce` and `/announce?passkey=<key>` it changed nothing and said nothing. It now replaces a `passkey=` query parameter (other parameters kept, in order), or a key-looking segment next to `announce`, or the last segment as before. When a host's URL has no such place, the URL is left alone, one warning is logged for the host, and its Trackers row reads "set, not applied" (`passkey_unplaced` in `/api/trackers`).
- A qBittorrent import whose qBittorrent stopped answering used to spend about two minutes on every remaining torrent and fail them all one by one. After 3 torrents in a row that get no answer at all, the import now pauses: it stops exporting, keeps the untried torrents with the failed ones for "Retry", and says `qBittorrent stopped answering at <torrent>; N torrents not attempted, retry when it is back`. The wizard's end summary names the two likely triggers: the first torrent left unanswered after others had been exported (`stalled_at`) and the last one exported before it (`last_ok`).
- A network failure of an export now says why (`operation timed out`, `Connection refused`, ...) instead of reqwest's bare `error sending request for url`, in the failure list and the log.
- A 409 from qBittorrent is no longer always labelled "no metadata yet": the failure shows qBittorrent's own answer, such as `Unable to export torrent file. Error: a piece layer is invalid` for some hybrid torrents on 5.x.
- A torrent removed while a save was running could have its saved state written back by that save, leaving a row for a torrent that no longer exists. A torrent being removed is now skipped by the save from the first moment of the removal.
- The startup report lists a torrent that exists but was refused (its stored metainfo does not match its key) even when thousands of leftover rows without metainfo fill the list. Until now such a torrent was only counted.
- A rule whose duration is negative or not a number (`-5`, `nan`, `inf`) is now refused when it is saved, with a message that says what a duration is. Such a value used to be accepted: a `for` of `-5` read as no delay at all, and a condition like `completed age != nan` held for every torrent. A rule already saved with such a duration stops at its next pass with an error naming the field, instead of matching every torrent.
- An edit made while a torrent was being removed (trackers, save path, download order, file rename, speed limits) could write the torrent's saved state back after the removal had deleted it, and the legacy JSON save did the same. Both now skip a torrent being removed, and the edit is refused with `torrent is being removed`.

### Changed

- The SQLite bundled in Hydranos is updated to 3.54 (rusqlite 0.41), which carries the upstream fixes since 3.46. The database files and their format are unchanged.

## v4.8.3 -- edits made during a save no longer get overwritten

### Fixed

- An edit made while the state was being saved (a tracker list, a save path, a download order, a renamed file) could be overwritten on disk by the older copy and come back after a restart. The saved copy is now read at the moment it is written, and a row that ever differs from the live torrent in one of these is rewritten by the next save.
- Renaming, from the Trackers tab, a host that no torrent announces to saves its settings under the new name again. Since 4.8.2 the form stopped at "no torrent announces to" this host and saved nothing.

## v4.8.2 -- a tracker that changed its host, and exports with the current trackers

### Added

- The Trackers tab can move every torrent of one tracker host to a new one, for a tracker that changed its domain. Open the host with Edit, change the Host field to the new host and press Save: it says how many torrents will change, asks, then rewrites them in the background with a progress line (and a Cancel move button). Each announce URL keeps its scheme, path, passkey and port (a port typed with the new host replaces it), the tiers keep their order, and a URL a torrent already had is not doubled. The host's passkey, IP family, minimum seed, mute and hide settings are copied to the new host first and removed from the old one at the end, unless some torrent still announces to it (a torrent whose `.torrent` is not stored yet is skipped and counted). One move runs at a time; a move interrupted by a restart resumes. `POST /api/trackers/rehost` (with `dry_run`) and `GET /api/trackers/rehost`, see `docs/API.md`.

### Fixed

- A `.torrent` exported or downloaded after its trackers were edited, or after a tracker host move, now carries the torrent's current trackers instead of the ones it was added with (the zip export, the `.torrent` download, the qBittorrent-compatible export, the hand-off to another node and the tracker column of the CSV). The info hash is unchanged, and `strip_trackers` still removes them all.
- The last check of a workflow's delete refuses a torrent when any one of its files cannot be read, instead of only when none can. A file that cannot be read is one whose hardlinks cannot be counted; the refusal is in the workflow's activity.

## v4.8.1 -- a torrent held for proof reads as checking

### Fixed

- A torrent added over files that another torrent already names is held while those files are proven (hashed, hardlinked or compared in place), which can take minutes; during that time it read as `stopped` at 0 %, and a verification asked from outside meanwhile checked a folder that was not in place yet and could replace the real verdict with an empty one. It now reads `checking_files` from the instant it exists until the proof has handed it to the check, in the native rows, the detail, the qBittorrent-compatible list and the workflow `state` condition (so a workflow aimed at stopped torrents does not reach it); a verification asked while it is held (`POST /api/hoard/torrents/:info_hash/verify`, `torrents/recheck`) answers success and starts nothing, and renaming one of its files is refused as for any torrent being checked. The hold is lifted whichever way the proof ends, an error or a removed torrent included.

## v4.8.0 -- the link scanner's memory, writes into shared files, and the tracker error class

### Added

- Workflow condition `tracker_error_class` (`auth`, `dead`, `throttled`, `unreachable`, `other`, or empty), also in the torrent rows. Unlike `tracker_error_msg`, which is the last message of the last tracker heard from, it is read from what every tracker of the torrent last said: `dead` only when every tracker it announces to answered dead. A tracker not yet heard from, retired by `retry in: never` or still retrying a registration counts as alive, and one the circuit breaker cuts reads `unreachable`, never `dead`, so a torrent dead on one tracker and never announced to on another is not dead. The announce book keeps one byte per tracker for it (the slot does not grow). A refusal counts as a registration still in progress only during the first 21 minutes after the torrent was added, and `dead` only comes from the tracker's own answer, never from a transport error that says "not found".

### Changed

- The list of fields in the workflow editor's conditions is grouped by what the fields describe (Torrent, State, Tracker, Transfer, Time, Disk & hardlinks) instead of one flat list; the fields and their names are unchanged. `/api/workflows/fields` adds a `group` to each field and a `groups` list in display order; a field without a group is shown last, under Other.
- The engine no longer reads `peer_fingerprint` and `user_agent` from a configuration file. Since client spoofing was removed, the `hydranos` binary never passed them to the engine; this closes the library path as well.
- A `peer_id` set on one of the engine's `bindings` is used only when it starts with the client's own fingerprint; any other value is replaced by the engine's id. The `hydranos` binary does not pass `bindings` either.
- The hardlink scanner walks the catalogue continuously, in small steps, instead of rounds that read the whole link index and the whole catalogue (several GiB of memory and a full core for minutes at every round on a large catalogue); torrents that are added or moved are measured first, within seconds. Torrents never measured go first at start and after a burst of additions too large for the queue, and a torrent measured before its files were in place is measured again 5 minutes, 30 minutes and 2 hours later. The counters of the link index status are kept as rows are written and recounted at the end of every cycle, the Hardlinks column and the catalogue's space on disk are published again at the end of every cycle and at most every 30 minutes after additions, and the rows of removed torrents are dropped by a slow walk of the index, once an hour.

### Fixed

- Renaming a file of a torrent now counts as a move for the check against other torrents' files: what was found about its files at the old names is forgotten and the torrent is looked at again at once, so a file renamed onto one that is already there (hardlinked, with other bytes) is compared at its next piece, not written over.
- Checking whether another torrent names a file before writing into it no longer lists the torrents of a folder of the store, once per resumed torrent, on a large catalogue: it looks the torrent up in an in-memory index of where every torrent sits (about 40 bytes per torrent, built when first needed and again after a minute), finds the torrents whose folder is above, equal to or below its own (a single episode saved in the folder of its season pack, in both directions; a single file has no torrents below it), reads the metainfo of those only, and takes the torrents added or moved since the index was built from the engines' own log, so a burst of additions neither rebuilds it nor falls back on the store.
- The comparison before a write into a shared file no longer keeps an answer it could not check (a claim not yet asked), forgets what it found when the torrent is moved, and a file proven by its interior only is accepted only where the link count is visible (not on Windows, where the old rule holds); the hold message says "missing or cannot be proven" since it also counts files that are simply absent.
- A piece is now compared with the disk before it is written into a file that has another hardlink or that another torrent names, whatever the process has proven since it started: a torrent resumed after a restart can no longer rewrite the bytes of a file shared with a media library (identical bytes are not written, one byte of difference refuses the piece). A normal download costs one `stat` per file, once, and reads nothing back.
- When a torrent is held because files it shares cannot be proven, the message counts every file that is not at its expected place ("N not on disk") and cites one first, instead of reporting only the shared file that did not match; and a recheck that verifies no piece because its files are not where the torrent expects them now says how many are missing, in the log and on the torrent, instead of ending in under a second with `verified 0` and no reason (the verdict is unchanged, and the first piece that lands clears the note).
- A torrent added under the folder and file names of another one, with another `.nfo` in a piece it shares with the video, is placed in a folder of its own with the video hardlinked in (same inode, no copy), downloads only its own `.nfo`, and completes; the first torrent's files are not touched in content, inode or modification time. Before, the shared piece kept the video from being proven and the whole video was downloaded again.
- A torrent whose files are already on disk but shared with another torrent or hardlinked elsewhere (a media library, other cross-seeds) is no longer held paused for good when the only pieces it lacks are the ones its files share with a file that is not there yet (a missing `.nfo` between two videos): its own pieces verify, it fetches the missing ones, writes the missing files and leaves the shared ones untouched, and reaches 100 %. A fetched piece is compared with what the shared file already holds: identical bytes are not written, one byte of difference refuses the piece and parks the torrent with that file intact.
- Moving a torrent to another category, by hand or by the drain's graduation: a single file kept in a folder of its own arrives in a folder of the same name in the new category, instead of loose at its root, and the emptied old folder is removed (after a location change too). A graduation also removes the subfolders it emptied.
- The memory no longer climbs by several GiB at every round of the hardlink measurement on a large catalogue: a round that only has newly added torrents to measure looks at those, and the whole link index is read again every half hour, to forget the torrents that were removed.
- The qBittorrent route for the properties of a torrent no longer reads the data of the whole session: on a large catalogue it held the store for several seconds and pushed the memory up by several GiB at every call. It reads the row of the torrent asked for, and `torrents/info` does the same when it is asked for a few hashes by name.

## v4.7.0 -- security hardening of the interface, the API keys and the peer wire

### Security

- The web interface no longer writes any value into an event attribute
  (`onclick`, `onchange`...): buttons read their value from an escaped
  `data-*` attribute. Text coming from a .torrent, a tracker list or a node
  could otherwise run in the page. A test keeps every handler of `app.js`
  free of interpolation.
- The MCP tool `torrent_detail` masks the passkeys of the announce URLs it
  returns, as the logs and the rest of the API already did.
- `GET /api/settings` masks the daemon API key and the admin password hash.
  Saving the settings page with the mask unchanged keeps both. The copy
  button of the key field copies the key this browser holds.
- Confirming a new API key ends the open login sessions.
- The API key shipped in the sample configuration is never accepted as a key,
  even when the configuration file cannot be rewritten with a generated one.
  The daemon logs once what to do: set a key of your own, or make the file
  writable and restart. Logging in with the password is not affected.
- A webseed mirror whose address is internal (loopback, private, link-local),
  written as such or resolved from its name, is not contacted. The new option
  `webseed_allow_internal` (default `false`, also under `[hoard]`) restores
  the old behaviour for mirrors on your own network.
- An RSS feed or a tracker list fetched from a public address is not followed
  through a redirect to an internal address. Feeds and lists that start on
  your own network (an indexer on the LAN) work as before.

### Added

- `GET /api/workflows/for/:info_hash` says which workflows with a delay (a
  condition held `for` some time, or the age of a tag) aim at one torrent:
  since when each condition has held, when the rule will act, and, when
  another condition is false, which one and what it reads now. It looks at
  that torrent alone and writes nothing.
- A recheck says how far it has got: `checking_progress` (0 to 1, `null` when
  no check is running) in the torrent lists and detail, and "Checking 42 %" in
  the interface. `progress` keeps its meaning until the check ends.
- A global cap on upload slots per engine: `max_uploads` (`[race]` and `[hoard]`, also in the engine settings) limits the peers unchoked across all of the engine's seeding torrents, on top of `max_uploads_per_torrent`; the best-ranked peers keep the slots. It only acts with `choking = true` (the choker stays off by default; the settings help and the log say so when it is set without), applies live, is also readable and writable as `max_uploads` through the qBittorrent-compatible preferences, and `-1` (the default) changes nothing.

### Fixed

- A workflow with a condition on the age of a tag reads the tag dates in
  slices of 500 torrents instead of 5 000, so the store is never held for
  seconds at a time on a library of over a million torrents.
- A workflow condition on the age of a tag that also has a "for at least"
  delay is no longer missing from a torrent's Workflows tab and from the
  preview. It is listed from the day the tag is set, and its date is the tag's
  date plus the age plus the delay, since the delay only starts once the tag
  is old enough.
- A peer's bitfield whose length does not match the torrent is ignored, the
  padding bits after the last piece are cleared, and only the first Bitfield,
  Have All or Have None of a connection counts.
- A v2 torrent cannot declare more pieces than a fixed ceiling, or than its
  `piece layers` back when it carries them.
- An RSS item text with a stray `&` before an accented character no longer
  stops the RSS refresh until a restart.
- A `since` filter of the logs ending in an accented character is refused
  instead of failing the request.
- Restarting from the interface on Windows works when Hydranos was started inside a
  job that ends its processes on close (an SSH session, some launchers): the new
  process is no longer ended together with the old one.
- A recheck reads a file put back on disk since it was last read (a missing
  `.nfo` added by hand, for instance): the torrent no longer stays below 100 %
  until it is removed and added again.
- The detail of a torrent placed beside another one's files (a cross-seed with a
  file the other copy does not have) names the folder it was asked for, and says
  that a file it misses goes in its own save path. A file put back by hand next
  to the other copy was never read, and nothing said where it should go.
- On a large library the interface, the API and the *arr no longer freeze for
  seconds at a time. The link index scanner and the workflow passes read the
  store a page at a time and do their work with it let go; the scanner no
  longer recounts the whole library after every small sweep. The qBittorrent
  category listing and the download queue's paused list use their own indexes
  (built once, at the first start) instead of walking every torrent.
- The detail panel of a torrent that holds at least one piece shows its speeds,
  peers, sizes and pieces again. Since 4.6.1 it stopped at the piece map and left
  everything below it empty.
- A stopped torrent being rechecked shows as checking (`checking_files`, and
  `checkingUP`/`checkingDL` on the qBittorrent-compatible API) instead of
  stopped, and goes back to stopped, without being started, when the check
  ends. Workflows keep seeing it stopped: a recheck no longer restarts a
  "stopped for at least…" count.
- A torrent held paused because files it shares with another torrent could not
  be proven is released by a recheck once the files on disk are right. The
  proof failed whenever such a file shared a piece with a file next to it, so
  the torrent stayed held (a missing `.nfo` put back by hand left it at
  99.9 %). The message now says how many files are missing or wrong, names the
  first one, and what to do.
- The preview of a workflow whose condition is "a tag was set more than so long
  ago" (`tag_age`) now lists the torrents whose tag is not old enough yet under
  `waiting`, with the date the rule will fire (`fires_at`: the date of the tag
  plus the duration). Before, only a rule with a `for` showed them. "Newer
  than" never gets a date, since it does not become true with time.

### Changed

- `GET /api/{hoard,race}/torrents` and `/api/engines/:id/torrents` honour
  `limit` (1 to 5000) and `offset`, in the order of `/api/hoard/page` (newest
  first unless `sort`/`order` say otherwise). They used to ignore both and
  return the whole list; without `limit` they still do.

## v4.6.4 -- the workflow condition "time since a tag was set" lets you pick its tag again

### Fixed

- The workflow editor drew no tag picker for "time since a tag was set", so
  the condition was sent without a tag and the save was refused with
  `"" is not a valid value for "tag"`. Two functions of the interface had
  the same name and the second replaced the first. Broken since 4.6.0; the
  engine side was not affected.

## v4.6.3 -- a torrent whose data went missing stays parked across a restart, and the workflow editor names both deletes

### Fixed

- A torrent found to have lost pieces from the disk (a file deleted or cut
  short under a seed) is parked in error until a recheck, and now stays
  parked when the engine restarts. Since 4.5.4 the record such a torrent
  left behind said "nothing held", so the next start took it for a new
  download and fetched all of it again, unasked. The park is saved with the
  record (a new `data_lost` column in the state database; an older build
  ignores it). Neither a start nor a stop followed by a start lifts it; a
  recheck still does. A record that holds every piece is never parked by
  it, so data fetched back by an older build is seeded as it should be.
  Torrents already rewritten by a 4.5.4 or 4.6 stop are not restored: they
  download as they did before this release.

### Changed

- The workflow editor offers delete as two actions, "delete the torrent
  (files stay)" and "delete the torrent and its files", instead of "delete
  the torrent" with a checkbox below it. The label said nothing about the
  files, which is the one thing a delete decides. Saved workflows are
  unchanged: a delete that takes the files opens as the second entry.

## v4.6.2 -- one log line a minute for unknown handshakes, and the API says which pieces and which peers hold a download back

### Changed

- An incoming encrypted handshake that asks for a torrent we do not hold no
  longer writes a warning per connection, which on a public port filled the
  log file within a minute. Those handshakes are counted
  (`engine_counters.unknown_skey_handshakes` in the diagnostics) and one
  summary line, without any address, is written per minute. Every other
  encrypted-handshake failure keeps its own line.

### Added

- The detail of a torrent (`/api/{hoard,race}/torrents/:info_hash`) carries `pieces_have`, the number of pieces the engine counts as held (it was always `null`), and `pieces_total`. It is the count `progress` divides, so a torrent whose data is on disk but which the engine counts short can be told apart from a complete one. Additive: nothing else in the panel changes, and the catalogue list does not carry them.
- Each row of a torrent's peer table (the `peers` of that detail) now says who is choking whom: `peer_choking` (the peer chokes us, so it answers none of our requests), `am_interested` (we want its pieces) and `requests_in_flight` (block requests sent to it and not yet answered). The `flags` string keeps its letters and gains qBittorrent's download pair: `d` (we want data, the peer will not send it) and `D` (we want data and it flows). Additive.

## v4.6.1 -- a .torrent is read only from the folders listed in the config file

### Security

- The MCP `add_torrent` refuses a `torrent_path` that is not under a folder of
  `[mcp] torrent_roots`, which is empty by default: `[daemon] data_dir`, which a
  settings edit can change, no longer makes a folder readable.

### Fixed

- A file the disk cannot be asked about (permission refused, I/O error, a
  network mount that dropped) no longer counts as an empty file when a torrent
  is first used after a start: the torrent is parked with the error and keeps
  its pieces and its saved bitfield. Only a file that is really gone loses
  its pieces.

### Changed

- The container image is built on the latest patch of `debian:bookworm-slim`.

### Upgrading

- 4.6.0 is withdrawn: upgrade to 4.6.1 directly. The repository history was
  rewritten when it was published; a clone made before then has to be cloned
  again (or reset onto the new `main`), not pulled.
- `[mcp] torrent_roots` is now the only place `torrent_path` may read from;
  `data_dir` no longer is. An install that reads `.torrent` files by path from
  its data folder lists that folder in `torrent_roots`.

## v4.6.0 -- the API asks for its key, and a workflow can wait

### Upgrading

Five changes need an action from an install that relied on the old behaviour.
None touches the database or the configuration file.

1. **`?apikey=` in the address is refused.** A client that sends the key that
   way gets 401, or 403 on `/api/v2/`. Send it in the `X-Api-Key` header, or
   put `api_key_in_query = true` under `[daemon]` to bring the old behaviour
   back.
2. **A script that creates the admin account through `POST /api/setup` must
   send `setup_code`**, printed in the log at startup. Or set the password with
   `hydranos reset-password`. Installs that already have an account are not
   affected.
3. **Rescue mode: `POST /api/store/repair` and `POST /api/settings/restart`
   want the API key of the config file** in `X-Api-Key`.
4. **A write authorised by the session cookie alone is refused when it names
   another origin than the host it was sent to.** An Origin equal to `Host`, to
   the first `X-Forwarded-Host` or to the authority of `[daemon] public_url`
   is accepted. Requests with the API key are untouched.
5. **`/mcp` is opened by the API key or a bearer token only**, no longer by the
   session cookie. There is no setting to bring it back.

Not a break, but visible: without a key, a native route that is not open now
answers 401 where it used to answer 404, 405 or 400. The qBittorrent
compatibility surface still answers 403.

### Added

- A workflow condition can be on the age of a tag, "tag `keep` set more than 7 days ago": `{"field":"tag_age","op":"gt","value":"7d","tag":"keep"}`. A torrent that does not carry the tag never matches, whatever the operator; a tag worn before dates were kept counts from the day they began. The dates are read only by a pass whose workflow has such a condition, and only for the torrents wearing the named tag. The editor offers it with a list of the existing tags. Refused on an event workflow.
- The store keeps the date each tag was set on each torrent (`tag_since`), and the torrent detail routes carry it as `tag_since: {tag: epoch}`. A tag already worn when the table is created reads as the instant of that migration ("at least since"); no row is written for it. Setting, adding or removing a tag from the shim, the UI, a workflow, MCP or a selection keeps the dates, and removing a torrent drops them.
- A workflow condition can carry `"for": "7d"` ("for at least"): it counts only once it has held, without a break, for that long ("paused for more than 7 days", "no hardlink for 3 days", "in error for 5 days"). Without `for` a workflow behaves exactly as before. The date a condition became true is kept per torrent (table `rule_since`, written as transitions only, in batches, and kept across restarts); a workflow or a condition created or edited counts from its first pass, so nothing is acted on for time that was never observed. Precision is the pass cadence. The editor has a "for at least" field (hours or days) on each condition of a scheduled workflow, and the preview lists the torrents still waiting, since when and when the rule will act on them. Refused on an event workflow.
- `GET /api/fs/list?path=` and the shim's `app/getDirectoryContent` list a folder for a tool that cannot see this host's disk, limited to the download folders Hydranos knows (default save path, categories, torrents' folders), never the data folder; anything outside them, by `..` or a symbolic link too, is a 403.
- A stopped torrent's files can be renamed: `POST /api/torrents/:info_hash/files/rename`
  (`{"from","to"}`) and the qBittorrent `torrents/renameFile` point a file at
  another path, in the torrent's folder or in one of another name (so a copy
  held under a different folder name is matched file by file). Nothing moves on disk: it is for
  data already sitting under the new name, which a recheck then finds. The
  file lists and `content_path` show the new paths, the new names are saved
  with the torrent (restart, engine move), and the exported `.torrent` and
  its info-hash do not change. Refused while the torrent runs or is being
  checked, when a file is on disk at the old path, and when the new path is
  another file's.

### Fixed

- A workflow with a "for" condition reads its record of dates in slices of 20,000 rows, letting go of the read connection between two, instead of holding it for the whole table (about 1 s at a million torrents; the longest hold is now about 13 ms).
- The cross-origin check on a cookie write also takes the authority of the
  request's own address when there is no `Host` header, as over HTTP/2.
- `/mcp` is opened by the API key or a bearer token only, no longer by the
  session cookie. The interface never calls it, and a form posted by a page of
  the same site could otherwise have driven its tools with the cookie.
- Rescue mode (the database cannot be opened): `GET /api/setup` says
  `store_repair: true`, which is what the interface opens its repair screen
  on, so the screen is shown instead of a page that never loads. The repair
  answer carries `repaired` (true when the conversion worked), the field the
  screen reads to go on to the restart; `ran` is unchanged.
- A stop (SIGTERM, restart, tray quit) ends the periodic background tasks
  (reconcile, jobs, rules, RSS, queue, share limits, race drain, announce
  scheduler, resume sweeps...) between two passes instead of leaving them
  writing to the store and the engines during the departures and the flush. A
  pass that has started finishes its write; a job that is running is queued
  again at the next start, as before.
- The peer listeners (TCP and uTP) are closed when a stop begins, not when the
  process ends: the departures and the flush no longer take new peers in.
- Taking the managed WireGuard tunnels down has a 30 s budget as a whole, and a
  command (`ip`, `wg`) that exits but leaves a child holding its output is no
  longer waited for: an `ip` that never comes back cannot hold the exit until
  the supervisor's kill.
- The final flush waits for its threads without holding a runtime worker (it
  slept the thread it ran on); its budget and its completeness are unchanged.
- The process leaves 10 s at most after the final flush for blocking work still
  running (a file move that takes minutes held the exit past the supervisor's
  stop period). A move job cut short is queued again at the next start. When
  that delay runs out on work still running, the log says so (and that the work
  is resumed at the next start); nothing is logged when everything ended in time.
- `POST /api/auth/password` takes an optional `old_password`. When it is
  given and wrong, nothing changes (403) and the failure counts in the
  failed-login limit; a blocked caller gets 429. Left out, the change is what
  it was: the API key is enough.
- Rescue mode (the database cannot be opened): `POST /api/store/repair` and
  `POST /api/settings/restart` want the API key of the config file in
  `X-Api-Key`; they used to answer anyone. A script that calls them sends the
  header. The page, `/health` and `GET /api/setup` stay open. The repair screen
  asks for that key when it is refused, instead of a login the rescue surface
  does not serve.
- **MIGRATION: the API key in the address (`?apikey=`) is refused by default.**
  A client that sends the key that way (a scraper, a script, a stream that
  cannot set a header) now gets 401, or 403 on `/api/v2/`. Send it in the
  `X-Api-Key` header instead, or put `api_key_in_query = true` under
  `[daemon]` to bring the old behaviour back unchanged. An address is kept by
  proxy access logs and browser history; the key is the whole instance. The
  interface, the node-to-node calls, the installer and the packaging already
  use the header or a session.
- The cross-origin check on a cookie write also accepts an Origin equal to the
  first `X-Forwarded-Host` or to the authority of `[daemon] public_url`, and
  ignores a default port, so the interface keeps working behind a reverse
  proxy that rewrites `Host`. An Origin that matches none of them is still
  refused.
- A session cookie no longer authorises a change (POST, PUT, PATCH, DELETE) that
  names another origin than the host it was sent to. Requests that name no
  origin, requests carrying the API key and reads are untouched.
- Changing the admin password ends every session. A client signed in through
  the qBittorrent login (the *arr stack, cross-seed) signs in again with the
  new password; the API key is not touched.
- A route that does not ask for the API key itself is refused by default. Only
  the page, its static files, setup, login, the health and metrics probes, node
  registration, key-rotation confirmation, the changelog, the install script
  and `/mcp` answer without a key or a session; every other route is turned
  away before its handler runs, including on a malformed body, which used to
  get a 400 or 415 first.
- The user name typed at a login is written to the log escaped and cut to 64
  characters: a line break in it no longer makes a line of its own.
- An engine's upload and download rates count the bytes it moved, not the sum
  of its torrents' lifetime counters. A torrent graduating from race to hoard
  carries its lifetime in, and the next tick read all of it as throughput:
  the Benchmark charts and records showed peaks of hundreds of Gbps that no
  line carried.
- A graduation whose target engine already holds the torrent is refused before
  any file moves. It used to copy every file over, be refused at the end, copy
  them all back, and be queued again on the next drain; the drain now counts
  it as stuck and logs which categories hold a copy on both sides.
- A web seed starts a piece only when the engine's download memory budget
  admits it, as a peer does; with the budget spent it waits instead of
  reserving a run of pieces past it.
- A resume JSON file that cannot be read is listed among the startup issues and
  kept out of the store reconcile, as a damaged state row already was, instead
  of leaving a single warn line.
- A torrent adopted from another engine with a bitfield that cannot be used is
  rechecked against the disk and listed among the startup issues, as it is at
  startup, instead of starting as an empty download.
- A file priority or download order that the state store could not write is
  refused with the error, and the engine keeps the order it had, instead of
  being acknowledged as applied while the next start would not know it.
- A tracker list, a per-torrent speed cap or a save path that the state store
  could not write is refused with the error, and the engine keeps what it had,
  instead of being acknowledged as applied while the next start would not know
  it.
- A torrent speed cap set through the qBittorrent-compatible API that the
  state store could not write is answered with an error instead of `Ok.`.
- A torrent handed to an engine by a move or a graduation is refused when the
  engine's state store cannot write its record, before anything is inserted,
  so the files go back and the source keeps the torrent, instead of the
  target holding it in memory only.
- A torrent add whose record the engine's state store cannot write is
  refused, on every add route, with nothing left in the engine or the store,
  instead of running in memory until the next start forgets it.
- The interface no longer puts the API key in an address. The live streams
  (torrents, logs, qBittorrent import), the selection export and the node
  link authenticate with the session cookie the page opens when it loads; the
  key travels in a header or a request body only. The daemon accepts
  `?apikey=` from scripts only with `[daemon] api_key_in_query = true`.
- A peer's client name is shown as text. The peers panel of the timeline put
  it into the page as markup, and the name is partly made of bytes the remote
  peer picks; the panel now escapes it, and a client code or version taken
  from the peer's bytes that holds anything but letters, digits and
  ` . _ - + !` leaves the peer unidentified. Names from the client table are
  never filtered.
- The interface's content security policy now restricts scripts to this
  origin (`script-src 'self' 'unsafe-inline'`): the page loads nothing from
  elsewhere, so a script tag pointing off-site is refused. Inline handlers
  keep working; removing them is a separate, larger change.
- The configuration file is written whole or not at all (a temporary file in
  the same folder, flushed, then renamed over; the file keeps its mode, so a
  0600 file stays 0600), and one edit at a time, so two edits made together both
  land. A setting of the wrong type (a text for a port, a port above 65535) is
  refused with a 400 and the file is left as it was, instead of being written
  and stopping the next start. A write that fails half way (disk full) is
  reported and leaves the file as it was; the file is written in place only
  where a temporary cannot be created beside it or renamed over it. The file
  keeps its owner and group: rewritten by root (a `docker exec` without `-u`),
  a file of the user the daemon runs as does not become root's.
- The MCP `add_torrent` reads a `torrent_path` only from `[daemon] data_dir`
  or a folder of the new `[mcp] torrent_roots` (empty by default), symbolic
  links and `..` resolved first, and only a regular `.torrent` no larger than
  the limit; every other case gets the same answer. Both are the values the
  config file had when the daemon started: a settings edit that moves
  `data_dir` changes the live configuration, not where a `.torrent` may be
  read from. `torrent_roots` is set in the config file by hand: no route of
  the API writes it: every route that edits the file writes through one
  guard that refuses a change to it (`/api/settings` answers 403), and the
  settings reset carries it over instead of wiping it. A category's folder,
  the default save path and a torrent's save path, all settable through the API, are not roots for it.
  `/` and a torrent saved one folder below it
  (`/mnt`) never make a disk known, and the set of torrents' folders is kept as
  torrents are added, removed and moved, so a refused path costs the same at
  any library size.
- A `.torrent` URL that began on a public host is not followed to an internal
  address (loopback, private, link-local); a link on the local network may
  still redirect anywhere. The body is read only up to the size limit instead
  of being held whole first.
- The same fetch decides where it began from the address of the first host,
  not from how its name is written. A service name on the local network
  (`prowlarr`, `jackett`, a tracker on the LAN) that resolves only to local
  addresses is a local start and downloads as before, through the native add
  and qBittorrent's `urls=` too, and may be sent on anywhere. A fetch that
  began on a public host (a name with at least one public address counts as
  public) is refused any name that resolves to a loopback, private or
  link-local address, on the first request and on every redirect, as well as
  an address written out. Behind a SOCKS proxy, which resolves the name
  itself, only an address written in a redirect can be checked.

### Security

- First-run setup behind a reverse proxy requires every address in
  `X-Forwarded-For`, `X-Real-IP` and `Forwarded` to be local, not only the
  first one.
- First-run setup asks for a one-time setup code, printed in the log at
  startup (`docker logs hydranos`, `journalctl -u hydranos` or
  `hydranos.log`), as well as a local caller. The code changes at every
  start and stops working once the admin account exists. Installs that
  already have an account are not affected. A script that creates the
  account through `POST /api/setup` must now send the code as
  `setup_code`, or set the password with `hydranos reset-password`.
- Login passwords (`/api/login`, `/api/v2/auth/login`) are checked off the
  async runtime, two at a time, so a burst of logins no longer stalls the
  API and the background tasks.
- Five failed logins from one address (an IPv6 /64) within 15 minutes block
  it for a minute, doubling up to an hour, on both login routes:
  `/api/login` answers `429` with `Retry-After`, `/api/v2/auth/login`
  qBittorrent's `403`. The API key still logs a qBittorrent client in while
  blocked. A login that waits more than 2 s for a password check gets `503`.

### Tests

- CI now fails a change that is not `cargo fmt`-formatted or that makes `cargo clippy --all-targets -- -D warnings` complain.

## v4.5.4 -- a write the store did not keep is never acknowledged

### Added

- `[dedup] method = "reflink"`: a torrent whose payload we already hold gets
  its own copy-on-write clone of the files instead of a hardlink, on a
  filesystem that can clone (btrfs, XFS with reflink, ZFS 2.2 or later
  with block cloning; there a clone can wait for the pool's next sync).
  Where the clone is refused, the torrent downloads; it is never hardlinked
  in its place. `hardlink` stays the default. The Config tab
  offers Off, Hardlink and Reflink as one three-way choice in place of the
  checkbox.
- `resume_fast_secs` (engine sections, default 60): the progress of the
  downloads that wrote pieces since their last save is saved every minute, so
  a crash loses at most a minute of it instead of five. 0 keeps only the full
  save every 300 s.

### Changed

- `/health` answers 503 when every active torrent of a volume (two or more)
  is in disk error, and names the volume; one torrent in error still leaves
  it healthy. It also answers 503 `store: unavailable` once the store has
  been held by one request for 5 s, and never touches the database file
  itself: on a frozen network mount it answers instead of hanging. Known
  limit: when the connection to a network share is cut cleanly (closed rather
  than silent), `/health` can still answer 200 for a while although writes do
  not get through; a refused write answers 503 and is never acknowledged.

### Fixed

- A write the store refused (a database on a network share that lost its
  connection) was acknowledged: the API answered 2xx and the change was gone.
  Every write route now answers 503 when the store refuses, a move or a copy
  between engines is undone on the engine side, and background writes say so
  in the log at ERROR.
- A store whose connections broke when its network mount reconnected stayed
  broken until a restart. It reopens them by itself, never creating a
  database where the file is missing.
- Requests waiting for a store held by a query stuck on a frozen mount took
  every API worker with them; the requests that do not need the store keep
  being served.
- A move whose store write was refused after the torrent was back in its
  engine undid itself into an empty folder. It now finishes on disk and
  records the new place when the job runs again.
- A file whose sync to disk failed kept its pieces counted as held, and they
  were served. They are now given up and the torrent shows the error; a piece
  that cannot be read for a peer is given up the same way.
- A saved bitfield was believed as stored. Pieces past the end of a file, or
  in a file that is gone, are no longer offered; a bitfield that does not
  match its checksum, or cannot be read, makes the torrent a recheck instead
  of a torrent at 0 %.
- Records the engine could not restore at startup disappeared without a
  trace; they are listed in the anomaly report.
- A recheck on a disk that cannot be read kept nothing and showed 0 %. It
  now keeps the progress and reports the error.
- A recheck that brings a torrent out of an error announces it at once,
  instead of after the half hour an error waits.
- Torrents starting pieces together could overshoot the download memory
  budget; the check and the reservation are one step.
- The installer accepts only a plain version number from the controller
  before it builds a download URL.
- CSV export: a text cell that a spreadsheet would read as a formula gets a
  leading apostrophe.
- An RSS feed nested more than 100 elements deep is refused with an error.
- An RSS article title links out only to an absolute http or https address
  (hardened without a reproduction: there is no browser test harness).
- Info hashes and resume bitfields that are not plain hex are refused
  instead of stopping the task that read them.
- Hole punching judges an IPv4-mapped address by the IPv4 rules.
- Node registration refuses a bad token before it looks at the name.
- A peer is answered a bounded number of metadata requests.
- A tunnel that did not come up resolves no name through the host.
- An engine's exit-address probe goes through the engine's own proxy.
- A file copy that failed (a full disk above all) left its partial file on the
  destination. The next try met a file already there and was refused, every
  time. A failed copy now removes what it wrote.
- A graduation checked the room file by file, as each was copied, so a disk
  that held the first files and not the last failed halfway. It now asks for
  the room for the whole torrent before the torrent leaves its engine, and
  refuses with nothing moved.

## v4.5.3 -- an encrypted connection is not mistaken for a plaintext one

### Added

- `[daemon] memory_alert_mb` turns the memory alert on: past that resident
  size the daemon logs one error (visible in the Logs tab), and one line when
  it is back under, instead of the OOM killer ending it unannounced. The
  alert had been written but nothing started it. 0 (the default) leaves it
  off; a negative value is refused at startup. The startup log says which.

### Fixed

- An incoming connection was taken for a plaintext handshake when its first
  byte was 19, and closed when the protocol string did not follow. An
  encrypted (MSE) peer's public key starts with that byte one time in 256, so
  about one encrypted dial in 256 was refused for no reason. A connection is
  now plaintext only when it opens with the 20 bytes of a BitTorrent handshake
  (length byte and protocol string); anything else is handed to the encrypted
  handshake with those bytes intact.

- ut_metadata replies use the id the peer announced, as libtorrent does: they
  are sent under that id, and not at all to a peer that announced none.

- A tracker URL or a magnet link with a non-ASCII character at the 6th, 7th or
  8th byte is now judged as the text it is, instead of being cut through the
  middle of that character (`udp://` detection, the add form, the RSS link
  masking and magnet check).

## v4.5.2 -- a resumed move does not finish without a file it had

### Fixed

- A move interrupted after its torrent left the engine, then resumed, did not
  notice when a file the torrent had data in was no longer at its old place
  nor at its new one: it said nothing and finished without it. It now stops
  on an error that names the file, removes only the whole copies it had
  already made at the new place (each original is kept), and hands the
  torrent back to its engine at its old place. A file the torrent never
  downloaded is still stepped over.
- Opening a torrent's detail panel on a large library no longer waits on the
  whole library. The panel read every torrent of the engine's session from the
  store, under the store lock, to keep the one row it shows; it now reads that
  row alone. A row elsewhere in the session that cannot be read no longer
  blanks this panel's category and save path either.
- On a node with several engines of one role, the detail panel of a torrent
  held by an engine not named after its role (`hoard`, `race`) read the store
  session of the engine that bears the role's name, and showed no category.
  It now reads the session of the engine that holds the torrent. For such a
  torrent the API returns different values in five fields: `category` and
  `save_path` now come from its row (they were empty, and the engine's own
  folder), `added_time` and `completed_time` from its row too (they were the
  engine's), and `share_limits.engine` is the id of the engine that holds it
  (it was the role's name).

### Tests

- Line coverage goes from 84.8% to over 87%, and the CI floor from 81% to
  85%. Every new test was checked by mutation testing: each altered condition
  in the code it covers makes a test fail, or is shown to change nothing that
  can be observed. Two checks moved into their own functions to be testable
  (the updater's checksum reading, the slow tracker-pass threshold), and the
  memory watch takes its reader as a parameter; none changes behaviour.

## v4.5.1 -- zip 9, and a CI that measures what it builds

### Security

- `zip` goes from 2.4.2 to 9.0.5, past RUSTSEC-2026-0367, 0368 and 0369. Those
  concern `ZipArchive::extract`, which Hydranos never called: it reads an
  archive entry by entry, refuses an entry that points outside its folder, and
  writes a symbolic-link entry as a plain file (now covered by a test).
  `cargo audit` is clean again.

### Fixed

- The UDP announce client keeps one socket per address family; it now belongs
  to the runtime it was opened on and is reopened for another. The daemon runs
  its announcers on one runtime, so this showed in the test process, where
  announce tests failed about one run in ten when run together.
- CI line coverage read 76% because the build cache still held the
  instrumented build of the removed standalone engine binary, measured with the
  rest. The cache starts afresh and the measure cleans first: 84.6%.

### Tests

- Mutation testing of the audit fixes found conditions no test could tell
  apart. Each now has a test that fails on the altered code: resuming an
  interrupted move onto its own path, onto a whole copy, after some originals
  were already removed, with a file never downloaded, with or without a
  category; giving it up; a graduation carrying back only what it moved; the
  info-dict and DHT nesting scanners on input cut short.
- Engine tests pick their ports below the ephemeral range, so another test's
  socket cannot take one between the check and the bind.

## v4.5.0 -- a passkey only goes to its own tracker

### Security

- The tracker announce made while a magnet resolves no longer follows a
  redirect: a 30x could replay the passkey-bearing URL to another host.
- The host a configured passkey (`[announce_passkeys]`) is matched against is
  read by the same URL parser the request is sent with. A crafted announce URL
  (`http://other\@tracker/...`) could have the tracker's passkey sent to
  another host.
- A `.torrent` fetched by URL (API, MCP, RSS, qBittorrent `urls=`) is fetched
  without a `Referer`: a redirect to a mirror no longer carries the download
  link, passkey included, to it.
- An announce URL with no path is never rewritten into a scrape URL, which
  could change its host.
- A tracker's error or warning that quotes the passkey back has it masked
  before it reaches the log or the UI.
- Outbound peer connections are capped at 50 new dials per second per engine
  by default (`max_dials_per_sec` in `[race]` and `[hoard]`). The pacer
  existed but defaulted to unlimited, so a tracker, PEX or DHT reply full of
  peers became the whole list of connection attempts at once: on an isolated
  bench a 2000-peer reply fired about 3100 SYN in one second, and about 37/s
  with the cap. The default applies to upgraded installs too, whose config
  file predates the key; an explicit `max_dials_per_sec = 0` keeps the old
  unlimited behaviour.
- A `.torrent` with two top-level `info` dicts is refused: the info-hash and
  the file list are always read from the same one.
- The numbers of a `.torrent` are checked rather than cast: a piece length
  that is not a positive 32-bit value, a negative file length, file lengths
  whose sum overflows, or a piece count that does not match the total size
  make it refused. A multi-file torrent with a file whose path names nothing,
  and a truncated bencoded list or dict, are refused as well.
- A block from a peer is kept only if that peer was fetching its piece. A
  peer that alone sent two pieces failing their hash is disconnected, and its
  address refused on that torrent until every piece of it is had (everyone
  behind the same address with it); a piece filled by several peers in
  endgame charges none of them.
- A tracker's answer (announce or scrape) is read up to 1 MiB and refused
  past it, instead of being held whole in memory; at most 1000 peers are
  taken from one answer; an error page is quoted from its first 800 bytes
  without reading the rest.
- A webseed range is read up to the size asked for and refused past it. A
  webseed redirect is no longer followed to a loopback, private or
  link-local address unless it stays on the mirror's own host.
- A peer listener whose `accept` keeps failing (out of file descriptors)
  backs off from 10 ms to a second between attempts, and logs the 1st, 2nd,
  4th... failure, instead of retrying at once: the retry loop held a core at
  100% and wrote a warning per turn.
- At most 32 inbound connections per source (an IPv4 address or an IPv6
  /64), and 4096 in all, may sit in the handshake at once; past that a new
  one is closed unread. Counted as `inbound_refused_busy` in the engine
  counters. Each inbound connection is logged at debug rather than info.
- An incoming encrypted (MSE) handshake whose PadC or initial payload is
  declared longer than 512 bytes is refused on that length, before anything
  is allocated or read.
- An engine's outbound dial queue holds at most 4096 peers. Peers arriving
  faster than the dial pacer lets them out are dropped and counted
  (`dial_queue_full`), not queued without limit; the next announce hands
  them back.
- Local Service Discovery only takes peers from announces whose source can
  be on the LAN (private, loopback, link-local or CGNAT IPv4; link-local or
  unique-local IPv6). Others are counted as `foreign_ignored`. An IPv6 LAN
  peer announcing from a global address is no longer picked up by LSD; its
  IPv4 announce still is.
- A connected peer's hole-punch `Connect` messages are acted on ten per
  minute at most; the rest are ignored and counted
  (`holepunch_connects_ignored`).
- A peer message's announced length is no longer reserved in full before
  its bytes arrive: the read buffer grows 32 KiB at a time, so a frame
  announced and never sent does not hold 256 KiB per connection.
- The web UI's event stream no longer waits on a page that stops reading,
  and the engine's event bus no longer keeps every event since for it. What
  the page cannot take yet is folded (the latest figures per torrent, every
  removal) and sent once it reads again.
- UPnP port mapping only fetches a description served by the device that
  answered the search, and only sends its mapping request to that same
  device. The description is read up to 256 KiB, without following
  redirects. A router whose search answer names its description by host
  name rather than by address is no longer used.
- `max_connections` now bounds inbound sessions too: an engine holding that
  many live sessions refuses a new inbound handshake (counted as
  `inbound_refused_cap`). It used to bound only the dials we made. An install
  whose engine runs above its ceiling will take fewer inbound peers after the
  upgrade; raise `max_connections`, or set it to 0 for no ceiling.

Each of these was reproduced by a failing test before the fix, except the
refusal of the address, which was shown on an isolated bench only.
- The node enrolment script (`install.sh`) checks the release archive against
  the SHA-256 published beside it and installs nothing if they differ or if
  there is none. The node's config, which holds its API key, is created
  readable by its owner only in every install mode, not just `--user`.
- The enrolment command printed on the Nodes page saves the script, checks it
  against the SHA-256 of the one the controller serves, and only then runs it,
  instead of piping the download straight into `sh`.
- The bare-metal installer (`packaging/install.sh`) gives `/opt/hydranos` to
  root, so the service account cannot replace a binary an administrator later
  runs with `sudo`; re-running it fixes an existing install. The config is
  kept at 0600.
- `hydranos-update --tag` accepts a release tag (`vX.Y.Z`) and nothing else.
  The updater also refuses an archive over 1 GiB instead of buffering it
  whole (hardened without a reproduction).
- The API's HTTP server gives a connection 30 s to send a request's headers
  and serves at most 1024 connections at once; further ones wait in the
  listen backlog. Responses, the event stream included, are not time-limited.
- rustls 0.23.46, rustls-webpki 0.103.15 and crossbeam-epoch 0.9.21, the
  versions their RustSec advisories name as fixed. CI now runs `cargo audit`.
- The systemd unit shipped in the tarball is sandboxed (`NoNewPrivileges`,
  `PrivateTmp`, `ProtectSystem=true`, kernel and control-group protections,
  an empty capability bounding set, four address families). An existing unit
  is never overwritten: the new one lands beside it as `hydranos.service.new`.
  The NET_ADMIN drop-in for managed WireGuard still applies.
- Builds are reproducible from the repository: GitHub Actions are pinned by
  commit SHA, base images by digest, and every cargo build is `--locked`. CI
  enforces it.
- Each release archive carries a signed build provenance from GitHub
  Actions: `gh attestation verify <archive> --repo Kheopsian/Hydranos` checks
  that it was built by this repository's release workflow. The updater and
  the enrolment script still check the SHA-256 only.
- The release purge workflow only acts on tag-shaped names (hardened without
  a reproduction).
- A Transmission library upload is written to disk as it arrives instead of
  held in memory (hardened without a reproduction).
- A private torrent's info dict is no longer served to peers over BEP 9: its
  metainfo comes from its site (BEP 27). For public torrents, a metadata
  block that does not exist is refused before anything is read, and the dicts
  recently served come from a bounded 32 MiB cache instead of a store read and
  a parse per request.

### Added

Privacy options. Every one of them is off, or keeps today's behaviour, unless
it is set.

- `announce_cleartext_passkey` = `warn` (default), `allow` or `refuse`: what
  to do with a passkey on a plain `http://` tracker. `warn` logs the tracker's
  host once and announces as before; `refuse` does not announce to it,
  scrape it or ask it for a magnet's peers, and shows a tracker error. It is a
  top-level key, above the first `[table]` of the config file.
- `[race]`/`[hoard]` `peer_encryption` = `allow` (default), `prefer` or
  `require`. `prefer` dials with MSE first and falls back to plaintext;
  `require` never connects in plaintext, in or out (RC4 on every byte, no
  zero-copy serving, and peers without MSE are lost).
- `[race]`/`[hoard]` `max_unknown_infohash_per_ip` (default 0, no limit):
  inbound handshakes for torrents this client does not have, per source per
  minute; past it the source is ignored for ten minutes. Everyone behind a
  shared NAT or VPN address counts as one source.
- `[race]`/`[hoard]` `webseed_private = false`: private torrents do not use
  the web seeds their `.torrent` lists.
- `[race]`/`[hoard]` `lsd_announce_seeds = false`: Local Service Discovery
  announces only torrents still downloading. A seed still connects to a local
  downloader that announces.
- `[race]`/`[hoard]` `dht_follow_seeds = false`: a finished torrent is not
  looked up on the DHT from the start; one already being looked up stops at
  the next peer its lookup finds, and is followed again if it is started or
  resumed while incomplete.
- `[race]`/`[hoard]` `listen_when_proxied = false`: an engine going out
  through a SOCKS5 proxy opens no listening port (no inbound peers, no seeding
  through a forwarded port).
- `[daemon] exit_probe = false` stops the exit-address lookup (the header,
  `/api/public-ip` and the Network check then read "unknown");
  `exit_probe_url` points it at another address-echo service.
- `[daemon] gluetun_verify` = `off` (default), `warn` or `block`: in gluetun
  mode, compare the exit address with the one gluetun reports at startup;
  `block` keeps the engines offline on a mismatch, or when the comparison
  cannot be made after four tries five seconds apart. The check is made once,
  at startup, and not repeated: restart the daemon to lift a block. Any other
  value is read as `off` and warned about by name.
- `[daemon] dns_no_host_fallback = true`: while the kill switch is armed, an
  engine pinned to an interface with no tunnel DNS does not fall back to the
  host's resolver; the engine's exit-address probe follows the same rule (its
  echo service name goes through the tunnel's DNS when there is one).
- `[daemon] private_files = true`: `hydranos.log` (and its rotations), the
  config file, `hydra.db` and `bench.db` (with their `-wal`/`-shm`/`-journal`)
  are created 0600, and existing ones are set to 0600 at startup. Anything
  reading them under another user then loses access. Downloaded files are not
  touched.
- `[daemon] health_detail_requires_key = true`: without the API key `/health`
  answers only its status and version (same status code), except while the
  catalogue is still loading: then `/health` (like `/api/startup`) gives the
  startup progress, uptime and engine ids without a key. `[daemon]
  metrics_require_key = true`: `/metrics` wants the API key (`X-Api-Key` or
  `?apikey=`).
- `[daemon] public_url`: the address the enrolment command on the Nodes page
  uses, instead of the `Host` the browser sent.
- `install.sh --harden` adds systemd sandboxing directives that leave data
  folders and WireGuard alone; `install.sh --listen ADDR` sets the node's
  `api_host` instead of `0.0.0.0`. `HYDRANOS_HEAP_PROFILE=off` in the image
  removes jemalloc's profiling settings from `MALLOC_CONF` (no heap dump on
  SIGUSR1).

### Changed

- **Tracker passkeys are read back masked.** `GET /api/settings`,
  `GET /api/announce/passkeys` and the response to its POST return `********`
  for each tracker that has one, like the other credentials. Saving the mask
  back keeps the stored passkey; a new value is written as before. A script
  that read a passkey back through the API no longer gets it.
- **The container no longer runs the daemon as root.** With PUID/PGID unset it
  runs as 1000:1000, as qBittorrent's image does; the entrypoint hands
  `/config` and the `/data` folder itself to that user at start, not what is
  inside `/data`. An install whose downloads were written by an older, root
  container must either `chown -R 1000:1000` them (or set PUID/PGID to their
  owner), or set `PUID=0` and `PGID=0` to keep running as root. A container
  granted `NET_ADMIN` (managed WireGuard) keeps it after the drop, with no
  extra setting; `HYDRANOS_CAP_NET_ADMIN=0` drops it.

### Fixed

- Hardened without a reproduction: the files pieces were written to are
  synced to disk before the resume sweep and the completion record save the
  bitfield that claims them (a completion syncs only its own torrent's files),
  so after a power cut a torrent cannot hold a piece marked verified whose
  bytes never reached the disk. A file whose sync fails is retried at the next
  sweep; the state is saved regardless.
- A download folder that cannot be created is reported as such, instead of
  as the failed open that followed it.
- The default piece budget (`piece_memory_mb = 0`) reads the memory limit of
  the cgroup the daemon runs in, so a systemd `MemoryMax=` bounds it; it used
  to see only a container's own limit and otherwise sized itself on the whole
  machine.
- A graduation, or a move across filesystems, interrupted after taking the
  torrent out of its engine (a kill, an OOM, a power cut during the copy) is
  finished when its job runs again, instead of failing with the torrent in no
  engine and its resume record gone. A destination file that is not its own
  copy makes it give up instead, with every file and the torrent back where
  they were.
- The store reconcile no longer deletes the row, metainfo included, of a
  torrent that a graduation or move has taken out of its engine on purpose.
- A state row that cannot be read is kept as a refused record: the torrent
  used to come up missing and its store row was then deleted as an orphan.
- A read racing a piece write no longer caches the old bytes over the piece
  just written, which were served for it until the block expired.
- A torrent leaving its files (a move, a graduation, a new save path) drops
  their cached descriptors, which kept the space of the unlinked originals in
  use.
- A peer repeating its bitfield no longer inflates piece availability for the
  life of the torrent.
- Hardened without a reproduction: the race drain and the store reconcile run
  on the blocking pool, and so do the reads and hashes of a recheck, instead
  of holding async workers for a whole pass.
- Hardened without a reproduction: one recheck at a time per torrent, and a
  start no longer overwrites a recheck's Checking status.
- Hardened without a reproduction: the state sweep commits 2000 rows at a
  time, so a shutdown flush cut short keeps what it committed.
- Hardened without a reproduction: an `ip` or `wg` command that does not
  return within 20 s is stopped, including on the way out.
- Hardened without a reproduction: a file that can be read but not written
  (read-only mount or permissions) is served.
- Hardened without a reproduction: the stats emitter forgets removed
  torrents; a huge `piece_memory_mb` saturates instead of wrapping; the
  `file_pool_size` notice no longer points at `aio_threads`, which sizes
  nothing.

### Removed

- The standalone `typhon-engine` binary, its JSON-RPC socket and the
  `tokio-console` build feature that only it used. The daemon has run the
  engine in-process since 4.0; the binary was built by the release workflow
  but shipped in no tarball or image.
- `proto/hydra_agent.proto`, the 3.x agent channel's definition.

### Correction to v4.4.4

Its notes said each fix was reproduced on an isolated bench first. Four were
(bencode crash, info-hash spoof, `find_dict_end` loop, zero-click XSS); the
other three (`.` name, out-of-range Request, nested DHT packet) were hardened
without a reproduction.

## v4.4.4 -- the CVE sweep: a forged .torrent, peer or DHT packet is held off

### Security

Found by cross-reading the published CVEs of other BitTorrent clients
(Transmission, qBittorrent, Deluge, rTorrent, Vuze, aria2, BitComet, KTorrent,
libtorrent) against this code, then reproduced on an isolated bench before the
fix and confirmed gone after it.

- **The web UI no longer runs script from a tracker, category, tag or folder
  name.** A tracker host taken from a `.torrent` was spliced raw into a chip's
  inline `onclick`, and a folder name into the path picker: a crafted name
  executed in the page -- with no click -- and could read the API key from
  local storage. The hostile values now go through the escaped `data-*`
  attribute the handler reads back, never into inline JS. A `Content-Security-Policy`
  and `X-Frame-Options: DENY` are set as well (frame-ancestors, object-src,
  base-uri; a stricter script-src is left for a reviewed UI change).
- **A `.torrent` can no longer borrow another torrent's identity.** The
  info-hash was taken from the first `4:info` found anywhere in the file, so a
  string field (`comment`) holding `4:infod...e` set the hash while the real
  files came from the true `info` dict -- confusing dedup, cross-seed and the
  path-overlap guard. The hash is now read from the real top-level `info` key.
- **A forged string length in a `.torrent` can no longer spin a core forever.**
  The raw info-dict scanner advanced by `1 + len` without a checked add, so a
  near-`2^64` length wrapped the cursor backwards into an infinite loop. It is
  now a checked add with a depth cap.
- **A DHT node can no longer crash the client with one nested packet.** The
  KRPC decoder recursed without a depth limit; a 16 KiB datagram of nested
  lists would overflow the stack. A structural pre-scan now rejects anything
  nested past 100 before it is decoded.
- **A peer can no longer force a huge allocation with an out-of-range Request.**
  A seeding torrent answered a Request for any piece index; an index past the
  end underflowed the read-size arithmetic into a multi-gigabyte buffer. The
  index and block range are now bounded, with a checked subtraction behind them.
- **A forged redirect can no longer carry a passkey to another host.** The
  announce and scrape clients followed redirects, replaying the passkey-bearing
  URL to an attacker-chosen `Location`; they no longer follow redirects.
- **A `.torrent` named `.` is refused**, closing a path-overlap ambiguity, and
  the CSV export's bencode walker is depth-capped like the others.

## v4.4.3 -- a peer can no longer crash the client, and two hardlink columns

### Security

- **A peer or a tracker can no longer crash the whole client with one
  malformed message.** The bencode decoders read a peer's extension handshake,
  a tracker's announce or scrape reply, and `.torrent` files, and they recursed
  without a depth limit: a message that is nothing but opening tokens
  (`llll...`) overflowed the stack and aborted the entire process -- every
  torrent at once -- not just the one connection. It needed no authentication
  and worked on private torrents too. Nesting is now capped, and string lengths
  can no longer overflow into an out-of-bounds read.

### Changed

- **The hoard list has two hardlink columns instead of one.** The column that
  said "Hardlinks" counted only the names held outside Hydranos, and is now
  called **External hardlinks**: 0 there still means removing the torrent loses
  nothing. The new **Hardlinks** column counts every other name of the files,
  Hydranos's own cross-seeds included, so a cross-seed reads 1 in Hardlinks and
  0 in External hardlinks. Both are optional columns, sortable, with unmeasured
  torrents last. The page rows carry the raw `link_count` (the highest `nlink`
  of the torrent's files, the field a workflow condition reads); the column
  shows it minus one.

### Fixed

- **An add with `skip_checking` on files that are not there is an error, not a
  seed.** The flag vouches for the bytes, and Hydranos also took it to vouch
  for the path: a save path one folder too deep, or a file of the wrong size,
  came up "seeding 100 %", with no error, and was announced to the tracker as
  a seed that could serve nothing. Each file is now looked up at the add (one
  `stat`, the data is still not read): missing or of another size, the torrent
  goes to the error state, names the file and the size found, and says nothing
  to any tracker. Resuming it does not make it a seed again; moving it to the
  right folder and rechecking does. Only the add is checked, not a restart.
- **Resuming a torrent whose data has gone no longer announces it as a seed.**
  The same holds for a torrent parked in error because a read found its files
  missing: a resume used to put it back to seeding while it still refused
  every piece, so trackers were told of a seed that served nothing. It now
  stays in error until a recheck finds the data.
- **The torrent panel shows why a torrent is in error.** The detail route
  never sent the message, so the panel read "unknown error" for every one.
- **A stopped torrent shows what the engine is really doing.** A torrent the
  user stopped was listed "stopped" even while the engine downloaded or seeded
  it, so the one sign that the stop had not held was hidden. The list, the
  qBittorrent API and workflow conditions now report the engine's own state
  when it is moving bytes; a halted torrent still reads "stopped" or
  "queued" as before.
- **A torrent the user stopped is stopped again if the engine runs it.** On a
  large batch of torrents added stopped, a few hundred downloaded anyway; the
  cause is still being looked for. The queue pass now puts the user's stop
  back within 30 s and logs `stopped by the user but running in the engine`.
  It runs wherever a download or seed limit is set, which the default
  configuration does.
- **A stopped torrent takes no peer connection.** An incoming handshake for a
  stopped torrent is closed unanswered, as for a torrent Hydranos does not
  have, and stopping a torrent ends the sessions it had, as qBittorrent does.
  Before, a stopped torrent kept its peers and accepted new ones; it neither
  sent nor asked for data, but the instant its stop was lifted the transfer
  resumed with all of them.

## v4.4.2 -- a slow disk cannot fill the RAM, a fresh install downloads at once, and the last blockers before a wider announcement

### Security
- **The password in `announce_proxy` no longer goes out in clear.**
  `GET /api/settings` and `GET /api/network/mode` answer
  `scheme://user:********@host:port`, as they already did for the SOCKS5
  passwords; a save that posts the mask back keeps the real password.

### Fixed
- **A fresh install downloads from its first start.** The engines looked for
  the database before it had been created, ran their first session without
  the piece hashes it keeps, and refused every piece downloaded ("cannot
  write to disk: no piece hashes") until Hydranos was restarted once.
- **A disk slower than the network no longer fills the RAM.** Each peer
  connection could hold a whole piece waiting for its write, with nothing
  bounding the sum: on a 30 MB/s disk with 16 MiB pieces and many peers the
  engine reached 24 GB in five minutes and climbing, and a Raspberry Pi ran
  out of memory on its first big download. Each engine now has a download
  memory budget (`piece_memory_mb`, 0 = an eighth of the memory available,
  the container's limit if it has one, at least 256 MiB) covering the pieces
  being downloaded and the pieces waiting to be written; over it, no new piece
  is started until writes catch up. New metrics `hydra_piece_write_bytes` and
  `hydra_piece_budget_bytes`.
- **Force download starts a torrent the user stopped**, as qBittorrent's
  force start does. It only marked it forced, and a stopped torrent stayed
  stopped. The start goes through the same path guard as Start.
- **A filtered `GET /api/hoard/torrents` (or race) with an `offset`** no
  longer loops forever once the filter matches 5000 torrents or more: the
  caller's `offset`/`limit` pinned every internal page to the same rows.
- **The first-run setup posted while the daemon is still starting** gets a
  503 saying how far the start is, instead of "Setup failed (405)".
- **Saving an RSS rule from the RSS tab keeps its tags.** The form sends no
  `torrentParams`, and the save emptied them.
- **`[rss] enabled = false` stops a manual refresh and Download too** (409),
  not only the background worker.
- **Managed WireGuard removes the tunnel's source-address rule when it takes
  the tunnel down.** The `from <address>` rule named no device and stayed
  behind; one brought back up next to an interface holding the same address
  kept a rule it must not have. Rules now go by the tunnel's own table.
- **The systemd unit says how to grant `CAP_NET_ADMIN`**, which managed
  WireGuard needs: two commented lines to add with
  `systemctl edit`. Left off by default, and the missing-privilege message
  says so.
- **Advanced settings:** the hints show what a fresh install ships (hoard
  `max_connections` 12000, `max_uploads_per_torrent` -1,
  `inactivity_timeout` 20; `create_torrent_folder` off); the live
  `[vpn_speedtest]` keys (`interval_secs`, `duration_secs`, `iperf3_port`)
  are listed again, not hidden as dead; the Network tab's keys in `[daemon]`,
  `[proxy]` and `[network]` are no longer listed beside it; and
  `max_uploads_per_torrent`, `peer_timeout` and `active_downloads` can be set
  on a file that lacks them.
- **Reset to defaults says that it turns the kill switch off** and puts the
  network back to Direct.

## v4.4.1 -- moves that keep their data, torrents that cannot lose their row, and watched folders on network shares

### Fixed
- **Set location, a category move and the workflow "move files" no longer
  re-add the torrent as complete.** The data was moved, then the torrent was
  added back in seed mode: an incomplete one was marked complete, edited
  trackers were lost and the counters went to zero. The move now carries the
  torrent's own state across, as a graduation does.
- **Duplicate to engine** refuses (409) a source that is not complete or is
  still being checked, instead of seeding a copy of missing data.
- **A drain graduation checks its destination first** and leaves a torrent
  where it is when another torrent already holds that name, instead of
  writing over it.
- **Start goes through the same path guard as a recheck**: a torrent no
  longer starts writing into files another torrent owns.
- **A torrent added while the store reconcile was listing its rows lost its
  row** and went on running with no metainfo, refusing every piece with
  "cannot write to disk: no piece hashes" -- a message that pointed at the
  disk and was wrong. The reconcile now lists the rows before looking at the
  engine, and spares a row written in the last ten minutes.
- **A torrent the engine runs with no store row can be removed**
  (`DELETE /api/torrents/:hash`). It answered 404 there and "Ok." with
  nothing done through the qBit shim, and a re-add was refused as already
  added: only a restart removed it.
- **The first announce after a graduation or a move to another engine** no
  longer reports the torrent's lifetime bytes as this session's.
- **Saving a category without `mode`** keeps its mode, instead of turning it
  into a race category the drain could purge.
- **Renaming a category** follows it everywhere it is named -- graduation
  targets, RSS rules, watched folders, workflow conditions and actions,
  pending magnets and queued jobs -- not just the torrents' labels. The
  answer lists what followed.
- **Force Start** works under a download queue (it answered 409 with the
  hoard's default of 10 active downloads), and a forced torrent runs past the
  limit without counting against it. **Force download** actually starts the
  torrent; it only set a flag nothing read.
- **`POST /api/torrents` answers 400 or 409 for a refusal** -- disk full,
  `path_collision = refuse`, an invalid magnet -- and keeps 500 for a store
  failure.
- **Secrets are masked** in `GET /api/network/mode`, `/api/network/egress`
  and `/api/settings` (SOCKS5 passwords, the gluetun API key). Saving the
  mask back keeps the stored value.
- **Watched folders on a network share.** All folders were scanned in turn
  on one thread, and a share that stops answering does not fail -- it waits
  in the kernel -- so one stuck folder stopped every folder, a local one
  included, with every status left at zero. Each folder now scans on its
  own; one with no answer for 60 s says so on its row. The status also shows
  how many files the last scan saw ("seen 0" while files are dropped in
  points at the mount), and "not scanned yet" instead of zeros.
- **Watched folders on Windows** accept a UNC share (`\\server\share\watch`)
  and `C:/...`; only `X:\...` was taken. Saving the list keeps a folder's
  forced engine.
- **Reloading the page on Config** showed an empty watched-folder list (and
  IP filter): they loaded on a click only. One Save on that empty list
  erased every folder.
- **Filter chips keep their width** when a filter narrows their counts, so
  the chip under the cursor stays the one aimed at.

## v4.4.0 -- RSS, download order, qBittorrent's queue and share limits, and the 4.3 gaps closed

### Added
- **Scrape for torrents not announced yet.** A torrent waiting behind the
  boot sweep of a large library, or stopped, showed 0 seeders / 0 leechers,
  which reads as a dead swarm. Every 5 minutes each engine scrapes up to
  5000 such torrents (BEP 48 over HTTP, BEP 15 over UDP, 50 per request, one
  request per tracker every 2 s, again after an hour if still unannounced).
  Counts only: it fills the swarm columns and nothing else -- the announce
  record, the scheduler, the race timeline and the trackers tab never see
  it. Same interface, proxy and passkey override as the announces; nothing
  while the engine holds its trackers (`start_paused`), nothing to a tracker
  whose breaker is open, no UDP scrape behind a proxy.
- **The Benchmark tab's line test and A/B comparison are real.** "Run now"
  runs iperf3 against `[vpn_speedtest] iperf3_server`, upload then
  download, from the race engine's interface (so a tunnel measures the
  tunnel), and shows what the torrents moved meanwhile; the result and its
  history are kept in bench.db, and `interval_secs` repeats it on its own.
  It said "ok" and measured nothing before. Behind a SOCKS5 proxy it refuses
  with the reason. `iperf3_port`, `duration_secs` and `interval_secs` are
  read again: ⚠ a file that kept 3.x's `enabled = true` and
  `interval_secs = 3600` runs a test every hour again after the upgrade
  (each one saturates the line for twice `duration_secs`); set
  `interval_secs = 0` to keep "Run now" only. "Compare" averages, peaks and p95s every sampled metric over
  two periods; it answered zeros. `/api/benchmark/race-snapshots/:hash`
  serves the recorded snapshots instead of null.
- **Slow torrents leave the queue's count**, qBittorrent's "do not count
  slow torrents in these limits": with `dont_count_slow_torrents = true`, a
  download under `slow_torrent_dl_rate_threshold` (a seed under
  `slow_torrent_ul_rate_threshold`, KiB/s, 2 by default) for
  `slow_torrent_inactive_timer` seconds (60) keeps running but no longer
  holds a slot in `active_downloads`, `active_seeds` or `active_limit`, and
  the next torrent in the queue starts. A release stuck at 99 % waiting for a
  seed no longer takes one of five download slots, so the ceiling can stay
  small. Off by default, applied live, per engine in Settings, and read and
  written by qBittorrent's `app/preferences` / `app/setPreferences`.
- **TRIM after drain**, per race volume, off by default: once a drain pass
  has deleted torrents, the volume is trimmed on a thread of its own, and the
  panel shows when and how long, or why it was refused (no
  `CAP_SYS_ADMIN`, ZFS, a network share, a hard disk). An SSD that is never
  trimmed treats every deleted race as live data: measured on a WD SN700 at
  79 %, 161 MiB/s sequential write and 199 ms average latency before one
  `fstrim`, 679 MiB/s and 47 ms after. Below the download rate, the dirty
  pages pile up until the kernel throttles every writer of the machine.
- **RSS feeds and automatic download rules**, qBittorrent's: feeds
  (RSS 2.0 and Atom) in folders, fetched every 30 minutes by default
  (never under 5), the newest 200 articles kept with their read state;
  rules with Must contain / Must not contain (spaces = AND, `|` = OR,
  wildcards, or regular expressions), an episode filter (`1x2;8-15;30-;`
  or `S01E01-S01E10`), ignore days, the smart episode filter, a category,
  a folder and add paused. A rule's article is added by the same path as
  any add -- the category picks the engine and the folder, the path claim
  and dedup run -- and every add or refusal is in the workflow activity
  with its reason. An article taken once is never taken again, even
  republished under a new guid. A private feed carries the passkey: it
  and its `.torrent`s are fetched by the way out of the engine the torrent
  goes to (its tunnel, interface, proxy or announce proxy), never by the
  default route behind it, and not at all when the kill switch keeps that
  engine off the network -- the feed says why. URLs are never logged
  whole. An RSS tab, `/api/rss/*`, and qBittorrent's `/api/v2/rss/*` in
  the shim (`addFeed`, `items`, `setRule`, `matchingArticles`...).
  `[rss] enabled = false` turns it off.
- **Download order: file priorities, sequential, first/last piece first.**
  A file can be set Normal, High or Maximal (qBittorrent's 1/6/7): the
  pieces of the higher files are fetched first, rarest first within a
  priority, and a piece shared by two files takes the higher one.
  Sequential fetches pieces in order, still several at a time, with the
  same endgame; first/last piece fetches each file's two ends before
  anything else. Per torrent, kept across restarts and engine moves, in
  the Content tab and the context menu, at
  `/api/torrents/:hash/download-order`, the `download_order` selection
  action, and the qBittorrent shim (`filePrio`, `toggleSequentialDownload`,
  `toggleFirstLastPiecePrio`, real `priority`, `seq_dl`, `f_l_piece_prio`,
  `sequentialDownload` / `firstLastPiecePrio` at add).
  **The order, never the set:** every file of a torrent is always
  downloaded. Priority 0 ("do not download") stays refused (409): Hydranos
  is a seeding client, and a torrent left incomplete by choice is one it
  could never seed. A torrent left at the defaults pays nothing -- no
  allocation, the picker takes the path it always took -- and a complete
  one keeps and shows the settings with nothing left for them to act on.

### Fixed
- **qBittorrent shim `num_incomplete`** is the tracker's leecher count, as
  `num_complete` is its seeders. It was the connected peers, so a swarm of
  7 leechers read 0 on any torrent with no connection open.
- **qBittorrent shim, magnets added with options**: `upLimit` / `dlLimit`,
  `sequentialDownload`, `firstLastPiecePrio` and `contentLayout` were
  dropped for a magnet (it had no torrent yet to apply them to). They are
  now kept with the request, across a restart, and land on the torrent once
  the metadata is in; `NoSubfolder` on a magnet that turns out multi-file
  fails the request with that reason instead of a silent layout change.
- **`transfer/info` and `sync/maindata`**: `dl_info_data` / `up_info_data`
  are this session's bytes, as qBittorrent's. They were a sum of lifetime
  counters over the loaded torrents, which fell by a torrent's whole
  history each time one was removed. `dht_nodes` is the real routing-table
  size instead of a constant 0.
- **A torrent no longer overwrites another torrent's files.** Two different
  torrents naming the same folder and file names -- a re-upload that kept the
  release name, an encode published twice under one title -- shared the
  path: the second one rechecked the first one's files, fetched the pieces
  that differed and wrote them in place. The first never rehashes what it
  verified, so it went on seeding the mix, and whatever read the file played
  it broken. Measured on a 1.09M-torrent library: 14 such paths, a whole
  season among them, broken for seven weeks with nothing logged. An incoming
  torrent whose files another torrent holds with other bytes now goes to a
  folder of its own next to the one it asked for (`<name> [<hash>]`); every
  file whose pieces verify against the existing one is hardlinked in, so only
  what really differs is downloaded. Same size is not taken for same bytes:
  the files are hashed first. A torrent sharing the very same bytes
  (cross-seeding) shares the path as before. `[dedup] path_collision` =
  `isolate` (default), `refuse`, or `legacy` (the old behaviour).
- **A recheck no longer fetches over a file another torrent holds with other
  bytes** (the Verify button, the qBittorrent recheck the *arr call after an
  import): those files are hashed first, and if they differ the torrent stays
  paused in error, saying why, instead of downloading into them. A file a
  new torrent finds on disk that nobody seeds but is hardlinked elsewhere
  (the *arr library) is proven the same way before anything is fetched.
- **A move onto files already at the destination is refused**
  (`destination_taken`): `rename` replaces its target without a word, so a
  move or a category change onto another torrent's file of the same name
  destroyed it.
- Shared paths found by these checks are reported as `path_collision` in
  `/api/health/anomalies`.
- **A hoard download no longer flaps to "seeding 100 %"** when race holds
  the same hash: the hoard list ignored which engine a live update came
  from, and a race removal could drop the hoard row too.
- **Deleting a torrent with its files deletes them when another engine
  holds the same hash from a payload of its own** -- a race grab that the
  *arr also fetched into the hoard, for instance. The files went only with
  the last copy listed, so the race copy's files stayed on disk for a hoard
  copy that never read them, and the race volume filled with orphans the
  drain could not see. Files are now kept only when another torrent, this
  hash's other copies included, reads the very same path. Removing a torrent
  from every engine at once now deletes each copy's own files too.
- **Moving a torrent's data is refused when its copy in another engine
  reads the same files** (two engines seeding one payload). The check for
  files another torrent reads skipped every torrent of the same hash, so the
  move went ahead and left the other copy serving files that were gone.
- **The hardlink index no longer doubles the client's memory.** At a million
  torrents it held one full path per file -- seven and a half million of
  them, 1.8 GB -- for the whole of a sweep, and every refresh of the
  Hardlinks column (every ten minutes during a sweep) and every workflow pass
  on links built a second copy of everything, plus every stored measurement
  as strings: about 4 GB more for a minute, every few minutes. On a
  1.09M-torrent library the resident memory went from 5.8 GB to 9-14 GB the
  day the index arrived. Paths are now resolved a batch at a time and
  dropped with it, stored measurements are read row by row, and files are
  counted by an 8-byte key instead of their path. The numbers are the same:
  the column, `external_links`, `link_count`, `freeable_bytes` and the disk
  usage figures are computed as before.
- **A choke no longer strands pieces, and downloads no longer stall on
  it.** The requests a choke voids (BEP 3) were forgotten rather than kept:
  after the unchoke the piece waited forever for blocks nobody asked for
  again, the download stalled, and the piece stayed reserved for the life
  of the connection. They are now asked again first. Pieces a choking peer
  had sent nothing of go back to the swarm at once.
- **Download memory.** A piece being fetched no longer reserves its whole
  size (4-16 MiB, zero-filled) the moment a peer is asked for it; it costs
  the blocks actually received. On a 1.1M-torrent library a heap profile
  put 17.3 GB of a 24 GB heap under the piece reservations, growing by
  ~0.5 GB/h with nothing else moving. New gauges
  `hydra_pieces_in_flight` and `hydra_piece_buffer_bytes` (per engine, in
  `/metrics`, `/api/engines` and the five-minute allocator line) show what
  downloading holds.
- **A peer that stops sending lets go.** A piece with no new block from its
  peer for 120 s is given back and its requests cancelled, even while the
  peer stays connected and keeps sending Haves. A BEP 6 Reject gives the
  piece back.
- **Endgame no longer throws blocks away.** A second peer joining one of
  the last pieces used to reset it; it now joins, is asked only for the
  missing blocks, and the piece is written once.
- **Removing a torrent frees its download at once.** Its peer sessions now
  end, and it no longer keeps reserving pieces whose blocks were being
  discarded.

## v4.3.2 -- managed WireGuard that holds, a kill switch that follows the mode

### Added
- **Prometheus `/metrics` is a real exporter**: per engine (extra engines
  included) torrents by state, rates, bytes, peers, seed size, announces by
  tracker and outcome, the announce queue, limits in force, memory, uptime;
  read from counters, never a scan of the library per scrape.
- **The API port opens at once and the startup screen shows the real
  restore**: `/api/startup` reports each engine's restored/total; other
  routes answer 503 with `Retry-After` until the load is done. A stop during
  the load is heard and flushed.
- **Moves to a node are jobs**: kept across a restart, cancellable, shown
  with the node's progress; the local copy goes only once the node holds all
  of it.
- **Edit a node and rotate its key** (`PATCH /api/nodes/:name`,
  `POST /api/nodes/:name/rotate-key`); the node mints the new key.
- qBittorrent API: `torrents/setLocation`, `setForceStart`, `filePrio`,
  `sync/maindata` (full updates), `torrents/count`, `app/defaultSavePath`;
  `rename` and the queue-position routes answer 409 with the reason.
- Extra engines (`[[engine]]`) on the Overview, in the Benchmark and in the
  Records. A **Sign out** button.
- **Local Service Discovery (BEP 14)**, per engine (`enable_lsd`, on for
  race and off for hoard by default). Only torrents an engine is downloading
  or has peers for are announced, at most one small multicast datagram a
  second whatever the library's size, each torrent once per 5 minutes; never
  a private torrent, never behind a SOCKS5 proxy. LAN peers are dialled like
  any other. The qBittorrent API's `preferences.lsd` is real.
- **A kill switch that follows the network mode.** Off in direct mode, which
  does not change, and armed in SOCKS5, PROXY v2, WireGuard and gluetun.
  `[daemon] kill_switch = false` disarms it on purpose; `true` arms it even in
  direct mode. An engine with no tunnel, no interface and no proxy is
  **blocked**: never put on the network (no listener, no dial, no announce, no
  DHT, no LSD, no port mapping) unless its section says `allow_direct = true`.
  Inside gluetun, an engine pinned to another interface than the namespace's
  is blocked. The reason is given at startup, in the Network tab and on
  `/health`, which reports `degraded`, never `unhealthy`.
- **The daemon's own requests have an exit too**: tracker lists, IP filter
  lists, the update check and `hydranos-update`, webhooks and `.torrent`
  URLs. `[daemon] egress` = `auto` | `direct` | `proxy` | `engine:<id>`; on
  `auto` they follow the mode: the race engine's proxy or tunnel (else the
  first engine that has one), direct inside gluetun, direct (and
  `[daemon] bind_interface` if set) in direct mode. `[proxy]` (SOCKS5,
  `socks5h`) is used with `egress = "proxy"`. With the kill switch armed, an
  exit that cannot be found is refused, never replaced by the default route.
  `hydranos-update` resolves it the same way.
- **One summary, the same everywhere**: a line per engine (covered by X,
  direct on purpose, or BLOCKED and why) and one for the daemon's requests,
  in the startup log, on `GET /api/network/mode` (`kill_switch`) and
  `GET /api/network/egress`, and in the Network tab, where the egress and
  the kill switch are also set.
- **Share limits, as in qBittorrent.** Per engine (`max_ratio`,
  `max_seeding_time`, `max_inactive_seeding_time`, `share_limit_action` =
  stop / remove / remove with files) and per torrent (right-click > Share
  limits…, `/api/torrents/:h/share-limits`, selection action `share_limits`,
  qBittorrent `setShareLimits` and `ratioLimit`/`seedingTimeLimit` on add).
  Off by default. A limit never acts before the tracker's declared minimum
  seed time (`announce_min_seed_hours`), not even to stop: a client that
  removes stopped torrents would otherwise turn it into a hit-and-run.
- **Queueing, as in qBittorrent**: `queueing = true` turns on `active_seeds`
  and `active_limit`; seeds are queued oldest first and only the ones the
  queue parked are restarted. Off by default, so a 3.x file carrying
  `active_seeds = 50` does not stop a whole library. `active_downloads` now
  applies live.
- **Managed WireGuard.** Upload a `.conf` (stored 0600, its keys never sent
  back), give each engine its tunnel: an interface `wg-<engine>` with its own
  routing table, and only that engine's sockets in it. NAT-PMP port
  forwarding (Proton and generic) with announces held until the first port
  is known, TCP and UDP mapped, renewed at half-lease. A tunnel that is down
  leaves its engine with no network, never on the default route. Needs Linux
  and `NET_ADMIN`; refused with the reason otherwise. Each engine gets a
  tunnel, **Direct (default interface)**, or nothing, which blocks it
  (`assignment` on `/api/network/wireguard/engines`); a tunnel chosen without
  its file blocks the engine too. A NAT-PMP port is TRANSLATED by the
  gateway (Proton sends the public port to the port asked for): the engine
  keeps listening on its own port and tells trackers -- and peers, in the
  BEP 10 handshake -- the public one, and a
  renewal asks for the same mapping, so the port no longer changes every 30
  seconds. What the kernel answers on its own for the tunnel's address (a TCP
  reset on a closed port, an ICMP reply) goes back through the tunnel, never
  by the host's default route. Tested end to end against Proton: the
  forwarded port reachable from outside, nothing leaving by the default route
  with the tunnel up, blocked or removed.
- **Speed limits that actually limit.** `upload_rate_limit` and
  `download_rate_limit` per engine (bytes/s, applied live), a cap per torrent
  (right-click > Limit rate…, `/api/torrents/:h/limits`, selection action
  `limits`) saved with the torrent, and one client-wide cap. Lock-free token
  buckets; a torrent with no cap allocates nothing.
- qBittorrent API speed-limit routes: `torrents/setUploadLimit`,
  `setDownloadLimit`, `uploadLimit`, `downloadLimit`, `transfer/*Limit`, and
  `upLimit`/`dlLimit` on add.
- The choker is back as an opt-in (`choking = true`, `max_uploads_per_torrent`
  slots), switched live. Off by default: on a large library it can cut total
  upload by an order of magnitude.
- `announce_proxy` and `announce_ip` per engine. Announces, magnets and
  webseeds go through the engine's proxy (`socks5h`: the tracker's name is
  resolved by the proxy); `TYPHON_ANNOUNCE_PROXY` stays as a global fallback.

### Fixed
- `POST /api/network/mode` keeps the fields it is not sent. They were read as
  0 or empty: a client sending only what it changed was refused (race port 0)
  or emptied the proxy. The Network tab sends every field and was not hit.
- The port peers are told to call back on (BEP 10 `p`) is read when the
  connection opens. It was the port of the first bind, so after a listen-port
  change (gluetun's rotation included) peers learnt by PEX dialled the old one.
- The detail panel's peer list no longer runs off its card: nine columns are
  wider than the panel, and the Uploaded, Flags and Ban columns were cut off
  with no way to reach them. It scrolls inside the card, one line per cell,
  and fitting the columns no longer cuts uppercase headers ("PROGRE...").
- **`/health` always said `healthy`.** It checks the store and the
  engines' listeners: `healthy`, `degraded`, `unhealthy` (503), or `starting`
  (200) while loading. `install.sh` waits past `starting` before enrolling.
- **The Logs tab's filters were ignored and Live never showed a line.**
  Filters apply on the server and the live tail follows new lines.
- **`/api/health/anomalies` and the MCP `health` tool were mostly zeros**:
  a real invariant scan runs every 5 minutes; fictional fields are gone.
- **A live listen-port change moved only TCP and was lost at restart; a port
  in use killed the listener.** The new TCP and uTP sockets are bound first,
  the change is saved, and a refused port leaves the old one listening.
- **"Check what actually happens" could not see a leak.** It compares what
  each engine's trackers and peers see by the engine's own path with the
  default route, and reports `LEAK` when they match for a tunnelled or
  proxied engine. `/api/port-forward` reports real values.
- **Automatic port forwarding mapped TCP only**; UDP (uTP, DHT) is mapped
  too and follows a live port change.
- The header's Network panel named every engine `local`; rows carry the
  engine id and say what the colour means.
- `/api/provenance` is written by qBittorrent and Transmission imports.
- Tracker health ignored extra engines; the Benchmark's "Peers Race" card
  showed the torrent count.
- **Tracker lists, IP filter lists, the update check, webhooks and `.torrent`
  URLs left by the default route**, from the home address, even with every
  engine in a tunnel.
- **In a managed WireGuard tunnel, tracker names were resolved by the host's
  resolver.** They are now resolved by the `.conf`'s DNS, through the tunnel;
  a `.conf` without `DNS =` is reported as a name leak.
- The network check probed a tunnelled engine by the default route and
  reported the home address as the one trackers see.
- **A torrent's Content tab shows what each file has downloaded and what is
  missing.** It listed paths and sizes only. Unfinished files come first; the
  qBittorrent API's `torrents/files` progress uses the same per-file count,
  by bytes rather than by whole pieces. The summary line no longer says
  "seeding, no piece map" on every torrent, downloading ones included.
- **The SOCKS5 proxy (`socks5_outbound_*`) was never handed to the engine**:
  every peer connection left directly. It now covers every outgoing
  connection, IPv4 and IPv6.
- **A peer dial the SOCKS5 proxy refused fell back to a direct uTP
  connection**, from the host's own address. With a proxy, a refused dial is
  dropped and outgoing uTP is off.
- The PROXY-v2 listener never started in Hydranos and its trusted sources
  were not applied; it now starts, pinned to the engine's interface, with the
  engine's peer id.
- The Network tab remembers the mode chosen (`[network] mode`, WireGuard
  included), removes the previous mode's keys, asks for a restart only when
  one is needed, and reads back which engine follows the gluetun port.
- `peer_timeout` is read (every peer used 300 s). Absent or 0 means 300 s;
  values under 120 are raised to 120, so the old template's 30/20 do not
  shorten anything.
- The engine RPC `set_upload_limit` / `set_download_limit` did nothing.
- The network-storage banner appears when the data directory is on a
  network filesystem; the server never reported it.

### Changed
- Double-clicking a column edge to fit every column no longer leaves an
  empty band on the right when the columns need less than the screen: the
  Name column takes the rest.
- Race tab: a volume's quota sits at the end of its Auto drain line instead
  of on a line of its own.
- **`bind_interface` is Linux-only.** On Windows and macOS peer
  connections left by the default route; it is now refused with the reason,
  hidden in the Network tab, and an engine whose file still sets it stays off
  the network rather than half in the tunnel.
- qBittorrent API: `setPreferences` applies speed limits, `dht`, `pex`, the
  active counts and `save_path` (other keys are logged as having no effect);
  `properties` reports the `.torrent`'s date, creator and comment, peers,
  ETA and averages; `torrents/add` honours `contentLayout`/`root_folder`,
  `autoTMM` and `stopCondition`.
- No UPnP/NAT-PMP mapping on the home router for an engine pinned to another
  interface, behind a proxy or behind gluetun: that port would publish the
  host's address. Webseeds of an engine pinned without a proxy are pinned to
  its interface instead of switched off.
- **Behind a SOCKS5 proxy the DHT is off**, as in qBittorrent: it is plain
  UDP and would publish the host's address. PEX stays on. The Network tab
  says so when the proxy is saved. The DHT socket is now pinned to the
  engine's interface when one is set; it always used the default route.
- **The qBittorrent API reports the real `uploaded`, `ratio`, `share_ratio`,
  `total_uploaded`, `total_downloaded` and `seeding_time`.** They were 0 for
  every torrent. A Sonarr/Radarr seeding goal or an autobrr ratio rule will
  now act on them.
- UDP trackers behind a proxy are refused with the reason shown on the
  tracker, and the Network tab warns when the proxy is saved: SOCKS5 has no
  UDP here (no UDP ASSOCIATE).
- **Every configuration key Hydranos accepts but ignores is named at
  startup**, one warning per key, with why and what to use instead: the 3.x
  `[[agent]]` blocks and `agent_token`, `listen_interfaces`,
  `[race.custom_choking]`, `[hoard.disk_slots]`, `[bench]`, `[metrics]`,
  `[peer_intel]`, `[arr_cleanup]`, `[notify]`, the speedtest timing keys,
  `min_age_minutes`, and the 3.x category fields. An old file still starts.
  The shipped template no longer contains any of them.
- **The Docker entrypoint refuses `HYDRANOS_ENGINE_ID` and
  `HYDRANOS_ENGINES`** with a message and always starts on its config file;
  they used to start a daemon on built-in defaults.
- **The 3.x `/api/agents` routes and `/api/jobs/move-remote` answer 410**
  with the routes that replace them.

### Removed
- The Choking card, the old Remove dialog and the SEEDBOX badge, which were
  never shown, and the stub routes behind dead buttons: download-slots
  writes, `POST /api/race/settings`, `/api/opt/flags`, `/api/race/choking`,
  `verify-downloading`, `restart-stuck`, `arr-cleanup/execute`.

## v4.3.1 -- cross-seed sees the library

A patch ahead of Saturday's release. It started with a move from qBittorrent
with cross-seed pointed at the qBittorrent API: cross-seed reported "all 0
torrents" on a full library. Following that thread turned up a run of places
where 4.3 answered "ok" and did nothing, and they are fixed together here.

### Behaviour changes
What a script, a supervisor or a habit may notice after upgrading.
- **Removing an engine that still holds torrents is refused (409)** with the
  count. 4.3 dropped its section and left it seeding until the next restart,
  after which its torrents had a row and no engine.
- **Creating a category that exists is a 409**, natively and through the
  qBittorrent API's `createCategory`, as qBittorrent answers. 4.3 overwrote it
  (the shim reset it to hoard). Renaming onto an existing name is a 409 too,
  and `mode` must be `race` or `hoard` (lower-cased first; anything else is a
  400): "Hoard" from a script used to route to race.
- **`hashes=all` on the qBittorrent API's write endpoints means every
  torrent** -- pause, resume, tags, setCategory, reannounce, recheck, and
  delete. 4.3 took it as a hash named "all", matched nothing and answered 200,
  so a script sending it did nothing; it now does what qBittorrent does.
- **`start_paused` holds the engine for real**: no dial and no announce until
  the gate is released from the UI or the API. 4.3 showed the "Startup pause"
  banner and held nothing.
- **An engine with `bind_interface` announces from that interface or not at
  all.** HTTP and UDP announces are bound to it; when the tunnel is down the
  announce fails instead of leaving by the default route. Where a socket
  cannot be pinned to an interface (Windows; UDP trackers on any platform but
  Linux), such an engine refuses to announce. If `bind_interface` names an
  interface missing at startup, uTP is off for that run.
- **`enable_ipv6 = false` announces over IPv4 only**; "auto" trackers were
  still reached over IPv6.
- **Trackers hear `stopped` when a torrent is removed and when the daemon
  stops.** A clean stop spends up to 5 seconds on them, race engines first,
  before the resume flush.
- **A race announces on a new cadence.** While a tracker answers
  "unregistered", the torrent is retried every 5 s for 6 minutes
  (`[race] registration_retry_minutes`), replacing 4.3's 7 s x 50; once
  accepted, the tracker's own interval applies. An interval under a minute is
  raised to a minute (4.3 replaced it with 30 minutes, which is why a race
  announced once and came back half an hour later).
- **"Take the listen port from gluetun" now does something**, and holds every
  announce of that engine until gluetun has given a first port. An engine
  with it set and no reachable gluetun control server announces nothing.
- **Restart (UI, API, rescue mode) exits with code 75, not 0**, after the
  same drain and flush as SIGTERM, so a `Restart=on-failure` unit brings it
  back. The drain is bounded to 5 s, and `HYDRANOS_STOP_TIMEOUT` is enforced:
  past it the daemon leaves with what is saved.
- **Missing config keys take their documented defaults.** A `[race]`/`[hoard]`
  section without `enable_dht`, `enable_pex` or `enable_webseed` now has them
  on (4.3 turned them off); one without `listen_port` listens on 16171 (race)
  or 16172 (hoard), or the next free port with a warning, instead of a random
  one.
- **Releases no longer ship `hydranos-engine`**, a 3.x leftover nothing
  started. `packaging/install.sh` stops installing it, and the systemd unit
  drops `HYDRANOS_ENGINE_BIN`, which nothing read.
- **`min_age_minutes` is gone from the config template**: no code read it. An
  existing value is harmless.
- **The qBittorrent API's `torrents/trackers` answers 404 for an unknown
  hash**, as qBittorrent does, instead of a 200 with no tracker.
- **An unknown command-line argument is reported on stderr**, and the daemon
  starts anyway. `--agent-only` and `--front-only` say the mode is gone in 4.x
  and point to nodes (`install.sh --register-to`).
- **Adding a torrent through `POST /api/torrents` applies what is sent**
  (`mode`, `create_subfolder`, `seed_mode`/`skip_recheck`, `stopped`), and a
  refusal is a 400, 404, 409 or 500 with the reason, not always a 500.
- **Two workflow conditions now match what they say**, so an existing rule on
  them may start acting: `data_missing` was never read (it matched nothing,
  and its NOT everything), and `progress` is the share of the payload held,
  no longer downloaded / size (about 0 % for a torrent added over its data).
- **A new password needs 8 characters**, at setup and when changed (the UI
  said 6).
- **On Windows, without `--config`, the config is read beside
  `hydranos.exe`**, as the Windows README says, not from `\config` on the
  current drive. An existing `\config` is still used.
- **`POST /api/torrents/:hash/graduate` runs the checks a category move
  runs** -- unsafe path, files another torrent reads, hardlinks
  (`allow_breaking_hardlinks`), free space -- and can be refused by them.

### Added
- **The race drain can take a per-volume quota.** On a shared seedbox slot
  `statvfs` sees every tenant's data, so the drain fired on an empty slot or
  never on a full one. With a quota (in GB in the drain panel; 0 removes it),
  used is the data Hydranos wrote there and free is the smaller of what the
  quota and the disk leave; the drain, the add refusal and the panel all read
  the same figure, and the logs say "of N TB quota" or "of disk". Without a
  quota nothing changes.
- **`install.sh --user` installs a node without root.** The binary goes in
  `~/.local/bin`, config and data under XDG, and a systemd user unit (linger
  checked); without `systemd --user` it starts under `nohup` and prints the
  line to ask the host for. Chosen on its own when there is neither root nor
  Docker, where `--register-to` used to refuse.
- **A failed qBittorrent import can be retried** without typing the password
  again: failures are listed with their reason and kept for
  `POST /api/import/retry`. The password is held in memory only, taken by the
  retry, and kept by "Back" in the wizard. Exports are retried on a dropped
  connection, a 5xx or a 429 (4 attempts, with backoff), the session is
  renewed if it expires mid-import, and a 409 (a magnet with no metadata yet)
  is not retried.
- **`hydranos reset-password <password> [config]` and `hydranos
  hash-password <password>`.** The first-run screen and the packaging
  pointed to a command that did not exist. Also `--config=PATH`, `--help` and
  `-V`.
- **`torrents/export` on the qBittorrent API** serves the stored `.torrent`.
- **"No category" in the category submenu**, and a third workflow group kind,
  "none of these (NOT)".

### Security
- **Announces and dials left by the wrong interface.** HTTP and UDP announces
  used one client per address family for the whole process, so every engine
  announced by the default route whatever its `bind_interface` said, and the
  tracker recorded the host's address instead of the tunnel's. The outbound
  dial queue was one per process too: every engine dialled with the first
  engine's binding, peer id, uTP socket and limits. And a `bind_interface`
  missing at startup logged "refusing to open" the uTP socket, then opened it
  unpinned. Each engine now has its own announce clients and dial queue, bound
  to its interface; see *Behaviour changes* for what fails closed.
- **First-run setup could be claimed from the internet.** The guard read only
  `X-Forwarded-For` and took a request without it as local, so a forwarded
  port let a direct call through. The socket peer decides first, and a private
  peer's forwarding header must name a private client too.
- **Changing the password changed nothing.** Config > Account answered
  "Password changed." and wrote nothing: the old password kept working. It is
  now hashed and stored as first-run setup does.

### Fixed
- **cross-seed sees the library.** cross-seed sends every call as a POST
  form, and `torrents/files`, `properties` and `trackers` read `hash` from the
  query string only: each answered 404, and cross-seed reported "all 0
  torrents". They read the body too now, as `torrents/info` already did, and
  `categories` and `tags` answer a POST.
- **`torrents/files` describes files the way qBittorrent does**: a multi-file
  torrent's files are named under its folder (without it every candidate
  looked like another layout), and piece ranges account for BEP 47 padding.
  4.3 also reported every file at 100 % on piece range [0, 0]; each file has
  its own range and the share of it held.
- **`torrents/info` lists every engine, each torrent once, with its
  `tracker`.** It listed race and hoard only, a torrent held by both twice,
  and `tracker` was always empty, so cross-seed and the *arrs could not tell
  trackers apart.
- **`deleteTags` deletes the tag**, from the list and from every torrent; a
  3.x bug had been kept on purpose. `removeCategories` clears the label from
  its torrents, as qBittorrent does. `addTrackers` announces to the new
  trackers at once, and `transfer/info` reports the engines' rates instead of
  0.
- **The qBittorrent import summary separates what it did**: complete with
  data found, to check or download, added stopped. "7821 seeding" was printed
  over torrents all added stopped.
- **A move between engines arrives as it left, or not at all.** *Move to
  engine* removed the source, then re-added the `.torrent` in seed mode: a
  refusing target left the torrent in no engine, an incomplete one arrived
  marked complete, and edited trackers, counters and the stopped state were
  lost. Moves and graduations now carry the source's resume record; a move
  adopts in the target before releasing the source, and a failed graduation
  moves the files back and re-adopts the torrent where it was.
- **Every stop flushes resume data.** A restart from the UI or the API exited
  without flushing, and a graceful stop waited forever on the UI's two
  never-ending connections (event stream, log tail), so with a tab open the
  supervisor's SIGKILL came first.
- **Windows stops cleanly** on closing the console, Ctrl+Break, sign-out and
  system shutdown (4.3 heard only Ctrl+C and the tray), and the updater
  reaches the running instance through a named event instead of a `taskkill`
  that could not.
- **Rescue mode binds `api_host`/`api_port`**, not `0.0.0.0:8199` whatever
  they said.
- **Purging a race removes the race copy.** The purge (and MCP `purge_race`)
  deleted every store row of the hash and left the engines holding the
  torrent; the post-restore reconcile deleted other engines' rows with its
  own. Each now touches this engine's copy only.
- **A tracker edit is saved at once**, not at the next periodic resume save,
  which a kill could beat.
- **"+ Manual host" no longer releases a tracker to the drain.** The form
  opened with Minimum seed at 0, and saving it declared "this tracker asks for
  nothing", letting the drain delete every torrent of that tracker. It opens
  blank. The Host hint describes the real match (the host in the Tracker
  column, subdomains included).
- **A rebound listen port is the one announced.** A rebind, from gluetun or
  `POST /api/{engine}/listen-port`, moved the listener while every announce
  and `stopped` kept the old port: trackers handed peers a port nothing
  listened on.
- **The Add tab's options are applied** (see *Behaviour changes*); a
  `torrent_url` is fetched; picking a category always replaces the save path;
  the success line no longer reads "-> undefined"; the engine group of the
  context menu shows as soon as there are two local engines.
- **Categories: rename, delete and orphans work.** A rename wrote the edit
  under the old name; it moves the definition and relabels its torrents. A
  delete left the label on every torrent and answered `"cleared": 0`.
  `GET /api/categories/orphans` was always empty, so "Adopt" never appeared.
- **Bulk actions act on the row's own copy.** An extra engine's row in a
  category or location move hit the hoard or race copy of the same hash; rows
  from another node went to a stub or to this node's copy. They are relayed
  to the node that holds them (node names with a hyphen matched whole), bulk
  recheck covers race copies, and a move that changes engine says the torrent
  stops seeding while its data is copied.
- **The Race tab lists every race-role engine**, not only the one named
  "race", and the per-engine torrent lists apply the page's filters instead
  of returning the whole engine.
- **The workflow editor keeps what it shows.** Saving an edit switched the
  workflow off; a NOT group was read back as the group it wrapped, so saving
  inverted the rule; "move files to a folder" lost `allow_breaking_hardlinks`
  on every save, and refused every path on Windows. The Every column says
  "when added" for those workflows, and two hints are corrected.
- **Cancelling a job cancels it.** It answered ok and did nothing: a queued
  job is cancelled, a running graduation stops between two files and is put
  back, other running moves are refused with the reason, and an unknown id is
  a 404. "Active only" no longer hides every queued job.
- **Advanced settings can save the tracker tables** (passkeys, IP modes,
  minimum seed, muted, hidden): their quoted host-name keys answered "key not
  found". An extra engine's out-of-range port is refused with a 400 instead of
  a 200 that kept the old value.
- **`HYDRANOS_STOP_TIMEOUT` reads `60s` and `2m` again** (also `120`,
  `1m30s`, `1h`). Only bare seconds parsed, so the compose file's own `60s`
  fell back to 120 s silently; a value it cannot read is now warned about at
  startup.
- **Node enrolment and packaging do what they claim.** `install.sh` asked
  for an archive name no release has; its Docker path removed any container
  named `hydranos` (the controller itself, on the same machine) and a re-run
  went to `:latest`. Only a container the script labelled is replaced,
  `--container` names another, and the node runs the controller's version. A
  node name already taken is refused before the enrolment token is spent.
  The bare-binary config no longer points `data_dir` at `/configs`, and the
  system unit and `docker run` get a stop timeout that covers the flush.
- **`hydranos.log` is rotated** at 128 MiB, four old files kept; it grew
  forever while the compose file said it rotated.
- **The update check and "Report issue" use the repository's current name.**

### Changed
- **`packaging/install.sh` installs the updater** and keeps an edited unit,
  putting the shipped one beside it as `.new`; the unit stops within 150 s.
- **`docker-compose.yml` matches the daemon**: no "temporary admin password"
  (the first-run screen sets it), `HYDRANOS_STOP_TIMEOUT` in seconds and 120
  by default, the log file named `hydranos.log`.
- **The 3.x agent/front design notes are removed** from `docs/`, and the
  Windows README no longer lists `hydranos-engine.exe`.

## v4.3.0 -- magnets, UDP trackers, BitTorrent v2 and an IP filter

### Added
- **BitTorrent v2 torrents (BEP 52).** A v2-only `.torrent` is added,
  downloaded and seeded: each piece is checked against its SHA-256 merkle
  hash, the piece layers are checked against each file's root before being
  trusted, and the torrent is known everywhere -- trackers, peers, DHT, the
  store -- by its SHA-256 truncated to 20 bytes, as BEP 52 says. A hybrid is
  read as the v1 torrent it also is. Proven against libtorrent with torrents
  its own creator made: same info hashes, transfers both ways.
- **Magnet links.** Accepted by the Add tab (both engines), by
  `POST /api/torrents` (`magnet_uri`, answered 202), by the qBittorrent API's
  `urls` field -- which is how autobrr, Sonarr and Radarr send them -- and by
  the MCP `add_torrent` tool. The request is kept in the store, so a restart
  does not lose it; its metadata is fetched from the swarm (trackers,
  including UDP ones, the DHT, `x.pe` peers, then BEP 9), checked against
  the info hash, and the torrent is added as asked -- category, save path,
  tags, paused -- with the magnet's trackers. One nobody answers is retried
  after 1, 5 and 15 minutes, then listed as failed with the reason under the
  Add form, where it can be retried or removed (`GET /api/magnets`,
  `DELETE /api/magnets/:hash`, `POST /api/magnets/:hash/retry`). A magnet
  with only a v2 hash is refused by name. The qBittorrent `urls` field also
  takes `.torrent` URLs now. Proven against libtorrent in the interop suite.
- **UDP trackers (BEP 15, with BEP 41).** A `udp://` tracker in a torrent or
  a magnet is now announced to; it used to be handed to the HTTP client and
  fail on every pass. The packet carries what the HTTP URL would have --
  counters, event, port, numwant, `key`, `ip=` -- built in the same call, and
  the URL's path and query (a passkey in `/announce/<key>` included) travel
  as URLData. One socket per address family for every announce, a `connect`
  per tracker per minute rather than per announce, and a reply is taken only
  from the address it was asked of. Proven against a real opentracker in
  `tools/interop/run.sh`. On by default; `enable_udp_trackers = false` in
  `[race]` or `[hoard]` leaves them alone for that engine. Never sent while
  `TYPHON_ANNOUNCE_PROXY` is set: the proxy carries TCP, and a UDP announce
  beside it would show the tracker the address it hides. The tracker editor
  accepts `udp://host:port/...` and refuses one without a port.
- **An IP filter.** Addresses no connection is made with: an inbound one is
  refused before the handshake, an outbound dial before the TCP connect,
  and a peer already connected is dropped the moment it becomes blocked --
  its session is woken through its own notifier, so an idle seed-to-seed
  link goes too, and 67k sessions do not contend on a shared one. Block
  lists from a file or a URL, in PeerGuardian P2P, eMule `.dat` (levels 128+
  let through) or CIDR form, gzip or zip, reloaded every `refresh_hours` and
  at once when changed; a list that fails to load keeps its last copy. Bans
  by hand -- from the Config tab, or the new Ban button on a peer row --
  apply even with the lists off. `GET/PUT /api/ipfilter`,
  `POST/DELETE /api/ipfilter/bans`, `POST /api/ipfilter/reload`. Proven
  against libtorrent: cut off, kept out, not dialled.
- **Watched folders.** A `.torrent` -- or a `.magnet` file holding a link --
  dropped in a watched folder is added in the folder's category, which
  decides the engine and the save path; optionally stopped. Scanned every
  10 s rather than through inotify, which sees nothing written over SMB,
  NFS or Unraid's `/mnt/user`; a file is read once its size and mtime held
  over two scans, so a copy in progress is never read half-written. An added
  file moves to `added/`, a refused one is renamed `.invalid` with a `.txt`
  giving the reason; a torrent already in the client counts as added.
  Nothing is deleted. Set in the Config tab (`GET/PUT /api/watch`), each
  folder checked when saved: absolute, existing, with an existing category.
- **Workflows can run when a download completes.** A workflow now has a
  trigger: *on a timer* (every workflow so far, unchanged) or *when a download
  completes* -- once per torrent, at the moment its last piece verifies and
  its trackers are told `completed`. A torrent added with its data already on
  disk, or rechecked whole, never fires it, and enabling such a workflow does
  nothing to the torrents that finished before. With no condition it acts on
  every download that completes. The event is written to the store before
  anything acts on it (`workflow_events`), so a restart between the two loses
  nothing. Preview shows the downloads under way it would act on; there is no
  *Run now*, which would have to invent the event. Hardlink conditions are
  refused on it: the index has not measured a torrent that finished a second
  ago. API: `"trigger": "schedule" | "completed"` in the workflow body.
- **Workflows can run when a torrent is added.** A third trigger, *when a
  torrent is added*: once per torrent, right after it lands -- added by hand,
  by autobrr or the *arrs through the qBittorrent API, from a magnet once
  resolved, or from a watched folder. Moving a torrent and importing a
  library from another client are not adds and do not fire it. Same
  machinery as *when a download completes*: queued in `workflow_events`
  before anything acts, no *Run now*, no hardlink conditions; Preview judges
  the torrents added in the last day. Nothing is queued while no enabled
  workflow listens. API: `"trigger": "added"`; a webhook reports `"event":
  "added"`.
- **Two workflow actions: move files to a folder, and add trackers.**
  - *Move files to a folder* moves a torrent's data, category unchanged --
    the job *Set location...* queues, with its refusals (hardlinked files are
    not copied across disks unless allowed, not enough space). The classic
    use: *when a download completes*, move it from the temporary folder to
    the final one. Done once the torrent is in the folder.
  - *Add trackers* adds announce URLs given one per line, and/or the URL of
    a list (ngosang's trackerslist, say), fetched at most once a day and kept
    if a later fetch fails. **Never applied to a private torrent**, whatever
    the conditions: it is skipped, and the action checks the flag again on
    the engine before touching anything. Every tracker added learns the
    node's IP for the torrent. Done once every tracker is present.
  - New condition field `private`.
- **Workflows can call a webhook.** A new action POSTs the torrent as JSON
  (`event`, `workflow`, and `torrent`: hash, name, category, tags, engine,
  save path, state, tracker, size, progress, ratio, bytes, seeding time),
  with the same one-line summary under `content`, `text` and `message` so
  Discord, Slack/Mattermost and Gotify read it as is. On *when a download
  completes* it goes out once per download. On a timer it has to come with
  another action and goes out in the pass where that action changes the
  torrent -- so a "tag it `told`, then call" rule tells once, not every
  fifteen minutes; a webhook alone on a timer is refused. A 5xx or no answer
  is tried three times, a 4xx once; the URL never appears in the activity
  log, since for Discord it is the secret. No "run a command" action, on
  purpose: a leaked API key must not become a shell.
- **Set location: move a torrent's data to any folder, category unchanged**
  (#4, and the save-path half of #15). Right-click → *Set location…* asks for
  an absolute path, pre-filled with the current one for a single torrent.
  Before, the only way to move data was a category, which meant one category
  per destination folder. It is the same background job as *Change category
  + move files* -- the torrent keeps seeding while cross-filesystem copies
  run, hardlinks are asked about first, and a file another torrent reads is
  never taken. API: `POST /api/{hoard,race}/torrents/:hash/location`
  `{"location", "allow_breaking_hardlinks"}` and the selection action
  `location`. A path that is relative or holds `.`/`..` is refused (400).
- **Export a selection.** Right-click → Export: the selected torrents'
  `.torrent` files as a zip, their info hashes as a text file, or a CSV (hash,
  name, size, category, tags, tracker hosts, added date, save path). Works on
  a Ctrl+A over the whole library: the zip is streamed as it is built, with
  ZIP64 past 65 535 files or 4 GiB, and the store is read in batches on the
  read-only connection. Choosing "Remove trackers" drops `announce` and
  `announce-list` from every `.torrent`, passkeys with them, without touching
  the info hash; a file that cannot be rewritten is left out rather than
  shipped with its passkey. The CSV names tracker hosts, never their URLs.
  Hashes this node does not hold are listed in `missing.txt`.
  `POST /api/torrents/export` (form: `selection`, `format=zip|txt|csv`,
  `strip_trackers=1`; `hashes` still accepted for scripts).
- **`POST /mcp`: Hydranos speaks the Model Context Protocol.** An agent
  (Claude Code, or any MCP client) connects with the API key -- as `X-Api-Key`
  or `Authorization: Bearer` -- and gets tools instead of two hundred routes to
  guess. Reads: `overview`, `find_torrents`, `torrent_detail`, `torrent_files`,
  `tracker_errors`, `trackers`, `categories`, `health`, `drain`, `jobs`, `logs`.
  Writes: `pause`, `resume`, `reannounce`, `recheck`, `set_category`,
  `set_tags`, `add_torrent`. Every read answers a page or a summary, never the
  whole library, and every write names its torrents by info_hash: there is no
  write by filter.
- **The peer lists in the detail panels sort, reorder and hide their
  columns**, like the torrent tables: click a header to sort (a number column
  starts with the biggest, a text one from A; again to reverse), drag a header
  to move the column, right-click the header row to hide one. All of it is
  kept per panel (race and hoard) across torrents and reloads, and the order
  holds through the panel's refresh every few seconds.
- **Seed size, and the space it takes.** The Trackers tab has a "Seed size"
  column: the size of every torrent seeding to that tracker, which is what
  the tracker credits (a cross-seed counts under each of its trackers). The
  Overview shows the seed size per engine, and a Storage card that sets the
  total against the data on disk, each hardlinked file counted once, split
  into what other folders (a media library, a backup) also hold and what
  only the torrents hold. The disk figures come from the link scanner's
  measurements, so they can be up to a day old; the card says when they were
  counted. `GET /api/status` carries them under `storage` and as
  `seed_size` in the `hoard` and `race` blocks, `null` until counted.
- **"Hardlinks" and "Checked" columns in the hoard table** (hidden by
  default, sortable). Hardlinks is the number workflows call
  `external_links`: names of the torrent's files held outside the client,
  0 when only Hydranos holds them. Checked is the age of that measurement.
  Both read a summary the link scanner publishes (and a workflow pass on
  hardlinks refreshes), so the list stays one lookup per row. A torrent not
  measured yet shows "-" and sorts last. New row fields on the list:
  `external_links`, `links_checked_at` (null when unmeasured).
- **Double-click a column's resize grip to fit every column** to its header
  and the rows on screen. Short columns (a size, a ratio, a date) get the
  width they need; when the total is wider than the window, the long ones
  (name, save path) give up the difference, down to 200px each. The widths
  are kept, as after a drag.
- **An optional Save Path column** in the Hoard and Race tables (#2), off by
  default: turn it on from the column menu (right-click a header).
- **A tracker's errors open on a click, in its own words.** The Trackers tab
  counted "other x10" with no way to see what "other" was. Each class now
  keeps the last few distinct messages of the hour (the same words with other
  numbers count as one), with the torrent and the event of the latest one;
  the dialog lists them and opens the Hoard list on that tracker and those
  errors. `GET /api/announce/errors?host=` serves them. Messages are redacted
  before they are kept, as in the log.
- **An interoperability suite, `tools/interop/run.sh`, run in CI.** The client
  against software somebody else wrote: opentracker and Torrust in private
  mode read back what they understood of our announces, and qBittorrent
  (libtorrent 2.0.14) moves real pieces with us both ways, with encryption
  required and on a private torrent. `docs/BITTORRENT-CONFORMANCE.md` is
  rewritten around it, and a test now fails if the document names a test that
  does not exist.
- The agent endpoint gained `move_to_category`.
- **`[mcp] allow_destructive`**, off by default. It lists and allows
  `delete_torrents` and `purge_race`; while it is off the agent is not even
  shown them, and calling them anyway is refused.
- **A hardlink index, kept in the background.** A thread walks the catalogue at
  its own pace -- never-measured torrents first, then anything older than a day
  -- and stores each torrent's files as it found them (`link_index`). A
  restart resumes where it stopped. The Workflows tab says how far it has got,
  and how many torrents it found with their files missing: those used to show
  only when a peer asked for a piece we could not serve.
  `HYDRANOS_LINK_SCAN_THREADS` (16 by default) bounds how hard it leans on the
  disk; `GET /api/workflows/links` reports its progress.
- **Every action on a selection takes a filter.** `POST /api/selection/:action`
  (`stop`, `start`, `pin`, `unpin`, `tags`, `category`, `reannounce`,
  `recheck`, `remove`, `copy`, `move-engine`, `handoff`, `node-fetch`,
  `node-move`) takes `{selection, params}`, where the selection is either rows
  (`items`) or the list's filter with exceptions (`filter`, `exclude`,
  `expect`). The daemon resolves the filter with the function that answers the
  list page, runs the action as a background job, and
  `GET /api/selection/jobs/:id` follows it (`POST .../cancel` stops it).
  Ctrl+A no longer downloads every matching hash into the page -- a million of
  them was 43 MB each way -- it keeps the filter, and Ctrl+click takes rows out
  of it. Changing the filter drops the selection rather than let it quietly
  mean another set.
  Built against what happened on 2026-09-16, when a filter the bulk route did
  not implement was dropped and 293k torrents started instead of 70k: every
  body refuses a key it does not know, an unknown filter parameter is a 400
  that names it, an empty selection is a refusal (`filter: ""` is the only way
  to say "the whole list"), and a filter must carry `expect`, the count the
  operator confirmed -- one that now matches more is refused with the new
  count and asked again.
- **A delete slower than 50 ms logs where the time went**: lock waits and
  holds, state database, unlinks, folder cleanup, store writes.
- **Bulk actions show their progress in a panel**, not in the search bar's
  counter. It opens after 400 ms if the job is still running, counts each
  outcome (done, failed, cooldown...) and lists the errors, can be docked to
  the bottom-right corner while the page stays usable, cancels the job, and
  stays with its summary until closed. A reload brings it back.
- **A store lock held longer than 200 ms is logged with the line that took
  it**, so the next slow path names itself instead of being hunted from the
  outside.

### Changed
- **Stop, start, pin, tags and relabelling a selection are one write, not one
  request per torrent.** The rows go to the store in transactions of 10 000,
  the lock released between two, and the list's cached facts are updated by
  the write itself, so the next
  list request has nothing left to re-read under the store's lock (15 000
  tagged rows used to cost it 210 ms; past 100 000 it re-read the whole
  library). Moving files, rechecking, reannouncing, removing and handing
  torrents to another node still go one by one: each is real work.
- **The store's writer keeps 64 MB of page cache instead of SQLite's 2 MB.**
  A flag change moves an entry in the covering index the list reads, and with
  2 MB those pages came back from the kernel every few rows: 50 000 paused
  flags took 1.69 s, 0.59 s with the larger cache.
- **The tracker chart gets at most ~300 points per engine**, averaged over
  buckets, instead of every sample: one day of one tracker was 17k rows and
  3 MB. It reads on its own connection and no longer waits for the sampler.
- **Tracker history older than 48 h is kept as 5-minute rows.** Existing
  history is folded in the background after upgrading, 6 h of samples per
  pass (0.3-0.45 s each): on two months of 5 s samples, 14.4M rows become
  800k in about 20 minutes. The space is reused by later samples; a
  `VACUUM` of `bench.db` returns it to the disk.
- **`bench.db` is in WAL mode**, like the store, except on a network share.
- **The store runs in WAL.** A write costs 0.08 ms instead of 1.4, and a long
  read no longer holds writers up (p99 1.2 s to 0.07 s, measured on a copy of
  production). Long reads -- the tag list, a page's rows, pins -- go through a
  read-only connection of their own, and the WAL is checkpointed once a
  second on another. `synchronous=NORMAL`: a power cut can cost the last few
  seconds of changes, never the file. A store on a network share, which
  cannot hold a WAL, keeps the rollback journal.
- **The category form no longer offers routing it never applied.** Strategy
  (`all`, `least_torrents`, `most_free_space`, `least_load`, `fill_then_next`),
  Free space reserve and Placement & per-agent save path were saved and then
  ignored by every 4.x release: a category routes on its mode alone. They are
  gone from the form and the categories table; a stored value is kept as it
  was, including across an edit, and the API still accepts the fields. To put
  a torrent on a given engine: `engine=` when adding, *Move to engine* after.
  The wiki's *Categories & Routing* page said the opposite and is corrected.
- **Announces are paced per tracker, by how fast each one answers.** The pool
  of announce workers had a fixed size, too small for a million torrents and
  blind to which tracker was slow. Each tracker now gets its own limit on
  requests in flight, learnt the way TCP Vegas learns a link: it rises while
  the tracker answers at its usual speed and work is waiting, and falls when
  answers slow down, when it refuses or times out, or when a rise bought no
  more answers than before. A saturated tracker is held at the point where it
  answers as fast as it can without queueing us; one slow tracker no longer
  holds up the others' announces. On a bench tracker capped at 350 answers a
  second, the limit settles near 200 in flight at the tracker's normal 0.5 s,
  where sizing the pool from demand alone climbed past 1,700 and pushed its
  answers to 2.8 s for the same throughput.
- **A search no longer shakes the list.** While typing, the rows on screen
  step back (dimmed) until the new page lands, then fade in. A filter chip
  whose count a search takes to zero stays where it was, struck through,
  instead of disappearing: the chip rows keep their height, so the table no
  longer jumps under the cursor, and every filter keeps its place. And the
  list is no longer refiltered with half a typed word against the previous
  page -- that briefly showed 41 results for a search that had 85 000.
- **Three more long reads moved off the shared store connection**: the
  qBittorrent-API category listing, the download-slot manager's paused set,
  and the store reconcile's row list (its deletes still go through the shared
  one). Each held every write for half a second to a second.
- **The torrent list answers in a fifth of a second at a million torrents,
  where it took three to five.** Every page, search or filter re-read the
  category, tags and pause flag of the whole library from the database -- a
  second of it, holding the store's lock, so every other write waited behind
  every keystroke in the search box. That copy is now kept in memory and
  brought up to date from the rows written since the previous request, which
  is what makes it hold while torrents are being added all day. The walk over
  the library is split across up to sixteen threads, reads each torrent's
  tracker and name without allocating, and builds the sort keys as it goes;
  only the page being shown is sorted, so page 1 200 no longer sorts 600 000
  rows first. On a copy of the production library, the same 26 queries return
  the same rows, counts and facets as before, 11 to 27 times faster.
- **The bench shows announces as figures**: announces a second against the
  rate the catalogue needs, how many torrents are late and by how much, and
  workers in flight against the current limit. The announce lag chart is gone.
- **Counts are grouped by thousands**, in the interface's language: 945 775 in
  French, 945,775 in English, instead of 945775. Header, overview, filter
  chips, the list's status line and the records card.
- The changelog no longer claims semantic versioning. Versions read
  `major.release.patch`: one release a week, anything published in between is
  a patch.

### Security
- **A .torrent could name files outside its download folder.** File paths
  from the metainfo were joined onto the save path unchecked, so a torrent
  listing `../../somewhere/file`, or an absolute path, was accepted and would
  have been downloaded there -- anywhere the daemon can write. Such a torrent
  is now refused when it is added, as other clients do. No torrent in a
  900,000-torrent library was affected by the change.

### Fixed
- **Deleting a torrent with its files no longer deletes files another
  torrent reads.** Two torrents pointed at one path -- a cross-seed, or an
  upload seeded from the files it was made from -- read the same bytes, and
  "remove with files" on one took them from the other, which went on
  announcing an empty folder as complete. Those files now stay (the log says
  how many), and go with the last torrent that reads them. The same check a
  move already made, over every engine.
- **The workflow action that changes a category says it moves nothing.** It
  read "move to category" and only changed the label; it is now "set
  category (files stay)", and *move files to a folder* is the one that moves.
- **Categories are in alphabetical order, whatever their case** -- the hoard's
  filter chips and every category list (`GET /api/categories`: the add
  dialog, *Move to category*, settings, workflows). They were in byte order,
  which put every capitalised name (`Books`, `Music`) before every
  lowercase one (`animes`). Tracker and tag chips use the same order.
- **Clicking a control that redraws itself no longer closes the detail
  panel.** The "click outside closes the panel" check looked for the panel
  above the clicked element, and found none when the element had just been
  replaced by its own handler; the column menu was not counted as inside
  either.
- **Importing from qBittorrent or Transmission works again -- it had never
  been ported to v4.** The qBittorrent preview answered "empty qBittorrent
  URL" whatever was typed; the Transmission upload and preview refused every
  request, and its start answered "ok" without importing anything. All of it
  now does what the wizard says:
  - The preview logs in and lists the library (or reads Transmission's
    `torrents/` and `resume/`, from a folder or an uploaded zip): complete,
    partial and stopped counts, carried upload, categories to create, the
    folders to remap, and a sample of torrents whose data is looked for.
  - The import applies the path mapping, creates missing categories as hoard
    (an existing one is left alone), adds every torrent to the hoard, and
    keeps it stopped when asked (the default) or when it was stopped in the
    source client. A torrent is trusted without a hash check only when the
    source says complete AND its data is found where Hydranos will look;
    otherwise it is checked. Its lifetime upload and download come along.
    A torrent Hydranos already holds is skipped, not added twice.
  - The progress screen follows the job live; one import runs at a time
    (a second start answers 409).
- **One ratio in the table, the sort, the filters and the workflows.** The
  table divided upload by the data held, the rest by the download: a
  cross-seed (downloaded 0) read 3.2 in the table and 0 everywhere else, so
  "ratio > 2" never matched it. All of them now use qBittorrent's rule:
  upload over download, or over the data held when less than 1% of it was
  downloaded; 0 when nothing is held or downloaded. The qBittorrent API is
  unchanged (it still reports 0, as 3.x did): *arr can act on a ratio, so
  changing what it sees is left to its own release.
- **Padding files (BEP 47) are no longer written to disk.** A hybrid torrent,
  or any torrent with pad files, used to get real `.pad/N` files full of
  zeros beside its data. Padding is now a gap in the stream -- read as
  zeros, never written, never opened -- and web seeds place each file at its
  offset around it.
- **The hoard search box keeps one line and a usable width.** It was capped at
  280 px and squeezed first, so on a laptop it shrank to a stub and changed
  width whenever a chip count did. It now takes the space the state chips
  leave, the counter reads "500 / 1,101,638" without the "(N total)" tail
  (the total is on the All chip), and chips tighten on 1280-1400 px screens.
- **Tagging a torrent whose tags came from the qBit shim no longer creates a
  tag named `["cross-seed"]`.** Those rows store their tags as a JSON list;
  the per-torrent tag read split on commas only, took the list for one tag
  and wrote it back with the new one. Rows already damaged read correctly
  again without any repair.
- **Deleting torrents no longer adds their whole history to today's figures.**
  Removing a torrent took its lifetime bytes out of the engines' sum, and two
  separate mechanisms compensated for it; a poll landing between the removal
  and the next once-a-second refresh made both fire, so "today" and "this
  session" gained every deleted torrent's lifetime upload and download (seen
  on a 1,813-torrent delete). Session and day are now counted from the bytes
  each engine actually moves, so a delete, a re-add or a move between engines
  changes neither. Lifetime totals are unchanged.
- **A workflow tagging torrents no longer holds the store for minutes.** Each
  tag or untag read the tags of the whole engine -- a million rows, ~3 s
  under the store's writer -- to change one torrent's, so a 500-torrent pass
  kept adds, pauses and the API waiting for twenty-odd minutes. It now reads
  that one row.
- **Two workflows created in the same second are two workflows.** A new
  workflow's id was `wf<seconds>`, and saving is an upsert: the second one
  took the first one's id and replaced it, silently. A script creating a few
  rules in a row kept only the last. Ids are now unique per creation.
- **Per-tracker stats read only what they show.** The table built the
  full JSON row of every torrent to read three fields from it (8 s on a
  million torrents), and the chart's day of samples was filtered out of the
  tracker's whole history (2 s warm, 13 s cold on two months of samples).
  `tracker_samples` is now indexed on `(tracker, ts)`; the first start after
  upgrading builds that index once, about 15 s on such a database.
- **Per-tracker stats show real rates, peers and active torrents.** Since
  the Rust port they were stored and served as a constant 0, so the chart
  was flat. The sampler now takes one pass over the torrents every 30 s; the
  table is served from that pass instead of reading every torrent on each
  poll, and the chart from the same figures.
- **Trackers are told the session's counters, not the lifetime totals.**
  `uploaded` and `downloaded` were the totals persisted across restarts, so
  every boot sent `started` claiming the torrent's whole history -- the
  signature tracker anti-cheat looks for, and a double count on a tracker that
  credits a new peer's first report. They now count from zero at `started`, as
  every mainstream client does; the lifetime totals stay ours.
- **BEP 3 events are kept per tracker.** A fail-over tracker, or one added
  while the torrent runs, hears `started` before anything else; `completed`
  reaches every tracker that saw us leeching and is retried when one is down
  (it used to be spent on the first tracker, and lost on a failure); a stop no
  longer erases an owed `completed`; a resume opens a new session with
  `started`. Events go out when they happen instead of at the next scheduled
  announce.
- **`min interval` holds per tracker, races included.** A re-announce a
  person forces (the button, the API, the qBittorrent shim) crosses it, as
  qBittorrent's "Force reannounce" does; a tracker's own `retry in` or
  `Retry-After` is never crossed. BEP 31 `retry in` (minutes or
  `never`) and an HTTP `Retry-After` are obeyed; `tracker id` is echoed back
  as `trackerid`; a `failure reason` of any type is a refusal; a negative
  `interval` or count no longer wraps into a huge one.
- **A race the tracker has not registered yet is retried every 7 seconds**,
  50 times at most, until a tracker registers it: autobrr's reannounce, done
  by the engine. It was retried half an hour later. A `failure reason` also
  no longer counts toward the circuit breaker, because the tracker answered.
- **`left` comes from the pieces held**, not from `size - downloaded`: data
  already on disk is no longer reported as missing.
- **One peer id per engine.** The tracker was told one and every peer
  handshake carried another, drawn separately. `key` is now salted with a
  per-process secret: an unsalted hash of the peer id could be computed by any
  peer that read it in a handshake.
- **The announce User-Agent is `Hydranos/<version>`**, like every other
  request the client makes. It said `Hydra/<version>`.
- **Private torrents ignore peers a peer names unasked.** A PEX message or a
  hole-punch `connect` received on a private torrent was acted on even though
  we never advertised either: a peer could make us dial an address that did
  not come from the tracker (BEP 27).
- **The announcer uses the edited tracker list**, not the one the `.torrent`
  carried when it was added. A torrent whose data vanished leaves its swarms
  with `stopped` instead of announcing as a seed, and nothing is announced
  while a torrent is being checked.
- **A dry-run on a hardlink rule never answered at a million torrents.** A
  rule on `external_links`, `link_count`, `freeable_bytes` or `data_missing`
  stat'ed every file of the catalogue on the request that asked -- millions of
  `statx`, long after the button had given up. A pass now reads the index
  above, measures again only the torrents it is about to act on, and evaluates
  the rule once more on that: a candidate whose files gained a link since the
  index saw them drops out before anything is done to it. The result says how
  many it re-measured (`rechecked`) and how many no longer qualified
  (`no_longer_true`). Until the index has measured a torrent, no hardlink
  condition matches it.
- **A workflow pass held the store's writer for twenty seconds and more.**
  Gathering the facts ran on the shared connection and made one `statvfs` per
  distinct save path -- 915,000 of them in a library where every torrent has
  its own folder -- whether or not the rule read `free_space`. Every add, tag
  and pause waited behind it. The facts are now read on the read-only
  connection, free space is measured only for a rule that asks for it, and a
  scheduled pass is marked as run when it starts: a pass that overran its tick
  used to be started again every minute on top of itself.
- **17,000 Internet Archive torrents read as having lost their files.** A
  torrent's files were resolved from the store's save path, which for those
  items is already the item's own folder, so the name went in twice. They are
  now resolved from the engine's save path -- the one that serves the bytes --
  for the link index, a pass and the delete guard alike. Their hardlink facts
  were wrong in the same way since 4.2.0.
- **Every restart told the trackers of each stopped torrent that it had
  stopped.** Putting the operator's pauses back at boot went through the same
  call as pressing Stop, which owes the trackers a departure, so each restart
  sent one per stopped torrent -- including to a tracker that refuses this
  client, which logged it every time. A pause restored at boot now departs only
  if this process had already announced the torrent.
- **"Move to category" moved nothing.** Since the Rust port the category route
  read only the category name: `move_files` was ignored, the answer was a 200,
  and the page showed the torrent as moved while every byte stayed where it
  was. The data now follows the category's save path, as a background job:
  files on another filesystem are copied while the torrent keeps seeding, then
  it is switched over and the originals removed; a failure puts everything
  back where it was. It only ever touches the files the torrent names: a
  file sitting directly in a shared category folder moves alone, and a move
  is refused when another torrent reads the same files. Files hardlinked elsewhere are only copied across
  filesystems after the operator agrees, as the page already asked. A category
  of the other engine's kind graduates the torrent there. `move-preview`,
  which answered 400 to everything, now says what a move would do.
- **Every tag, pause or category change scanned the whole library.** The
  route resolved its torrent with `info_hash LIKE ? || '%'`, which SQLite
  cannot answer from an index: a million rows read, under the store's lock,
  for each write -- 0.2 to 0.4 s apiece, so a hundred tags took twenty
  seconds and held up everything else meanwhile. A hash or a hash prefix is
  now looked up as a range on the index: 179 ms to 0.02 ms on the production
  copy, and the same hundred tags in a tenth of a second.
- **Every store operation waited ~0.6 s for twelve minutes of every hour.**
  The copy of each torrent's seeding time into the store ran hourly (and two
  minutes after boot) in transactions of 2 000 rows: at a million torrents
  that is twelve minutes of the store's lock held almost without a break, and
  every add, tag, category change or list page in that window queued behind
  it -- a hundred tags took a minute. Nothing that decides on seeding time
  reads that copy (workflows, purges and the list use the engine's live
  value; the engine persists its own); it is only the row's fallback for a
  torrent no engine holds. It now runs daily, starting an hour after boot, in
  transactions of 250 rows with the lock handed back between them.
- **Moving a torrent to another category spent a second looking for shared
  files.** Before a move, every torrent of every engine is checked for a file
  in common: a million path comparisons per torrent moved. Two torrents in
  the same folder can only share a file if their top-level entry has the same
  name, which is checked before any file list is built, and the scan runs in
  slices across threads.
- **A tracker answering 429 was paused for ten minutes, silently.** The
  breaker that spares a dead tracker counted "too many requests" as a failure:
  five of them set the tracker aside for ten minutes, and every torrent due in
  that time was pushed back half an hour without a request, a failure or any
  lateness to show for it. A tracker rate-limiting us ended up announced one
  second in every ten minutes while the announce figures read "on time". A 429
  is an answer: the breaker leaves the tracker alone and the scheduler slows
  down for it instead.
- **IOWait and ARC misses were recorded as 0 since the Rust port.** The
  bench sampler wrote the columns but never read `/proc/stat` or the ZFS ARC
  counters; both are measured again, over each sample's interval.

## v4.2.4 -- a header that moves from the first minute

### Fixed
- **The live header froze for the first quarter of an hour after a start.**
  Each status frame -- once a second per open tab, and every `/api/status` --
  copied the whole hoard catalogue four times to add two counters and read a
  length, under the same map locks the peer tasks were fighting over while the
  engine came up. On 500k torrents `/api/status` took 4 to 13 s and the page
  went up to 47 s without an update. The totals now come from the rate tick
  that already sums them every 2 s, and counting torrents no longer copies
  them: the status path does not walk the catalogue at all.
- **Every endpoint, `/health` included, stalled for over half a second every
  ten seconds.** The announce scheduler's reconcile pass walks the whole
  catalogue without yielding, and held its runtime worker -- and whatever else
  was queued on it, the API's accept loop among them -- until it finished. It
  now steps off the runtime first. The boot-time verify throttle, which copied
  the catalogue every ten seconds until nothing was left to check, counts in
  place instead.

## v4.2.3 -- a record the line could have carried

### Fixed
- **Peak upload and Peak download are the best minute, not the best 5 s
  sample.** The engine counts a byte when it hands it to the kernel, and the
  send buffers of thousands of sockets absorb a burst for a few seconds, so a
  single sample can read above the line itself: the Records card showed 9.28
  Gbps on an 8 Gbps link. Both records are now averaged per minute, and a
  minute counts only with at least half of its samples. On the same history
  the peak reads 7.86 Gbps.
- **A milestone Hydranos reached printed its date in the middle column and a
  dash on the right**, where every other row of the card puts its date. The
  date is now on the right; the time since the previous milestone, when there
  is one, sits in the middle.

## v4.2.2 -- engines addressed by id, drain on allocation, and honest day counters

### Fixed
- **A bulk reannounce or recheck asked through the qBittorrent shim did nothing
  and reported success.** `POST /api/v2/torrents/reannounce` and
  `/api/v2/torrents/recheck` were both wired to `qbit_empty_ok`, which answered an
  empty 200 without reading the body -- while the native
  `/api/torrents/:info_hash/reannounce` had been doing the real work since 4.17.2.
  autobrr and the *arr clients speak this dialect and no other, so every bulk
  request they made was a no-op that looked like it had worked. Both now resolve
  the hashes against the store and reach every engine holding a copy. The answer
  is still an empty 200, because that is the contract a qBittorrent client breaks
  without; what happened is logged instead (`asked`, `bumped`, `not_announcing`,
  `queue_full` / `asked`, `checking`, `refused`).
- **Setting a category through a race route wrote it on the hoard copy.** The
  handlers generated by `torrent_write!` defaulted their engine to the literal
  `"hoard"` when a request carried no `?agent=`, and the web UI's category call
  carries no query at all -- so the engine named in the path was decorative. On a
  torrent only race held, that was a 404 for a torrent that plainly existed; on
  one held by both engines, the label landed on the other copy and the answer was
  still `{"status":"ok"}`. The fallback is now the engine the route names.
- **A race torrent could not be tagged at all**: there was no
  `/api/race/torrents/:info_hash/tags` route, only the hoard one.

- **The listen-port and dial-limit routes did nothing and blamed the engine.**
  All four validated their body and then answered 500 "unsupported on this engine
  client", with a comment explaining that the engine client could not do it. That
  was true of the 3.x RPC client and false of this build: `request_listen_rebind`
  and `limiter().set_max_dials_per_sec` have been there all along, and
  `rpc/dispatch.rs` was already calling both -- only the HTTP wiring was missing.
  A rebind now moves the live accept socket, keeping torrents and peer
  connections, and the ceilings reach the live limiter. Nothing is persisted, and
  the answer says so (`"persisted": false`): these are engine actions, and the
  reason the rebind route exists is an upstream port that rotates. An engine
  loaded but not on the network answers 503 rather than 500 -- the request is
  fine, the engine is not in a state to serve it.

### Added
- **Engine-addressed routes**: `/api/engines/:id/torrents`, `/page`, `/pinned`,
  `/pause-all`, `/resume-all`, `/torrents/bulk`. The stock spellings
  (`/api/race/torrents`, `/api/hoard/pause-all`, ...) keep working unchanged --
  they name the two engines every install has, and there was previously no URL at
  all that could name a third. An operator running several tunnels could list the
  whole catalogue and not one tunnel's share of it. An unknown engine is a 404
  that names the engine, rather than an empty list that reads as "holds nothing".
- Tests that build the real `router()`. Until now every API test called handlers
  directly, so a route could be missing, duplicated or shadowed without a single
  failure -- which is how `set_listen_port` came to carry a doc comment reading
  "NOT ROUTED YET, on purpose" while being routed. Routing is checked with a
  `TRACE` request, which proves a path is in the table without executing its
  handler.

## v4.2.1 -- a re-add no longer deletes the torrent it duplicates

### Fixed
- **Adding a torrent that is already held destroyed its store row.** `insert_torrent`
  is an `INSERT OR IGNORE` that answered `Ok(())` whether or not it created
  anything, so the add path could not tell its own row from one that was already
  there. When the engine then refused the duplicate with "already added", the
  cleanup deleted the row belonging to the copy still running -- and
  `delete_torrent` drops EVERY copy, so a torrent seeded from two engines lost
  both. The torrent kept running in the engine with nothing in the store: no
  lookup by infohash (404 while the same torrent was listed by
  `GET /api/hoard/torrents`), no category and none settable from the interface,
  and every piece refused with `no piece hashes` because the metainfo is read
  from the row that had just been deleted. None of it was logged. Found on
  2026-09-24 on 20 torrents, after a client re-sent an add it had already made.
  `insert_torrent` now reports whether it created the row, the cleanup only runs
  when it did, and it drops one copy rather than all of them.

## v4.2.0 -- a workflow can tell a hardlink that matters from one that does not

`link_count` counts an inode's names. It does not say whose they are, and that
is the whole difference: two torrents cross-seeded from each other both report
two names while nothing outside Hydranos refers to their bytes at all. A rule
written on `link_count` protects them forever, and protects nothing that
deserves it.

Workflows gain the number that answers the actual question:

- `external_links` -- names held by someone OUTSIDE the catalogue. Zero means
  every name is ours. No list of protected folders to configure and keep up to
  date: a media library, a backup, a folder made by hand all count, wherever
  they are.
- `freeable_bytes` -- bytes removing the torrent would really give back, which
  is only the files no other name shares.
- `data_missing` -- not one of the torrent's files could be read.

All three read `NEVER` until a scan has measured them, so a condition on an
unmeasured torrent is false rather than accidentally true. The scan runs only
when a workflow's conditions ask for it.

The scan stats the catalogue on as many threads as the storage will take
(`HYDRANOS_LINK_SCAN_THREADS`, 32 by default). Measured on a 293k-torrent
catalogue, a single thread spent 98% of its life inside `statx` at roughly
43 ms a call -- disk wait on cold metadata, near-zero CPU -- which bought 23
files a second and would have taken some 36 hours to finish a scan its own
one-hour cache outlives. Threads buy overlap in the disk queue; they are
capped rather than unbounded, because these are real syscalls against a pool
that is also serving torrents.

`link_count` stays, and is now documented as the number that misleads.

Thirteen more facts stop reading zero. `state`, `tracker_host`, `tracker_error`,
`tracker_error_msg`, `torrent_error`, `upload_rate`, `download_rate`,
`num_peers`, `num_seeds`, `swarm_seeds`, `swarm_leechers` and `free_space` were
all offered in the field picker while falling through a `..Default::default()`
that gave every torrent 0 or "". `num_peers == 0` matched the entire catalogue;
a condition on a tracker matched nothing at all.

`seeding_time` comes back to the picker with them. It was withheld because the
store column is never written in 4.x, which was right -- but the engine keeps
the accumulated counter, and that is a real measurement.

`state` is derived the same way the torrent list derives it, intent included. A
workflow matching `stopped` on torrents the UI calls queued would be one view
contradicting another.

The link scan is cached for an hour and shared between passes, so a workflow on
a fifteen-minute interval no longer spends its life in `stat`. `recheck` is
there for the delete path: cached facts are fine for tagging, and not fine for
removing files an hour-old count says nobody wants.

The condition editor gained the nested groups the engine has always accepted.
A single AND/OR over a flat list could not express
`(category is movies or category is series) and external_links = 0`, and the
old form indexed its rows by position, which stops meaning anything once one
group sits inside another. Workflows saved by the flat form load unchanged:
that shape was already a valid root group.

## v4.1.13 -- the one-off purge is removed, having run

v4.1.0 through v4.1.4 are gone from both the registry and the releases, with
the untagged children that a tag-only deletion would have orphaned:

    images   : v4.1.5 v4.1.6 v4.1.7 v4.1.8
    releases : v4.1.5 v4.1.6 v4.1.7 v4.1.8

`purge-oneshot.yml` is deleted along with its `purge-dry` / `purge-apply` tags.
It was triggered by pushing a tag because this repository is driven over SSH
with no API token, and **a destructive workflow that anyone with push rights
can fire by tag name is not something to leave in a tree.** Its own header said
to remove it once it had run.

⚠ Its release step still exited non-zero on the final run, with nothing left to
delete. A stray return code, not a failed deletion -- the registry and the
release list both say so. It is not chased further because the file is gone;
the reusable `purge-releases.yml`, which is manual and dry-run by default,
remains for any future withdrawal.

What the explicit mode leaves behind in `ghcr_prune.py` is worth keeping: a
pruner that refuses an empty token, refuses a registry that will not answer 200
on its first page, and refuses to claim it removed a tag it never saw.

## v4.1.12 -- one failure should not skip the other purge

The releases went; the images did not. `purge-apply` deleted v4.1.0-v4.1.2 and
the two drafts, exited non-zero, and GitHub skipped the next step -- so the
five broken images stayed, and the job showed ONE failure for TWO different
outcomes.

- The image step is now `if: always()`. The two purges are independent and
  chaining them made a partial result look like a total one.
- The drafts loop read from a pipe, so its `while` ran in a **subshell**: the
  `rc` it set there never reached the `exit` below, and a failed draft deletion
  was invisible. It reads from a here-string now, in the same shell.

⚠ The images are still in the registry. This releases the second half.

## v4.1.11 -- the explicit purge, in the right order

The dry run refused itself, and the guard was right:

    conserves : ['v4.1.0' ... 'v4.1.8']        <- the five targets still kept
    index conserves resolus : 36 digests enfants proteges
    REFUS: 1271040643 (sha256:f289e574b0ae) est aussi un enfant d un index conserve

`keep -= ONLY_TAGS` sat inside the plan, where it reads naturally -- and that is
after `protected_digests` is built from the kept indexes. The children of the
very tags being removed were therefore resolved as protected, and the guard
refused a plan for containing them. **The ordering was wrong, not the rule.**

The subtraction now happens where `keep` is first computed, before anything
reads it. The run also prints which tags explicit mode took out of retention,
so the two sets can be compared at a glance instead of inferred.

⚠ Worth keeping: this is the second time in this sequence that a safety check
caught my own mistake rather than a real hazard. A guard that only ever fires
on genuine danger has not been tested.

## v4.1.10 -- the pruner can no longer succeed at nothing

The one-off purge failed on its image step, and reproducing it locally found
something worse than the failure.

🩸 **An empty GHCR token produced a green run.** A missing secret arrives as an
EMPTY string, an empty bearer makes every request 401, and the inventory loop
read that 401 as "the last page". Zero versions, an empty plan, "garde-fou OK",
exit 0. **The pruner could not tell "nothing to prune" from "I could not read
the registry", and reported success either way.**

This matters beyond the purge: it means `prune-images` reporting success while
the registry kept every tag has TWO possible explanations -- nine release tags
against KEEP=10, which leaves nothing outside the window, or a token that never
worked. Both look identical from outside, which is the whole problem.

Now it refuses, loudly, on all three:

- a `GHCR_TOKEN` that is empty or absent;
- a registry answering anything but 200 on the FIRST page (later pages may
  legitimately end the walk; the first cannot);
- in explicit mode, a tag asked for and not found -- claiming to have removed
  something never seen would assert a cleanup that did not happen.

## v4.1.9 -- the broken v4.1.x are withdrawn

v4.1.0 through v4.1.4 cannot be installed by any route: the image named its
binary `hydranosnos` while the entrypoint exec'd `hydranos`, so every container
exited on its first instruction, and v4.1.0-v4.1.3 published no archive at all.
Leaving them listed only offers downloads that cannot work.

- `ghcr_prune.py` gains an **explicit** mode (`ONLY_TAGS`). Retention answers
  "how many do we keep"; this answers "this one is broken". Lowering KEEP to
  reach a bad release would change the policy to perform a cleanup and leave it
  changed.
  ⚠ It removes each index **and its untagged children** -- deleting the index
  alone leaves per-platform manifests and attestations orphaned and invisible,
  which is how the registry grew to hundreds of versions before.
  ⚠ It also takes the named tags OUT of the retention set first: with nine
  release tags and KEEP=10, `keep` holds every tag there is, so the guard that
  refuses to delete a kept tag would have refused the whole plan.
- `purge-oneshot.yml` runs both purges, triggered by pushing a tag rather than
  by workflow_dispatch -- push rights over SSH are what this repository is
  driven with, and an API token is not. `purge-dry` prints the plan,
  `purge-apply` carries it out. The file is deleted once it has run.

Noted while investigating: `prune-images` reporting success and removing
nothing was **not a fault**. Nine version tags against KEEP=10 leaves nothing
outside the window. It pruned for real when the package was `hydra` and carried
hundreds of 3.x tags.

## v4.1.8 -- the tray wears the logo again

4.1.7 shipped the tray with the stock Windows icon, and said so. Looking for
the `.ico` to embed turned up the real answer: **there never was one.**

The 3.x icon lived in `internal/wintray/icon_windows.go`, which went with every
other .go file in the history rewrite. Recovered from a backup clone, its own
comment explains the design:

> Decoding at runtime (rather than shipping a .ico) keeps a single source image
> in the repo and lets the icon follow the user's DPI, which a fixed 16x16
> resource cannot do.

So `src/hydra/trayicon.rs` ports the algorithm rather than inventing an asset.
It decodes `web/static/hydra-logo.png` -- still in the tree, 220x220 RGBA8 --
and builds an HICON at the shell's small-icon size. The three decisions that
made the 3.x icon legible are kept, with the measurements that justified them:

- **Crop to the opaque bounds.** An alpha floor of 64 ignores the antialiasing
  fringe, which peaks at 48/255: invisible on screen, but it widens the
  bounding box by a pixel on each side and that pixel is wasted at icon size.
- **Cover, not contain.** Scale until the glyph fills the square on both axes
  and let the wider one spill. Containing leaves a dead row above and below;
  covering trims ~7% of each side for ~3% of the ink, because all that lives
  out there are the tips of the outer two snouts.
- **Average, do not sample.** Nearest-neighbour from 214px to 16px lands on
  isolated pixels: **38% of the icon carried ink where neighbouring tray icons
  carry 69%.** Box-averaging lifts that to 68%.

⚠ One thing the port had to add: Go reached pixels through `color.RGBA()`,
which premultiplies alpha, while the `png` crate hands back straight alpha.
Premultiplying explicitly is what keeps the two identical at the edges --
without it the ports would have diverged silently on exactly the fringe the
alpha floor exists to manage.

Falls back to the stock icon if anything about the PNG surprises it: a tray
with a generic icon works, one with no icon does not.

## v4.1.7 -- the Windows build catches up with 3.x

4.1.6 made the daemon build and pass its tests on Windows. It still had none
of what the 3.x package offered, and `README-windows.md` promised all of it.
Everything below existed in 3.x, was lost in the V4 rewrite, and is back:

- **A notification-area icon** (`src/hydra/tray.rs`). Open, Check for updates,
  Quit, double-click to open the UI, and a tooltip with version, torrent count
  and totals. It runs on its OWN thread: a Win32 window belongs to the thread
  that created it and only that thread may pump its messages, so it cannot
  live in the tokio runtime.
  ⚠ **Quit is a clean stop**, routed into the same `select!` as Ctrl+C and
  SIGTERM -- the path that flushes resume data. A tray that terminated the
  process would be the Task Manager kill 3.x warned against.
  ⚠ The icon is the stock Windows one: 3.x embedded its own, which needs an
  `.ico` compiled in as a resource. There is none in this tree yet.
- **`hydranos-update`** (`src/update/main.rs`), a fourth binary. Separate, not
  a subcommand, because Windows locks a running program's own file: it waits
  for the daemon to exit before touching anything. The 3.x contract is kept
  word for word -- **if the download or the checksum fails, nothing is
  replaced and the daemon is not stopped.** It refuses outright when no
  `.sha256` is published beside the archive, and renames the old binary aside
  rather than deleting it, so a failed write puts it back.
  It now ships INSIDE both archives, or an install could never update it.
- **A config on first run.** The daemon exited with "reading <path>: No such
  file or directory" on a fresh install. Only the container ever worked,
  because entrypoint.sh seeds the file itself -- so the documented Windows
  route and every bare-metal Linux install hit a wall we never saw.
- **`hydranos.log`**, beside the config, without ANSI colour. Set
  `HYDRANOS_LOG_STDOUT` and no file is written.
- **No console window**, with `--console` to force one. The process attaches
  to the terminal that launched it, so running it from PowerShell still
  prints.

🩸 And one fault of my own, worth the note because the symptom looked nothing
like the cause: **every log line was written twice.** Attaching the console
wrapped the `CONOUT$` handle in a `File` "so it would not leak"; dropping that
File CLOSED the handle just installed as `STD_OUTPUT_HANDLE`, and the freed
handle NUMBER was then reused by the next `CreateFile` -- which was
`hydranos.log`. stdout silently became the log file, so both tracing layers
wrote there, each with its own timestamp. The handle is now held for the life
of the process: that is not a leak, it is stdout.

Tests: 856/856 on Linux, and the updater exercised against the real v4.1.6
release on Windows hardware -- download, SHA-256, replacement, restart.

## v4.1.6 -- Windows is built again, and three faults it uncovered

The Windows job had been disabled since the V4 port: it built `./cmd/hydra`
and `./cmd/hydra-update`, both Go, both removed with the Go tree. The daemon
is Rust now and compiles for `x86_64-pc-windows-msvc`.

`src/hydra/platform.rs` holds the seven primitives Unix takes from libc --
volume identity, hard-link count, free space, page size, working set, local
date and the network-filesystem test. **Every Unix implementation is unchanged
byte for byte**; the Windows side is written to the same *meaning*, not the
same call.

Porting it found three real faults, two of which would have been silent:

- 🩸 **`volume_id` answered for paths that do not exist.**
  `GetVolumePathNameW` is a LEXICAL operation: handed a missing path it still
  succeeds, walking up to the current drive root. The Unix side goes through
  `metadata()` and answers None, and callers lean on that -- `same_volume()`
  returning false is what makes a move fall back to copy instead of rename.
  Windows now checks existence first.
- 🩸 **UPnP discovery failed hard on Windows.** Windows surfaces the ICMP
  port-unreachable from our own search as `WSAECONNRESET` on the next recv of
  the same UDP socket; Linux swallows it. "No router answered" -- the ordinary
  case on a machine with no gateway -- became an error on every Windows host.
  A reset is now treated as no answer, and the search runs to its deadline.
- **The daemon never created its `data_dir`.** SQLite makes the file, never
  the directory, so a fresh `data_dir` failed with "unable to open database
  file" and the daemon fell straight into rescue mode. The container hid this
  because `entrypoint.sh` does its own `mkdir -p`; **every bare-metal install
  hit it, on Linux as much as on Windows** -- the same untravelled path as the
  `install.sh` 404 fixed in 4.1.2.

Also:

- The Windows release job carried the same `files: hydra-*` glob that made
  v4.1.1 through v4.1.3 publish nothing. Fixed before it ever ran, and the job
  gained a **binary actually starts** step for the same reason the image one
  did.
- ⚠ `hydra-update.exe` is NOT shipped: it was Go and has no Rust equivalent.
  The archive carries the daemon, the engine, a config example and a README.
- `purge-releases.yml` learned about **drafts**. Deleting a tag does not delete
  its release, it turns it into a draft, which no longer answers
  `/releases/tags/<tag>` and was invisible to the tag loop.
- Ten hard-coded `/tmp` paths in the volumes tests now use the OS temp
  directory. Some of them passed on Windows *because* of the `volume_id` fault
  above.

- `packaging/README-windows.md` described the 3.x Go package: a tray icon, an
  updater, no console window, a config written on first run and an engine
  started as a second process. **None of that is true of the V4 binary**, and
  the file ships inside the archive. Rewritten to describe what is actually
  there, with an explicit table of what was lost in the rewrite.

Tests: **855/855 on Windows** (run on real hardware), **856/856 on Linux**.

## v4.1.5 -- the image starts

Every published v4.1.x container exited on its first instruction:

    exec: "hydranos": executable file not found in $PATH

The Dockerfile installed the binary as **`hydranosnos`**. The rename was applied
with a blunt `s/hydra/hydranos/` that also rewrote the already-renamed name,
while `entrypoint.sh` execs `hydranos`. v4.1.0 through v4.1.4 were built,
pushed, tagged and `imagetools inspect`-ed, and every job was green --
inspecting a manifest proves the layers exist, not that the program runs.
Nothing in the pipeline had ever started the image.

- The binary is installed as `hydranos`.
- `docker.yml` gained **The image actually starts**: it pulls the tag it just
  published, runs it, and requires `--version` to identify the build. This is
  the check that was missing.
- `hydranos --version` printed `hydra 0.1.0` -- the old name, and
  `CARGO_PKG_VERSION`, which has never been bumped off `0.1.0`. It now prints
  `hydranos <HYDRANOS_VERSION>`, the number the API, the changelog and the CI
  guard already agree on.

Also adds `purge-releases.yml` (manual, dry-run by default) to withdraw the
releases that cannot be installed.

## v4.1.4 -- the release actually uploads something

v4.1.3 made both Linux builds go green and still published a release with zero
assets, which is the same symptom as v4.1.1 and v4.1.2 for a different reason.

- **The upload glob never matched.** The tarball is
  `hydranos-<ver>-linux-<arch>.tar.gz`; the `files:` pattern asked for
  `hydra-*-linux-*.tar.gz`, which wants a literal dash after `hydra` and so
  matches nothing. `action-gh-release` treats an empty match as success, so the
  step was green while uploading nothing. Three tags shipped no binary because
  of one missing suffix.
- **The Windows job failed on purpose.** It exited 1 to report that the Go
  Windows daemon has no Rust replacement. True, but it painted every release
  red, so a release that genuinely broke was indistinguishable from one that
  worked. It is now `if: false`; the job and its comment stay in the file so
  the gap remains visible.
- **The image pruner still pointed at the old package.** `ghcr_prune.py`
  defaulted to `PKG=hydra` while the images publish to `ghcr.io/kheopsian/hydranos`.
  It was pruning the wrong repository and reporting success. The default now
  names `hydranos`, and `prune-images.yml` passes `PKG` explicitly rather than
  relying on it.

## v4.1.3 -- the CI builds the binary that exists

The rename shipped as far as the code and the packaging, then stopped at two
workflow lines. `[[bin]] name` is `hydranos`, but the WireGuard job in `ci.yml`
and the musl cross-build in `release.yml` still asked cargo for `--bin hydra`.

Cargo answers that with `no bin target named hydra`, so:

- `ci` on `main` went red at *Build the test binary*. The tunnel test never
  ran; it had nothing to run.
- the release build would have died in the Alpine container, which is why the
  tag jobs produced no Linux archive.

Both now name `hydranos`. Nothing else changed -- this is the rename finishing,
not a behaviour change.

## v4.1.2 -- the packaging follows the rename, and the installer can find a tarball

The rename moved the binary and left the packaging pointing at the old name:
the release job copied a file called hydra out of a build that now produces
hydranos, and would have failed on the first tag after v4.1.1. The systemd unit
file, the engine binary inside the archive and packaging/ move with it.

Also fixed, and older than the rename: install.sh fetched
latest/download/hydranos-$ARCH.tar.gz, a name no release has ever published --
the asset carries the version. The binary install path had been answering 404
since it was written. It resolves the latest tag first, and
HYDRANOS_VERSION_PIN overrides it.

## v4.1.1 -- the changelog entry for the rename, unmangled

v4.1.0 shipped its own entry with holes in it: every word in backticks was
eaten by a shell before it reached the file, so the release that renames the
program could not name it. The changelog is compiled into the binary, so the
gaps went out with it.

## v4.1.0 -- the program is hydranos

The visible text moved earlier in the 4.x line; the identifiers stayed behind
because each one breaks a running install. A major version is when that is
worth doing once rather than carrying two names for ever, and `hydra` is taken
in six package repositories out of seven -- `apt install hydra` gets THC-Hydra.

⚠ Breaking:

- the binary, the system account and the entrypoint are `hydranos`. A container
  whose image and entrypoint disagree on the name restarts for ever, so these
  move together or not at all;
- the 82 `HYDRA_*` environment variables are `HYDRANOS_*`, and the old names
  are not read;
- the image is `ghcr.io/kheopsian/hydranos`. Versions already published stay
  where they are: a registry path has no redirect;
- install.sh uses `/opt/hydranos`, a `hydranos` container and a `hydranos`
  systemd unit, and looks for `hydranos` inside the tarball.

The crate directory `typhon-engine/src/hydra` keeps its name: it is layout,
invisible from outside, and renaming it would churn every module path for
nothing.

## v4.0.2 -- the musl daemon is built by the musl toolchain

v4.0.1 published no binaries either: the daemon was compiled on the runner host
for a musl target with no standard library for it. It is built in the same musl
container as the engine now.

The leak guard also checks commit and tag authorship, not just files.

## v4.0.1 -- the release publishes the daemon that ships

v4.0.0 published a release with no binaries: its three build jobs failed. They
built the published  from the Go tree that this version removed, while
the container image built it from cargo -- the two had been shipping different
programs since the port, and nothing compared them.

The Linux archives now carry the same binary the image runs. The Windows job
refuses rather than guessing: its daemon was Go, and the Rust one has never
been compiled for that target.

## v4.0.0 -- one process, one language

The daemon is Rust. Until now Hydranos ran as two programs -- a Go daemon
talking over a local socket to a Rust engine -- and every torrent's state
crossed that socket to be serialised, copied and parsed back. At a hundred
thousand torrents that boundary cost more than the work it separated: 618 MB of
the Go heap existed only to hold a copy of what the engine already knew.

There is one process now, and the copy is gone. A production catalogue of
~295 000 torrents runs in about 2.7 GiB.

### Client spoofing is removed

A per-tracker override could make Hydranos present itself as another client.
It no longer can.

Removing it changes what trackers are told, so the first start after an upgrade
does not do that silently: the torrents that were announcing under a borrowed
identity are **paused once**, and the operator decides. Only those torrents --
a blanket pause would stop the catalogue of everyone who never configured an
override, and on a private tracker that costs seeding time and can trip
hit-and-run rules. Getting someone banned to protect them from being banned is
not a migration.

### What else arrived with the rewrite

- **The qBittorrent shim** answers `/api/v2/*`, so the *arr stack, autobrr and
  cross-seed drive this like any client, while `/api/*` exposes what they
  cannot express.
- **A seed obligation per tracker.** The disk-pressure drain refuses to delete a
  torrent whose tracker is still owed seeding time. A tracker with nothing
  declared is treated as protected rather than free: an unknown rule and no
  rule are not the same thing.
- **A destiny per category** -- keep, delete, or graduate -- where graduation
  moves the payload to another engine's storage through a job and keeps the
  torrent seeding at the far end.
- **Seeding time is measured** instead of inferred from the completion date. A
  torrent finished fifty hours ago and stopped for forty of them had been
  reporting fifty hours of seeding.
- **An ingest refusal** on projected free space: what the downloads in flight
  still have to write is subtracted before a new torrent is accepted, because
  ten torrents that each fit individually fill a disk together.

### Note on version numbers

The 4.x line was developed in the open repository but released only here, in a
single step from 3.180.0. The intermediate numbers named builds that never left
the machine they were built on, and their entries have been folded into this
one rather than published as history nobody can fetch.

## v3.180.0

### Fixed
- **Webseed fetches now use HTTP/1.1, and that is the whole performance story.**
  archive.org negotiates h2 (ALPN verified), so reqwest was multiplexing every
  concurrent request to a host onto a single TCP connection whose bandwidth the
  streams then shared. The phase instrumentation added in v3.179.0 made it
  unambiguous: 9.25 requests per span taking 11.2 s at 1.21 s each -- exactly
  their sum, so no overlap whatsoever -- with 761 s of a 60 s window spent in
  fetch and essentially nothing anywhere else. That is why raising the worker
  count from 16 to 48, batching pieces into spans, issuing a span's file
  requests together and moving the slot budget between 300 and 25000 had all
  left the rate pinned around 2.7 MB/s: they were adding parallelism upstream
  of a transport that refused to carry it.
  A plain HTTP/1.1 benchmark run from the same host, on the same IP, at the same
  moment, pulled 20.78 MB/s -- it opens one socket per thread. Forcing h1 gives
  each in-flight request its own connection, and `pool_max_idle_per_host` is
  raised to 256 so those connections are reused instead of re-handshaking TLS
  at every request.

## v3.179.0

### Added
- **The webseed loop now reports where its wall clock goes.** Six hypotheses
  had been tested and refuted by measurement — origin throttling (a 32-stream
  benchmark pulled 20.78 MB/s from archive.org *while* the engine crawled),
  worker count (16 -> 48 changed nothing), span truncation, per-file
  serialisation, catalogue scanning, and the download-slot budget (300, 2000,
  8000 and 25000 slots all landed between 2.0 and 2.8 MB/s) — and the rate
  stayed flat throughout. Rather than a seventh guess, each worker now
  accumulates the nanoseconds it spends waiting for work, picking a run,
  fetching, feeding the picker and committing, and one line a minute prints the
  breakdown with requests/s, MB/s and ms per request. Counters are swapped to
  zero on every report, because a running average hides a regime change.

## v3.178.0

### Fixed
- **Webseed workers spent their time walking the catalogue instead of
  downloading.** Each worker called `find_torrent` — a walk of all 243k
  torrents — **once per torrent it claimed**, and for each of the ~2000 in
  download state it took that torrent's picker mutex for an `is_complete()` in
  O(pieces). With the worker count raised to 48 the walk became the engine's
  main occupation: CPU went from 87% to 223% while throughput stayed exactly
  where it was, at ~2.7 MB/s.
  Proof that the origin was not the limit: a plain 32-stream python benchmark
  run **at the same time, from the same host and IP**, pulled **20.78 MB/s**
  from archive.org while Typhon crawled at 2.7. Three successive increases in
  concurrency had produced no gain at all, which is the signature of spinning,
  not of an external cap.
  A single scanner task now refills a shared queue in one walk per batch, on a
  blocking thread rather than on a runtime worker, and the workers just pop
  from it. `TorrentManager::collect_torrents` gathers a batch in one pass and
  returns info hashes only, so the result keeps nothing alive.


### Fixed
- **Webseed spans were being truncated by a random starting piece.** The pool
  asked the picker for work through `pick_piece`, which is rarest-first with a
  random tie-break — correct for a swarm, wrong for an HTTP mirror, where every
  piece has availability 0 and the tie-break therefore picks uniformly at
  random. Since a run can only be extended *forwards*, starting in the middle
  of a five-piece torrent produced a two-piece span touching two or three
  files, so `buffered(6)` had almost nothing to overlap. Measured in
  production: **~14 requests actually in flight where the design allows 96**,
  while archive.org answered in 1.68 s median under that same load and the
  engine sat at 0.88 core with a flat profile — neither the origin nor the CPU
  was the limit. The pool now takes `PiecePicker::first_missing`, the
  lowest-indexed piece that is neither held nor reserved, so runs are as long
  as the torrent allows and the common case is one maximal span per torrent.

### Changed
- `webseed_max_concurrent` default 16 -> 48. The download-slot manager opens
  2000 slots; with 16 workers the other ~1984 torrents made no progress between
  its 30 s ticks, so it demoted them into cooldown exactly as designed, which
  then starved the pool of candidates.
- The pool's idle wait when no candidate is available drops from 10 s to 2 s.
  Ten seconds was pure lost throughput whenever the candidate set thinned.


### Changed
- **A webseed span's per-file requests now go out together instead of one after
  another.** v3.174.0 grouped contiguous pieces into one 8 MB span and lifted
  production from 0.80 to 2.07 MB/s — real, but far short of the 51 MB/s the
  bench had shown at the same concurrency. The remaining cost was not the piece
  grouping at all: BEP 19 gives **one URL per file** and a byte range cannot
  straddle two of them, so a 2.2 MB Internet Archive item spread over its
  median **10 files** costs ten requests however the pieces are batched.
  Measured on the running catalogue: 1981 torrents in flight held 19 953 files,
  **10.1 files per torrent at 179 KB each**. Ten sequential round trips of
  ~2.5 s each gives 0.089 MB/s per worker, and 1.4 MB/s across the 16 of them —
  which is the 2.07 MB/s that was actually observed. The model and the
  measurement agree, so the fix is to overlap the requests, not to add workers.
  A span's file requests are now issued with `buffered(SPAN_FILE_PARALLEL)`,
  which preserves stream order so the pieces can still be cut back out of the
  assembled buffer. The parallelism is 6, keeping the engine-wide ceiling near
  96 in-flight requests at the default 16 workers — the neighbourhood of the
  32-stream bench that reached 51 MB/s without finding a limit, rather than a
  leap past anything measured.
  The per-file range arithmetic moved into `span_file_ranges`, a pure function,
  because that is where an off-by-one silently assembles corrupt bytes that
  only surface later as a SHA1 failure.


### Fixed
- **A torrent whose data has no folder of its own can change category again.**
  When a payload sits directly in a category directory -- the shape an
  rtorrent or Transmission import leaves behind -- its content root *is* that
  directory. The mover is expressed as directory-to-directory, so moving the
  torrent would have moved every other torrent in the category with it, and
  the only safe answer available was to refuse: `0 OK, 1 failure` with no way
  forward.
  Such a payload now moves file by file. The file list comes from the torrent
  rather than from walking the directory -- that directory belongs to the
  category, and walking it would sweep up everything in it -- and the source
  directory is never renamed and never removed. The layout is preserved on the
  other side: the files land loose in the target category directory, because
  changing a category should not silently restructure somebody's library.
  Four things this path has to do that the ordinary one does not:
  collisions are checked **per file**, since the target category is
  legitimately non-empty and a name already taken belongs to another torrent
  (a refusal, never an overwrite, re-checked at swap time because a plan is a
  snapshot); a rename that fails part way **puts back what it already moved**,
  half a payload in each directory being the one outcome with no good
  recovery; `stat` reporting one filesystem while `rename` returns `EXDEV` is
  the ordinary shape of two bind mounts of one pool, so the move falls back to
  a copy, restarting the torrent first through a new `AbortSwap` hook that
  undoes the stop without repointing the engine at data that has not moved
  yet; and paths coming from the torrent are rejected if they are absolute or
  climb out of the directory, a torrent being remote input.
  A mount point is accepted as a loose source, unlike elsewhere in the mover,
  precisely because the directory itself never moves.
  Remote agents still refuse this layout -- that mover is a separate
  implementation.

## v3.174.0

### Changed
- **Webseed fetches a run of contiguous pieces per request instead of one
  piece.** v3.173.0 worked but ran at **1.12 MB/s in production** against a
  benchmark that had shown 51 MB/s, and the gap was entirely round trips:
  archive.org costs ~2.5 s of latency per request whatever its size, so a
  512 KB Internet Archive piece spent about 80% of its life waiting for
  headers.
  A worker now reserves pieces forward from the one the picker chose until it
  has about **8 MB** in hand, and pulls the lot with a single ranged GET per
  file the span touches. The target is a byte budget rather than a piece count
  on purpose: `piece_length` ranges from 16 KB to 16 MB across torrents, so
  counting pieces would produce absurd request sizes at both ends. 8 MB is
  where transfer time comes back to the same order as the latency (~50%
  efficiency against ~17%) while 16 workers still hold at most 128 MB of
  buffers between them; past that the curve flattens and only the memory grows.
  Since the median Internet Archive item is 2.2 MB, the common case collapses
  to **one request for the whole torrent**.
  The run stops at any piece already held or already reserved, so batching
  never resets a piece another source is part-way through delivering — that is
  what the new `PiecePicker::is_pending` is for. Each piece is still cut back
  out of the span and committed individually, through the same block-level
  alignment checks and the same completion sequence as before.

## v3.173.0

### Added
- **BEP 19 webseeds (`url-list`): a torrent published without a seeder can now
  complete.** Some publishers ship torrents that were never meant to have a
  swarm. The tracker only helps downloaders find each other; the bytes live on
  an HTTP mirror named in the `url-list` key. Every one of Internet Archive's
  ~88M items is built that way. Typhon parsed `announce-list` and ignored
  `url-list` entirely, so such a torrent sat at 0% for ever with nothing to
  explain it: across a 51,158-torrent sample, 100% had zero seeds and **zero
  bytes received**, and not one error was logged.
  A fixed pool of workers (`webseed_max_concurrent`, default 16) claims a
  torrent, pulls its pieces with ranged HTTP GETs and releases it. A pool
  rather than a task per torrent, because a million-torrent catalogue cannot
  afford a task each, and the origin bounds throughput long before the
  catalogue does (measured against archive.org: 2.4 MB/s at one stream,
  51 MB/s at 32, still climbing).
  A fetched piece is handed to the picker in 16 KiB blocks, so it passes the
  same alignment and length checks as anything arriving from a peer, and is
  stored through the same completion sequence the peer path uses.
  Per engine, `enable_webseed`, on by default.
  A torrent that fails five times running is parked for an hour: a deleted or
  renamed item answers 404 for ever, and at catalogue scale that must not turn
  into a permanent retry storm against the mirror.
  A `Range` request answered with 200 instead of 206 is refused unless the
  range happened to cover the whole file, so a server that ignores `Range`
  cannot make a 512 KB piece pull a multi-gigabyte body.
- ⚠️ An engine pinned to a device (`bind_interface`) with no
  `TYPHON_ANNOUNCE_PROXY` set does **not** start the pool. reqwest opens its
  own sockets, so the `SO_BINDTODEVICE` pin the engine applies to its peer
  sockets does not reach them, and the GET would leave by the default route
  carrying the host address. Refusing to fetch is the only safe answer.

### Changed
- **Piece completion now exists in exactly one place.** The peer path and the
  webseed pool share `commit_piece`: SHA1 through the disk layer, `set_have`,
  the Have broadcast, the hash-table release and the durable completion
  notice. This is deliberate — the last time a completion path diverged from
  what the resume writer expected, every complete torrent had its bitfield
  erased on the following sweep.

## v3.172.2

### Fixed
- **A torrent was stopped to free a download slot nobody was waiting for.**
  Activity demotion exists to hand a *scarce* slot to a torrent that can use it,
  but `enforceDownloadSlots` ran it whatever the pressure. With
  `max_downloads=2000` and 114 incomplete torrents, one tick logged
  `demoted=89` and the next `started=104` while **1886 slots sat idle**: a full
  stop -> cooldown -> re-announce -> reconnect cycle that freed nothing.
  Progress is now only judged when slots are actually contended
  (`incomplete > maxSlots`). A torrent idling while slots are free keeps its
  slot *and* restarts its evaluation window, so if contention does appear it is
  judged on fresh evidence instead of being demoted the instant it appears, on
  evidence gathered while stalling cost nothing.
- **The Go announcer still asked for 200 peers on a completed torrent.**
  v3.164.0 set `numwant=0` when `left == 0` in the Rust announcer but left the
  Go path unconditional, so half that fix was missing and the hoard kept asking
  trackers for peers it had no reason to dial. Both paths agree now.

## v3.172.1

### Fixed
- **v3.170.0 published a tree that does not compile.** Its `main.rs` called
  `torrent::take_completion_receiver` and `TorrentManager::persist_completed`,
  neither of which had been committed: every Rust job of v3.172.0 -- the release
  binaries, the container image and the CI check -- failed on those two errors,
  while the Go side passed. The sources are in the tree now. They are the engine
  that has been running in production since 2026-09-03; only the commit was
  missing. What they contain:
  - **A complete torrent was written back to the store with an empty bitfield,
    and came back at 0% on the next boot.** Since v3.162.0 a torrent loaded
    already-complete gets no piece picker, but `build_resume_data` still read
    the bitfield off that picker, and with no picker it wrote `""`.
    `bitfield_is_complete("")` is false, so the next start rebuilt the torrent
    at zero, allocated an all-missing picker and re-downloaded data already
    sitting on disk. `last_saved` is empty at boot, so the first sweep marked
    the whole catalogue dirty and did this to all of it.
    `build_resume_data` now tells apart the two ways a torrent can lack a
    picker: `seed_mode`, where an empty bitfield is the intended encoding and
    the torrent is trusted complete on load, and loaded-complete, where it
    writes the full bitfield the picker would have produced.
  - A completion channel (`notify_completed` / `take_completion_receiver`), so a
    torrent finishing mid-session persists its record immediately instead of
    waiting for the periodic sweep.
  - The `seed_seed_dropped` counter that the v3.164.0 entry already described.

## v3.172.0

### Added
- `enable_dht` and `enable_pex`, per engine, in `[race]` and `[hoard]`. Both
  default to true, which is what every install has run so far, and both appear
  in the Configuration tab beside `enable_ipv6` rather than behind the advanced
  toggle: someone seeding on a private tracker should not have to hunt for
  them. Existing configs gain the keys on the next start through the additive
  migration, so the editor shows them without hand-editing the file.
- `enable_dht = false` stops the engine bootstrapping a DHT node at all. No
  `get_peers` stream is opened, and every later `track_torrent` (add, start,
  resume, magnet resolution) turns into a no-op on its own.
- `enable_pex = false` stops advertising `ut_pex` in the BEP 10 handshake and
  drops the peer's ut_pex id, so an incoming PEX message is ignored rather than
  parsed. Advertising the extension and silently discarding what arrives would
  still have told the swarm we trade peer lists.
- Both settings reach a remote node's engines through the pushed agent config,
  so turning a peer source off is fleet-wide and not just local.

### Notes
- `private` torrents (BEP 27) were, and remain, excluded from both regardless
  of these keys.
- The `dht_enabled` / `pex_enabled` fields already existed in the engine config
  JSON, hardcoded to true and ignored by Typhon since the libtorrent era. They
  are now read, and carry the operator's choice.

## v3.171.0

### Fixed
- The whole UI answered about a second late: hovering a menu, the cursor shape
  and clicking a torrent all lagged behind the mouse. Every `stats_snapshot`
  frame (about one per second) made the hoard table sort all 196k torrents to
  paint 500 rows, and the comparator's tie-break ran an Intl `localeCompare` on
  40-character info hashes for nearly every comparison whenever the sorted
  column held mostly equal values. The table now takes the top 500 through a
  bounded heap and orders only those, for the same rows in the same order:
  130ms -> 13ms sorted by date added, 360ms -> 18ms by upload rate, 340ms ->
  41ms by name.
- The hoard table also rebuilt itself once a second while another tab was on
  screen. It now defers the repaint until the Hoard tab comes back.

## v3.170.0

### Added
- **The allocator's decay dial can be moved without recreating the container,
  and the stats line now reports `metadata`.** `dirty_decay_ms`/`muzzy_decay_ms`
  decide how long jemalloc holds freed pages before handing them back, and they
  are the RAM/CPU trade-off on this engine: on 2026-09-01, forcing them to 0
  took RSS from 6.81 GiB to 2.86 GiB at equal age, while `perf` put jemalloc at
  0.03% of CPU and `madvise` at 0.00%. They are set through `MALLOC_CONF`, an
  environment variable, so moving them meant recreating `hydra-go` -- the one
  operation here with a real blast radius -- and so they were never retuned.
  Both are writable at runtime, so `SIGUSR2` now sets them to 0 across every
  arena and logs `resident` either side. `allocated` should not move; if it
  does, the reading was not what we thought it was.
- `metadata` in the five-minute jemalloc line. Without it, allocator bookkeeping
  was indistinguishable from application memory when `allocated`, RSS and the
  sampled profile disagreed -- which is exactly what happened on 2026-09-02,
  where 85 GiB of address space was mapped for 5.35 GiB resident.

## v3.169.0

### Fixed
- **A peer connection kept a 128 KiB read buffer for life.** `BtCodec` accepts
  frames up to 256 KiB, and `BytesMut::reserve` grows by doubling, so any
  connection that once had to buffer a 16 KiB `Piece` message ratcheted its
  read buffer up and never gave the memory back: `split_to` hands the payload
  out on the same allocation, so `bytes` cannot reclaim the space in place
  while that payload is alive. A 192k-torrent instance held **2042 live
  read/write buffers averaging ~131 KB** -- on connections whose steady state,
  once a torrent is seeding, is 17-byte `Request` messages.
  Both `decode` and `encode` now swap in a right-sized buffer when the existing
  one is **empty** and has grown past 64 KiB. Empty means there is nothing to
  copy, and the test is one comparison on a path that already returns early, so
  the hot path is untouched: a connection actively moving blocks never empties
  its buffer between frames and is left alone. The write half is the one that
  matters on a seeding instance -- it is the buffer carrying the 16 KiB Piece
  payloads -- so fixing only the read side would have left half the memory in
  place.

  Measured: the guard tests fail with `kept 131072 bytes` on both halves when
  the swap is removed, which is the ratchet reproduced in isolation.

## v3.164.0

### Fixed
- **A seeding torrent no longer asks the tracker for peers, and two seeders no
  longer stay connected.** Both announce paths sent `numwant=200`
  unconditionally, so every one of ~192k seeding torrents asked for 200 peers
  and dialed everything that came back. Because a BitTorrent connection belongs
  to one torrent, a large seedbox sharing thousands of swarms with us was dialed
  once per swarm: prod held **21372 established sockets across only 4163 distinct
  destinations** (5.13 each), with three addresses alone accounting for 76% --
  8392 simultaneous connections to a single peer. 20986 of those sockets had no
  data queued in either direction: seeder-to-seeder links with nothing to
  exchange. Descriptors grew ~9500/h against a 1M limit, scaling with the
  catalogue rather than settling.
  - `numwant` is now 0 when `left == 0`. We are directly reachable, so leechers
    open the connection to us; a complete torrent has nothing to dial.
  - A session that learns (via `Bitfield` or `HaveAll`) that the remote holds
    every piece closes when we are complete too. Completeness is re-read live,
    not taken from the snapshot made when the session opened.
  - New `seed_seed_dropped` counter in `/api/status`, next to `inbound_accepted`.

### Note
  This makes a complete torrent **passive**: it depends on the listen port
  staying reachable. If the port forward breaks, upload stops dead rather than
  degrading, and there are no outbound dials to compensate.

## v3.163.0

### Fixed
- **An inbound peer that connected and then said nothing leaked its socket
  forever.** `handle_incoming` read the handshake with `read_exact` and no
  deadline, so the task parked on the read, the socket stayed ESTABLISHED, and
  because no `PeerGuard` had been built yet nothing counted it and nothing
  reaped it. Prod showed **20758 established sockets for 10874 peers**, growing
  ~9500 fd/h against a 1M limit. Every read and write of the inbound handshake
  -- first byte, plaintext remainder, our reply, MSE Ya, and the whole MSE
  exchange -- is now bounded by a 30s timeout, and a `HS_TIMED_OUT` counter
  names the cause instead of leaving the fd curve unexplained.
  This also closed a trivial resource exhaustion: opening connections and
  never sending was enough to consume the engine's descriptors.

## v3.162.0

### Changed
- **A complete torrent no longer allocates a piece picker.** The resume loader
  built a `PiecePicker` for every torrent whose stored `seed_mode` was 0,
  imported the bitfield into it, concluded the torrent was complete, promoted it
  to Seeding -- and then kept the picker for the life of the process. On a
  192k-torrent instance, 82954 torrents were in exactly that state and
  `PiecePicker::new` was 21% of the engine's live heap. Completeness is now
  decided from the resume bitfield *before* the state is built
  (`bitfield_is_complete`), so those torrents get no picker at all.
  A partially-downloaded torrent is unaffected and still gets one.

## v3.161.0

### Fixed
- **DHT: a `get_peers` span was held open for every public torrent, forever.**
  `request_peers_forever` wrapped its task in `error_span!(parent: None, "get_peers", ...)`.
  At ERROR level the default `info` filter never discarded it, so the subscriber
  registry accumulated one root span -- plus a formatted `info_hash` String -- per
  public torrent, for the life of the process. The per-request `error_span!("addr", ...)`
  had the same problem, once per in-flight DHT request. Both are now `debug_span!`,
  which the `info` filter drops before any allocation happens. Measured on a
  192k-torrent instance: the engine grew 7.51 -> 10.18 GiB in 38 minutes
  (~4.2 GiB/h) before this change.

### Changed
- `PiecePicker::availability` is `Vec<u16>` instead of `Vec<u32>`: 2 bytes per piece
  instead of 4. A swarm never holds 65535 copies of a piece, and the increments
  now saturate instead of wrapping.

## v3.160.0 - 2026-08-29

### Fixed
- **An engine no longer dials itself over IPv6.** The self-dial filter only
  knew the addresses the Go side pushed to it, and in production that set held
  the public IPv4 alone. Every IPv6 address the host owns was therefore
  invisible to it, so the hoard kept connecting to its own listener: 7342 live
  self-connections were measured, about a quarter of everything the engine
  counted as a peer, each one a TCP connect plus a handshake thrown away and
  retried.

  Each engine now discovers its own addresses instead of waiting to be told,
  reading them from the interfaces at startup and every two minutes after (a
  tunnel raised later brings an address that must not be dialled either). The
  push from Go stays, but as a supplement carrying the address seen from
  outside, which cannot be observed locally -- it is no longer the only source.

  IPv6 only, deliberately: local IPv4 addresses are RFC1918, never routable and
  never handed back by a tracker as a peer, whereas every global IPv6 address
  is routable and can come back to us in a peer list. Link-local and loopback
  are skipped for the same reason.

- **An agent can still reach another agent.** The filter stays port-aware: our
  own address on our own listen port is us, the same address on a different
  port is the engine next door. Two copies of one torrent on two engines share
  bandwidth exactly as before -- only the loop back onto ourselves is cut.

- **The local IPv6 enumeration no longer sits behind `enable_ipv6`.** That gate
  is what failed: the flag did not reach the decision, so the whole local set
  was skipped. Listing local interfaces is a syscall with no network round
  trip, so there was nothing to gate. Only the public-IPv6 lookup, which does
  hit the network, still is.

### Added
- `self_dial_filter` in the engine diagnostics: the pushed set, the discovered
  set, and `dials_skipped_self`. That counter already existed and was published
  nowhere, which is why 7342 self-dials could accumulate without a single
  signal anywhere.

## v3.159.0 - 2026-08-29

### Changed
- **The peer session loop stopped rebuilding its timers on every message.**
  Both the 300s idle deadline and the 10s choke tick were constructed inside
  the loop body, so each turn allocated a `Sleep`, took tokio's timer-wheel
  lock to register an entry, and took it again on drop to cancel it. That lock
  (`tokio::runtime::time::Inner`) is a single mutex for the whole process; with
  67k live sessions spread over 12 worker threads, a DWARF profile put
  `parking_lot::RawMutex::lock_slow` under it at 17-19% of the engine, plus
  ~11% more in `Wheel::insert`/`remove`/`reregister`/`clear_entry`. Close to a
  third of the engine's CPU was timer bookkeeping rather than BitTorrent.

  Both timers are now created once per session and reset in place.

- **The 300s idle deadline now actually fires on downloading sessions.** It
  could not before: the deadline was rebuilt every turn of the loop, and the
  10s choke tick turned the loop, so a non-seeding session reset its own
  timeout every 10 seconds and never reached it. Seeding sessions are
  unaffected -- their choke arm is disabled, so only peer traffic ever turned
  their loop, which is exactly what the new reset condition is.

### Fixed
- Ephemeral-port exhaustion on the host was starving `connect()`: at 207k
  torrents the hoard held ~28k distinct source ports against a 28,232-port
  range (99% occupied), and `__inet6_check_established` plus the spinlock in
  `__inet_hash_connect` accounted for 20% of the engine's profile. This is a
  host sysctl rather than a code change (`net.ipv4.ip_local_port_range`), and
  it is recorded here because the dial-governor work above only makes sense
  read together with it.

## v3.158.0 - 2026-08-29

### Added
- **The outbound dial governor can be moved while the engine runs.**
  `max_dials_per_sec` and `max_connections` both existed, but neither could be
  changed without a restart: the rate was captured once when `DialPacer` was
  built, and the connection ceiling was seeded from the config at boot and
  never written again. Restarting a 200k-torrent hoard to try a value is not a
  knob anyone turns twice, so in practice both stayed at their default of
  unlimited. `POST /api/hoard/dial-limits` and `POST /api/race/dial-limits`
  now apply either ceiling on the next dial and persist it to the TOML, on the
  same pattern (and the same write lock) as the listen-port hot-rebind.

  Both fields are optional, and nil means "leave this one alone" rather than
  zero, because zero is itself a meaningful value: unlimited. A plain int could
  not tell the two apart and would silently un-cap the other ceiling.

  This exists because a hoard seeding 207k torrents was measured burning 4.7
  cores with 37% of its profile inside `connect()`: at 1600 outbound dials per
  second against a 28k-port ephemeral range that was 92% occupied, the kernel
  spends its time in `__inet6_check_established` walking hash chains under a
  spinlock. The dial rate is the multiplier on that cost, and it was the one
  input nothing could reach.

## v3.157.0 - 2026-08-29

### Added
- **The engine reports what the allocator is actually holding, every five
  minutes.** A sampled heap profile could not settle where the memory was
  going: even sampling every 4 KiB it accounted for under a quarter of the
  resident set, which left "live objects the sampler misses" and "pages
  jemalloc kept rather than returning" impossible to tell apart. The engine now
  logs jemalloc's own unsampled counters -- allocated, active, resident,
  mapped, retained -- plus the two differences worth naming: allocator slop
  inside live pages, and dirty pages not returned to the OS.
- **`typhon-engine/tools/heap_report.py`** turns a heap dump into a table of
  allocation sites. `jeprof` cannot: the engine is a PIE and jemalloc's dump
  lists no file-backed mapping, so every frame symbolises as `?`. The tool
  reads the load base from `/proc/<pid>/maps`, subtracts it, and batches the
  addresses through `addr2line`.

### Fixed
- **683 MB of broadcast channels for pieces that will never complete.** Every
  torrent not added in seed mode built a 256-slot have-broadcast ring, ~8.4 KiB,
  and held it for life. Production had 81,131 of them, nearly all on torrents
  that had long since finished downloading and would never announce another
  piece. The ring is now created on demand by the download path and dropped as
  soon as the torrent starts seeding, whether it got there by finishing a
  download, by a recheck, or by being restored complete at startup. Peers
  attaching to a seeding torrent no longer create one just by subscribing.

## v3.156.3 - 2026-08-28

### Fixed
- **A torrent that finished downloading kept its piece hashes for good.**
  v3.156.2 stopped loading the hash table until something needed to verify a
  piece, but once loaded it stayed for the life of the torrent. On a seedbox
  that is forever, so a recheck or a completed download quietly handed back the
  20 bytes per piece -- 20.1 KiB for the average torrent -- that the change
  existed to save. The table is now dropped the moment a torrent reaches
  Seeding, by either route, and reloaded from the `.torrent` if a later recheck
  needs it. A verification already running keeps the copy it started with.

## v3.156.2 - 2026-08-28

### Fixed
- **4.2 GB of RAM held piece hashes that nothing was reading.** A torrent's
  SHA-1 piece hashes are 20 bytes per piece and dominate a `.torrent` file --
  measured across 4000 production torrents, 91.7% of the bytes, averaging
  20.1 KiB each. The engine parsed them into memory on add and kept them there
  for the lifetime of the torrent, 4.2 GB across a 205k-torrent instance. Only
  two call sites ever read a hash: rechecking a torrent, and accepting a piece
  we just downloaded. Both already read the piece off disk and SHA-1 it, so one
  extra file read costs nothing next to the work they were doing anyway. A
  torrent that only seeds never verifies anything and now holds no hashes at
  all. The table is loaded from the `.torrent` on first use and kept from then
  on, which is the same trick the engine already used for the BEP 9 info dict.
  A torrent whose file has gone missing now refuses to verify rather than
  accepting the piece.

## v3.156.1 - 2026-08-28

### Fixed
- **3.3 GB of RAM went to per-torrent maps that never held anything.** Every
  torrent carries two concurrent maps for its peers. `DashMap::new()` sizes its
  shard array from the machine -- `(cores * 4)` rounded up to a power of two --
  and allocates the whole array at construction, before a single peer connects.
  On a 12-core box that was 64 shards of 128 bytes per map, so 16.7 KiB per
  torrent whether or not anything was ever inserted. Measured on a 204,893
  torrent instance, 167k of them with no peers at all: 3.43 GB of empty shards.
  These maps are per torrent, not global -- they are touched on peer connect and
  disconnect -- so the sharding bought nothing. They now use the minimum,
  dropping the cost to 512 bytes per torrent. The global maps that really are
  contended keep the default sharding.

## v3.156.0 - 2026-08-27

### Added
- **Hydra brings its own WireGuard tunnels up, one per engine.** Give an engine
  a provider `.conf` and say which provider it came from; Hydra creates the
  interface, loads the keys, routes it, and asks for a forwarded port. The
  engine is then born already correct: it binds the port the provider granted
  and announces it once, instead of announcing a guess and being unreachable
  for a full announce cycle while trackers hold on to it.

  `wg-quick` is never used, and that is the point. A provider config carries
  `AllowedIPs = 0.0.0.0/0`, which `wg-quick` reads as "make this the machine's
  default route" -- on a host that also serves a library or has to stay
  reachable, that is a change with no undo. The file is parsed, not executed:
  every route Hydra installs goes into a routing table of its own, consulted
  only for sockets explicitly bound to that tunnel device. Measured on the
  production host: `ip route` and `ip rule` are byte-for-byte identical before
  and after two tunnels come up and go down.

  Two tunnels on one host now genuinely leave by two addresses, which is the
  whole reason for per-engine tunnels: measured `203.0.113.21` and
  `203.0.113.22` from two Proton configs on the same machine, with each
  engine's NAT-PMP mapping landing on its own port (45243 and 61219).

- **It is a network mode of its own, the fifth**, not a corner of Direct. In
  every other mode the operator decides the egress: picks an interface, types a
  proxy address, and the page is a form. Here the operator hands over a
  provider file and the egress is a consequence -- the interface is created and
  named by Hydra, the listen port is chosen by the provider and rotates on its
  own. Leaving those two on screen as editable boxes under Direct meant showing
  fields whose contents are overwritten at every boot.
  Picking any other mode switches the tunnels off, the way picking a mode has
  always cleared the previous one's keys: a tunnel left enabled would keep
  being built at each boot under a page claiming the node is direct.

- **Port forwarding is asked for, and then followed.** The provider dropdown is
  not decoration: it is how Hydra knows whether there is a port to ask for at
  all. Proton and other NAT-PMP gateways are asked directly; AirVPN, PIA and
  Windscribe assign a port out of band, so the field is yours to fill; Mullvad
  removed forwarding in 2023, and the UI says so rather than leaving an engine
  silently unable to take incoming peers.

  A NAT-PMP lease is sixty seconds and nothing announces its expiry -- the port
  simply stops answering while the engine keeps advertising it. So it is renewed
  at half the lease, and a port that comes back different moves the engine's
  listener. Both TCP and UDP are mapped: forwarding only TCP works well enough
  to look correct and quietly loses every uTP and DHT peer.

- **Every engine is followed, not just the first two.** The gluetun follower
  only ever knew `race` and `hoard`, so an extra engine added from the Agents
  menu sat on a stale port behind its tunnel with a green page. The WireGuard
  follower reaches any engine this node runs.

### Fixed
- **First-run setup refused anyone arriving over Tailscale**, telling them they
  were not on a private network. They were: `net.IP.IsPrivate()` covers RFC1918
  and RFC4193 and nothing else, while every tailnet node sits in 100.64.0.0/10,
  which is RFC 6598 shared address space. The refusal now covers that range too
  -- it is not routable from the internet, so the guard still does its job --
  and it names the address it saw, because a refusal you cannot argue with is
  the hard part.
- **And the way out it recommended did not work.** `hydra reset-password` wrote
  through a helper that updates an existing line and refuses when there is
  none, so on any config that had never carried an `[auth]` section -- every
  hand-written one, and every first run -- it failed with `key "password_hash"
  not found`. The section is created when absent, in the CLI and in the API
  path alike.

### Notes
- The tunnel's private key never enters the config tree, an `apply_config` push
  or an API response. The `.conf` stays in `<data_dir>/wireguard` at 0600 and is
  referenced by name; the file is stored and listed, never served back.
- Linux only. The Windows agent keeps naming an interface it manages itself.
- Needs `NET_ADMIN` (the container ships `iproute2` and `wireguard-tools`
  already). Missing it is reported at startup, naming the flag to add, rather
  than surfacing three layers away as an engine that announces nothing.
- A host that defaults IPv6 off on new interfaces -- Unraid does -- keeps the
  v4 half of a dual-stack provider config instead of losing the whole tunnel,
  and says which half it lost. Inside a container that half cannot be recovered
  from within: Docker mounts /proc/sys read-only whatever capabilities are
  granted, so enabling IPv6 on a freshly created device is not something the
  process can do. Measured, not assumed. The message names the fix
  (--sysctl net.ipv6.conf.default.disable_ipv6=0 on the container, or the same
  sysctl on the host under --network host) instead of leaving an operator
  looking for a missing kernel module.

## v3.155.1 - 2026-08-27

### Fixed
- **The new cross-engine probe reported a confident `unreachable` for a port it
  had not actually tested.** With no gluetun to publish the forwarded port, it
  fell back to the engine's own listen port -- which behind a NAT-PMP provider
  is the INTERNAL side of a mapping whose external port is a different number
  chosen by the provider. Dialling it from outside was always going to fail,
  whatever the state of the real forwarding, so the red dot said something the
  probe never measured.
  A failure is now only a verdict when the port dialled is one the provider told
  us about. Otherwise it stays `unknown` and says why, naming the port it tried
  and that no forwarded port is known for that engine.

## v3.155.0 - 2026-08-27

### Added
- **One engine now checks another engine's port forwarding.** A node whose
  engines leave by different tunnels can produce the one thing a single-homed
  node cannot buy: a peer arriving from somewhere else. The probe dials the
  target's forwarded port from another engine's exit and demands a BitTorrent
  handshake on a torrent the target serves, so only that engine's own peer_id
  can answer it.
  This replaces the apologetic `unknown` the self-probe had to return inside a
  tunnel, where the dial leaves and comes back to the provider's own address and
  the provider is under no obligation to return it. A failure now means the port
  really is shut, because the dial genuinely came from elsewhere.
  The prober is only used when its MEASURED exit address differs from the
  target's; two engines behind one tunnel learn nothing from each other, and the
  node falls back to the previous evidence chain.
- The cross probe dials the **forwarded** port when the provider reports a
  NAT-PMP mapping, which is the door peers actually knock on, rather than the
  engine's internal listen port.

### Fixed
- **The reachability check could confirm itself.** The cross probe opens a real
  peer connection to the target, the target counts it in `InboundAccepted`, and
  the passive branch reads that counter and reports "peers have connected to
  you" -- naming our own probe as the visitor. Arrivals this node caused are now
  discounted, so the passive evidence only counts peers we did not send
  ourselves. A green dot backed by nothing but itself is worse than the honest
  `unknown` it would have replaced.

## v3.154.0 - 2026-08-27

### Fixed
- **Typhon's own sockets are pinned to the interface too, so `bind_interface`
  now holds for peers as well as announces.** Go was sending the resolved IP as
  `outgoing_interfaces`, a key that does not exist in the engine's config: it
  was received and dropped, and the peer sockets were pinned by source address
  only, which steers nothing when every tunnel shares `10.2.0.2`. The engine
  now takes `bind_device` (the interface NAME) and applies `SO_BINDTODEVICE` to
  the peer listener, the outbound peer dials and the uTP UDP socket.
- **Inbound on a second tunnel could not answer.** The listener accepted a peer
  arriving on the non-default tunnel, because both interfaces carry the same
  address, and the reply then left by the default route with a different public
  address; the peer dropped it and the connection died with nothing logged.
  Pinning the listener makes every accepted socket inherit the device, so the
  reply goes back the way the peer came.
- A socket that cannot be pinned now fails: the listener refuses to bind and a
  dial is abandoned, rather than falling back to the default route. Failing is
  visible, and a silent fallback publishes the address the tunnel exists to hide.

### Not measured
- The outbound half rests on the same `SO_BINDTODEVICE` call proven on the bench
  for the announce path in 3.153.0. The inbound half (an accepted socket
  inheriting the device) is deduced from how Linux routes a reply, not observed:
  measuring it needs an external initiator hitting each tunnel's forwarded port.

## v3.153.0 - 2026-08-27

### Fixed
- **`bind_interface` pinned nothing on a multi-tunnel VPN, and every engine
  announced through one tunnel.** The pin resolved the interface to its IPv4 and
  set that as the dial's source address. ProtonVPN hands EVERY tunnel the same
  `10.2.0.2`, so the two engines asked for the same source, and a source address
  does not choose a route: the kernel sent both out whichever tunnel held the
  default route. No error, no log, and the header showed one exit address for
  every engine, which is how the report came in.
  Measured on two Proton servers (FR#173, FR#373) in a dedicated netns:
  source-IP bind gave `203.0.113.21` for wg0 AND wg1; `SO_BINDTODEVICE` gives
  `203.0.113.21` and `203.0.113.22`. The announce path, the exit-address
  probe and the reachability probe now pin by DEVICE, with the source address
  kept as well when the interface carries an IPv4 (Windows, which has no
  `SO_BINDTODEVICE`, still pins the source address only).
- **A `udp://` tracker announce ignored `bind_interface` entirely.** The
  announcer never carried the interface name to its UDP twin, so those announces
  left by the default route however the engine was configured, while the
  `http://` ones were pinned. They now take the same pin, and refuse to announce
  rather than fall back when the interface does not resolve.

### Known gap
- Typhon's own peer sockets are still pinned by source address
  (`bindings[].listen_addr`), and the `outgoing_interfaces` key Go sends it does
  not exist in the engine's config at all: it is received and dropped. So on a
  Proton-style setup the PEER traffic of two engines can still share one tunnel.
  Announces are what a tracker records, and they are fixed here; the peer side
  needs the same device pin on the Rust listener and is not done.

## v3.152.0 - 2026-08-27

### Changed
- **An import no longer re-downloads what the source said it already had.**
  A torrent qBittorrent or Transmission reported as complete is adopted with the
  same per-file check the Add form's "skip the hash check" uses: every declared
  file is stat-ed, sizes included, under the layout Typhon writes. When they are
  not there the torrent is refused, naming the path we looked at, and the import
  carries on with the next one.
  The qBit import used to fall back to a plain add when the content path was
  missing, which turned a path-mapping mistake into a re-fetch of the whole
  library; Transmission's complete branch trusted the resume file with no check
  at all and would announce us as a seeder holding nothing. Both are gone. A
  torrent the source reported as INCOMPLETE still downloads, as it should.

## v3.151.0 - 2026-08-27

### Added
- **The Add form now decides the on-disk shape and the hash check per add.**
  Two checkboxes under Advanced: *put the payload in its own subfolder*, which
  starts on the daemon's `create_torrent_folder` and overrides it for that add
  only, and *skip the hash check*, which adds in seed mode over data already on
  disk. Both travel through the whole add path: JSON `/api/torrents`, the
  multipart upload, the magnet resolution that re-enters it, and the routed add
  to a remote agent (`create_folder` / `skip_recheck` in `AddRoutedParams`, both
  omitempty, so an older controller keeps its old behaviour).
- `GET /api/torrents/add-defaults` reports the daemon's defaults so the form
  states what will happen instead of guessing. Until it answers, the form sends
  no override at all rather than an unchecked box that would silently turn
  `create_torrent_folder` off for that add.
- **Skipping the hash check now verifies the payload instead of trusting it.**
  Every file the torrent declares is stat-ed under the layout Typhon writes,
  `<engine save_path>/<info.name if multi-file>/<BEP-3 path>`, and the add is
  refused, naming the missing or wrong-sized files, when they are not there.
  Seed mode does not fall back to downloading: without this check a wrong save
  path produced a torrent stuck at 100% that could not serve a byte.
  The qBittorrent shim's own `skip_checking` path is untouched, cross-seed's
  contract with it predates these options.

## v3.150.2 - 2026-08-26

### Fixed
- The network panel was see-through. It took `--bg-secondary`, which is 75%
  opaque because the cards that use it sit on a quiet background; this one opens
  over the torrent table and lists addresses, and the rows underneath came
  straight through the text.

## v3.150.1 - 2026-08-26

### Fixed
- **The header stopped showing the IPv6 address.** The v6 measurement added in
  3.149.0 was gated on `enable_ipv6` read from `ComposeSession`, which zeroes
  that key and `listen_port` deliberately -- it composes what the front PUSHES
  to an agent, where both belong to the agent. The flag was therefore always
  false and no v6 address was ever measured, on a node whose config says true.
  The address was never lost; the display had stopped looking for it. Both this
  and the reachability probe now read the RESOLVED engine config, which is what
  the engine actually runs.

## v3.150.0 - 2026-08-26

### Added
- **Every engine has a reachability probe, not just the two primaries.** The
  probe named "race" and "hoard" in six places, so an engine added from the
  Agents page had none at all: its vertex in the header stayed amber saying so.
  Each engine is now probed under its own key, asked its own engine whether a
  peer has already arrived, and given its own deadline -- with one budget for
  the pass, the last engine of a large node inherited whatever the first left,
  and a probe that runs out of time is indistinguishable from a closed port.
- Each engine is probed **at its own exit address**, the one measured through
  its own binding, instead of the process's default route. On a node whose
  engines leave by different tunnels those are different addresses, and probing
  the wrong one answers a question about somebody else's port.

## v3.149.0 - 2026-08-26

### Added
- **The header shows one polygon, one vertex per engine.** Two labelled dots
  said "Race" and "Hoard" because a node was those two engines; an engine added
  from the Agents page had no dot at all. The shape grows instead: a point, a
  segment, a triangle, an octagon. The ring joining the vertices is deliberately
  neutral -- a coloured edge would suggest a link between engines that does not
  exist -- so only the vertices carry state. Clicking it opens a panel that
  grows out of the polygon, with each engine's interface, port and exit address.
- **Each engine's exit address is measured through its own binding**, the way
  the Network tab's check measures it. `getPublicIP()` asks an echo service from
  the process, so it reports the DEFAULT ROUTE: give three engines three tunnels
  and the header, and every Exit IP line on the Agents page, showed the same
  address for all of them -- and an engine leaking outside its tunnel looked
  exactly like one inside it.
- The header prints an address only when there is ONE. Several engines behind
  several tunnels have several exits; naming one of them would name an address
  most of the traffic does not leave by. It says how many instead, and the panel
  lists them.

### Note
- An extra engine has no reachability probe of its own yet, so its vertex stays
  amber with "no reachability probe for extra engines yet" rather than claiming
  a green nobody measured.

## v3.148.1 - 2026-08-26

### Fixed
- **A move on an agent could move a whole category.** When a payload sits loose
  in the category directory, its content root IS that directory, so relocating
  it takes every other torrent in the category along. This node's own engines
  have refused that for a while; the agent path did not, because only this side
  knows what a category directory is over there. Measured on staging, where a
  category change moved the entire `movies` folder into `series`.

## v3.148.0 - 2026-08-26

### Added
- **Moving to a category now moves the files, wherever the torrent lives.** On
  this node's primaries it always did; on an agent -- or on any other engine of
  this machine -- it relabelled the torrent and moved nothing, leaving the
  payload in the old category's directory for good. Planning from here compared
  that node's paths with this host's, so the honest answer at the time was to do
  nothing.
- The node holding the files does the work: it plans in its own filesystem,
  moves in the background (a copy across filesystems runs for hours) and reports
  how far it got. This side keeps the decision, the durable job and the
  progress; the torrent is stopped for the move and restarted whatever happens.
- Its refusals are the ones the local move already gives -- hardlinks, no room,
  target exists -- so the existing "this would break N hardlinks, do it anyway?"
  prompt covers an agent's torrents without a line of UI change.

## v3.147.5 - 2026-08-26

### Fixed
- The engine id inside the label call, the free-space probe and the front-only
  dialers now follow the same rule as the rest: each end of a move names its
  own. Missing one of them was how a delivered torrent still lost its category.

## v3.147.4 - 2026-08-26

### Fixed
- The engine id inside the label call, the free-space probe and the front-only
  dialers followed the same rule as the rest: each end names its own. Missing
  one of them was how a delivered torrent still lost its category, with the
  reason in a warning nobody reads.
- **A move named one engine for both ends.** That was true while a move meant
  "the same engine on another machine"; handing a torrent from `local-hoard` to
  `local-vpn7` asks for a different engine on each side, and the single field
  sent whichever was resolved first to both -- `agent "local-hoard" has no
  engine "movetest"`, after the job had been accepted. Each end names its own
  engine now, and a job written by an older version still reads.

## v3.147.3 - 2026-08-26

### Fixed
- **A torrent handed to another engine arrived without its category**, which
  then made it unmovable, since the destination path of a move comes from the
  category. The move named the target engine by ROLE; the routed calls on the
  far side resolve by engine id alone and refused it with "engine not wired",
  and labelling is deliberately never fatal, so the failure was a log line and a
  torrent that looked fine until the next move refused to start.

## v3.147.2 - 2026-08-26

### Fixed
- **A move was only durable five minutes later.** Each engine writes its torrent
  set to its database on a timer, and nothing flushed either end when a move
  finished: a restart inside that window brought the torrent back on the source,
  which still had a row saying it held it, and lost it on the target, which had
  none -- two engines pointing at one set of files, the exact outcome the
  handoff ordering exists to prevent. Both ends are now written before the job
  reports success. Found by restarting staging a minute after a handoff.

## v3.147.1 - 2026-08-26

### Fixed
- **A torrent on an extra engine was invisible everywhere.** The aggregate
  deliberately skips this node's own agents -- the local path already reports
  them, and including them counted every torrent twice in 3.135.0 -- but that
  is only true of the two primaries. Every other engine of this node was read by
  nobody: absent from both lists, uncounted in the totals, out of reach of a
  per-torrent action. Handing a torrent to such an engine looked exactly like
  losing it. The exclusion now names the two engines it is actually about.

## v3.147.0 - 2026-08-26

### Added
- **Send a torrent to another engine of this machine, from the right-click
  menu.** The Agent group was hidden whenever no REMOTE agent existed, which is
  every node that runs several engines and nothing else -- so the one thing
  extra engines are for, moving a torrent onto another tunnel, could not be
  asked for. Engines of this node are offered as destinations now.
- Between two engines of one machine the payload never moves: they share a
  filesystem and the files are already where the target expects them, so the
  torrent changes hands where it lies -- seconds, whatever its size. The source
  stops before the target adopts, so the same files are never open for writing
  twice, and the source is always released with its data kept.
- A handoff cannot duplicate, and the menu no longer offers it: two engines
  seeding one set of files are two writers on the same bytes the first time
  either repairs a piece.

### Fixed
- A move submitted without an engine assumed `hoard`. The engine now comes from
  the source agent, which names exactly one since one agent became one engine --
  a race torrent would otherwise have resolved to an engine that does not hold
  it.

## v3.146.0 - 2026-08-26

### Fixed
- **The Agent column said "local" for every torrent on this node.** The race
  list wrote that literal into each row and the hoard list wrote nothing at all,
  so the UI filled in the same word. It stopped being a name in 3.138.0: this
  node is `local-race`, `local-hoard` and one agent per extra engine. Rows now
  carry the agent that actually holds them.
- Every "is this row mine" test now accepts those names, on both sides. The
  daemon compared against the literal `"local"` in six places -- torrent detail,
  files, availability, pause -- and the browser in ten, including the live SSE
  path: a row whose agent read `local-hoard` would have had its stats updates
  skipped, its removal ignored, and a per-row action dialled at an agent nobody
  registered. The two rules are now the same rule, `isLocalAgentName` and
  `_isLocalAgent`, and a test pins them together.
- A detail request that names this node stops searching there instead of falling
  through to "which agent owns this hash". With the same torrent seeded here and
  on an agent -- the normal case after a cross-seed -- the page could answer with
  the other machine's figures under this node's name.

## v3.145.0 - 2026-08-26

### Changed
- **One table on the Agents page, because there is one thing.** It listed the
  agents, then listed "Engines on this machine" -- the same rows again, with
  different columns and a different verdict on what could be done to them: an
  agent could not be deleted, the engine behind it could. One agent has been one
  engine since 3.138.0, so the split described a distinction the daemon no
  longer makes. Each row now carries its engine's role, live port and interface,
  and its delete button removes the thing itself.

## v3.144.0 - 2026-08-26

### Added
- **Every engine is configurable, not just the first two.** The Network tab
  showed exactly two interface rows and two port fields -- race and hoard, in
  the code as much as on screen -- so an engine added from the Agents menu had
  nowhere to be configured. It ran on a copy of its role's primary and could
  never be given a tunnel of its own, which was the entire point of a per-engine
  interface. The page now has one row per engine this node runs.
- **An extra engine takes a pushed config like every other agent.** Its server
  was left without a config manager, so `apply_config` answered "this node
  configures itself locally" -- and nothing did. A settings change reached every
  other node in seconds and stopped there, silently, while the Agents page
  reported the engine online and current. Its announcer is rebuilt on the way
  through: the bindings are computed once, so an engine moved to another tunnel
  would otherwise have kept announcing through the old one.
- The `[[agent]]` fold now runs at boot. `MigrateSidecars` had done the
  rewriting since it was written and nothing ever called it, so `engines.json`
  stayed the live source and the array stayed a plan. It is additive and
  reversible: the previous config is kept as `.bak-migrate` and the sidecar is
  renamed rather than deleted.

### Changed
- An engine entry holds what is true of THAT engine -- its port, its interface
  -- and inherits everything else from the `[race]`/`[hoard]` profile for its
  role. The sidecar it replaces froze a copy of the primary's entire config at
  creation and went stale the moment anything changed, which is how an extra
  engine ended up announcing through last month's tunnel while every page
  reported green. The sync that copied the primary's egress onto every shard on
  each save is gone with the drift it was patching over.
- Saving the Network tab only asks for a restart when a listen port actually
  changes. A port is the one setting a running engine keeps across a config
  apply; everything else on that page reaches the engines within seconds, and a
  banner shown anyway taught people to restart -- dropping every peer connection
  -- for changes that were already live.
- `/api/engines` reports what is RUNNING rather than what a file says. The file
  listing showed an engine that had failed to start and hid one a restart had
  picked up from a hand-written entry; both read as "everything is fine".

### Fixed
- A locally-hosted `[[agent]]` entry ran with every field it did not mention set
  to zero -- no connection limit, no peer timeout -- because its session was
  decoded into a typed struct where "absent" and "written as zero" are the same
  thing. It is merged over the role profile now, the same way a remote agent's
  `[[agent.engine]]` override always was.
- A config push to such an engine composed the fleet profile without the entry's
  own keys, so the first apply would have moved the engine back onto the
  profile's interface -- announcing from an address nobody chose.

## v3.143.0 - 2026-08-26

### Added
- **Adding an engine starts it, no restart.** "+ New / this machine" on the
  Agents page now spawns the engine, opens its store, starts its announcer and
  registers it as its own agent (`local-<id>`) before answering the request --
  where it used to write `engines.json` and put up a restart banner. Deleting one
  stops it the same way, in the order that keeps the swarm honest: announcer
  first, then the engine, then a last store reconcile, then the process.
- The hot config apply that landed in 3.142.0 could only restart engines it had
  been handed at boot, so a brand new one had nothing to bring it into existence
  and was skipped in silence. The engines of this node are now owned by one
  manager for the life of the process, and a boot and a hot add go through the
  same spawn, the same registration and the same teardown.

### Fixed
- An engine that fails to start is no longer written to `engines.json`. It would
  have failed identically at every boot from then on, with the reason buried in
  the startup log instead of being the answer to the request that asked for it.
- Extra engines were registered with a copy of their process's client rather
  than the stable handle. A later settings change replaces the process, and
  every holder of such a copy keeps writing into a socket that closed with it --
  the failure mode 3.142.0 removed for the two primaries, still open here.

## v3.142.1 - 2026-08-25

### Fixed
- **The watchdog undid every hot config apply.** It held the engine process it
  was handed at boot, so when a settings change replaced that process the
  watchdog polled the retired pid thirty seconds later, called it dead and
  restarted the whole daemon -- exactly what applying the config without a
  restart was for. It now asks which process is current on each tick.
- This node's engines were left out of the config push entirely: it iterated the
  snapshot that deliberately hides them, the one that exists so the counters do
  not double. Pushing a config is not counting, so it uses the full list.

## v3.142.0 - 2026-08-25

### Added
- **This node applies a settings change without restarting Hydra.** Its engines
  took a pushed config like any other node's now: the ones whose settings
  actually changed are restarted, the rest are left alone. Remote agents have
  worked this way for a while; the monolith waited for a full restart, so a
  fleet ran two different configurations with nothing on screen saying so.
- A push never overwrites this node's `listen_port` or `enable_ipv6`. They are
  zeroed on the wire because on a remote node they belong to the agent; here the
  front is the agent, so applying them verbatim would have set the listen port
  to zero on the first reload and taken the node off the swarm.

## v3.141.0 - 2026-08-25

### Changed
- Internal: everything that talks to an engine now holds a stable handle
  (`EngineRef`) instead of a copy of its client. No behaviour change today; it
  is what makes restarting an engine without restarting Hydra possible at all.

  A client does not survive its process: `ltclient` dials its two sockets once
  and never redials, and `EngineProcess` holds exactly one client created with
  it. Twenty-two places took a copy -- including both tracker announcers, which
  would have gone on announcing into a closed socket while the engine ran fine
  beside them, with no error and no log.

## v3.140.1 - 2026-08-25

### Added
- Internal: `MigrateSidecars` folds `engines.json` into `[[agent]]` entries.
  **Deliberately not run automatically.** Rewriting someone's `default.toml` at
  boot is the riskiest thing this codebase could do, and the reader added in
  3.140.0 already accepts the new shape, so the array can be adopted by hand at
  no risk. The function is tested and callable; wiring it to a boot path is a
  decision on its own.

## v3.140.0 - 2026-08-25

### Added
- **An `[[agent]]` entry with no `addr` now describes an engine that runs here.**
  One array for every node: `addr` present means reached over the network,
  absent means started by this process. It is the shape the config converges on
  now that one agent means one engine, and it makes `[race]`/`[hoard]` what they
  already half were -- fleet-wide profiles per role.

  ```toml
  [[agent]]
  name = "local-vpn7"
  role = "race"
    [agent.session]
    listen_port = 26991
    bind_interface = "wg7"
  ```

  Additive, unlike `[[engine]]` blocks: the primaries are not displaced. Reusing
  a primary's id overrides that engine instead of colliding with it. A `role` is
  required, so an entry that merely forgot its `addr` is not silently started
  here.

Nothing writes these yet; existing configs are unaffected.

## v3.139.2 - 2026-08-25

### Changed
- Internal: the TOML editor can now edit and delete `[[array]]` blocks, selected
  by a key inside them. Nothing uses it yet. It is the missing brick for moving
  every node -- local or remote -- into a single `[[agent]]` array, which is
  where the config is heading now that one agent means one engine.

## v3.139.1 - 2026-08-25

### Fixed
- **The Network tab silently wrote into a section the daemon ignores.** A config
  using `[[engine]]` blocks never reads `[race]` or `[hoard]` -- the blocks
  replace them entirely -- but this page only ever wrote those two sections. On
  such a node every save reported success and changed nothing, before or after a
  restart. The page now says so, and refuses the save instead of pretending.

## v3.139.0 - 2026-08-25

### Changed
- **One form to add a node, wherever it runs.** "+ New" in Agents now asks
  whether it runs on this machine or another one. "This machine" starts an
  engine here and it becomes the agent `local-<id>`; "another machine"
  registers one already running elsewhere. There was previously no way to
  create a local agent at all: the Agents form demanded an address, and the
  separate "Add engine" form never said the word agent.
- The separate "Add engine" form is gone. The engines table stays, and now shows
  which agent carries each engine, since that is the name a category references.

## v3.138.1 - 2026-08-25

### Fixed
- **The Engines screen lost its built-in engines.** It looked for an agent
  literally named `local`, which stopped existing in 3.136.0 when this node
  became one agent per engine, so the table silently dropped the race and hoard
  rows and showed only the extra engines.
- The move menu would have offered this node's own engines as if they were other
  machines. A move to "another node" that is in fact this one is not a move;
  intra-node moves are a real feature but not that menu.

## v3.138.0 - 2026-08-25

### Changed
- **Every extra engine is now its own agent.** They were dialled back over a
  loopback port as a single agent called `local-shards` -- N engines behind one
  name, so a category could target "the shards" but never a particular one. An
  engine with id `vpn7` is now the agent `local-vpn7`, nameable in a placement
  list like any other. Naming one pins its engine, whatever the category's mode
  says.
- The loopback listener, its port and its generated token are gone: the front
  calls into these engines instead of dialling itself.

### Removed
- The `local-shards` agent. Any placement list naming it must be updated to the
  per-engine names.

## v3.137.2 - 2026-08-25

### Fixed
- **A per-agent save path set for `local` stopped being applied in 3.136.0.**
  Splitting this node into `local-race` and `local-hoard` made that key match no
  agent, so the override was silently ignored and the category fell back to its
  flat `save_path` -- torrents landing on the disk the operator had deliberately
  moved them off, with nothing logged. The legacy key is honoured again for both
  engines, and an exact per-engine key still wins over it.

## v3.137.1 - 2026-08-25

### Added
- `hydra_agent_row_deltas_total` in `/metrics`: rows updated from an agent's
  event stream rather than from a full re-listing. A stream that dies quietly,
  with the poll covering for it, looks exactly like a working one -- the only
  way to tell is that this stops climbing. It has to be visible before the
  polling cadence is relaxed on the strength of it.

## v3.137.0 - 2026-08-25

### Added
- **Remote agents' rows now follow their event stream.** Their torrents' rates
  and peer counts update from the delta the engine already emits every second
  instead of waiting for the next full re-listing, so the table is live between
  polls rather than only at them.

The polling cadence is unchanged on purpose. This release only makes the cache
fresher; relaxing the polling is a separate step, taken once a live deployment
shows the streams are really carrying the traffic. An agent whose stream cannot
be opened keeps being polled exactly as before.

## v3.136.2 - 2026-08-25

### Changed
- Internal: the row cache can now apply an agent's event stream instead of
  re-listing. Nothing subscribes yet, so no behaviour change. A stats delta
  updates rows in place and may never create one; adds ask for a refresh
  because they do not carry enough to build a row.

## v3.136.1 - 2026-08-25

### Changed
- Internal: the agent row cache is keyed per row instead of being a flat list.
  No behaviour change. It is the shape a single torrent's update needs, and the
  step before the cache stops being rebuilt from a full re-listing on every
  refresh -- which costs 209 ms and 271 MB at 198k torrents.

## v3.136.0 - 2026-08-25

### Added
- **One agent per engine on this node.** The race engine and the hoard engine
  are now two separate agents, `local-race` and `local-hoard`, so a category can
  send race torrents out of one tunnel and hoard torrents out of another on the
  same machine. Naming one of them in a placement list pins that engine even if
  the category's mode says otherwise.

### Changed
- The agents list shows two entries for this node instead of one.
- `local-race` and `local-hoard` join `local` as names a dialled agent may not
  take, so a remote node cannot claim one and have every action meant for it run
  here instead.

`local` keeps working and means exactly what it always did: this node, with the
engine chosen by the mode. It stays valid in categories, save-path overrides and
job params, so nothing needs migrating.

## v3.135.2 - 2026-08-25

### Fixed
- **The double counting was only half fixed in 3.135.1.** That release excluded
  this node from the hoard row collector, but three more places combine the
  local contribution with the agent list the same way, so the race engine still
  reported 28 torrents for 14. `agentsSnapshot` now excludes this node by
  default -- which is what all twelve of its callers were written to assume --
  and the two views that present agents by name ask for the full list
  explicitly.

**Do not run v3.135.0 or v3.135.1.**

## v3.135.1 - 2026-08-25

### Fixed
- **Every torrent was counted twice.** 3.135.0 made this node's engines a
  registered agent, which silently enrolled them in the agent-row collector --
  whose totals are added ON TOP of the local counters. `/api/status` reported
  396592 torrents for the 198296 the database holds, and every listing doubled
  with it. Nothing was written and nothing could be: `info_hash` is a primary
  key. Rolled back in production within minutes of the reading; anyone who ran
  3.135.0 should upgrade rather than trust any count it showed.

**Do not run v3.135.0.**

## v3.135.0 - 2026-08-25

### Changed
- **This node's own engines are now a registered agent instead of a special
  case.** They were previously synthesised into the agents list and hardcoded
  as the name "local" in the placement. One code path now addresses every
  engine, local or remote, which is what one agent per engine needs.
- **"Online" for a local engine now means it answered.** The synthesised entry
  reported an engine online from a non-nil pointer alone and never pinged it,
  so a wedged local engine showed green here while every action against it
  hung. It is pinged like any other now.

- The local node's exit IP no longer goes blank. `internal/agent` keeps its own
  public-IP cache, which is cold at that point and holds a retry backoff after
  its first failure, so the field a synthesised entry used to fill came back
  empty and stayed empty. A local node's egress is this daemon's egress, so it
  falls back to the value this package already tracks.

Nothing is renamed: the agent is still called `local` and still hosts both
engines, so existing categories, placements and save paths are untouched.

## v3.134.4 - 2026-08-25

### Changed
- Internal: `AddLocalAgent` registers an engine of this process under an agent
  name, with no dialling and no discovery round-trip. Still unused, so no
  behaviour change. Unlike the remote path it accumulates engines under one
  name instead of replacing them, because it is called once per engine.

## v3.134.3 - 2026-08-25

### Changed
- Internal: this process can now address its own agent server without a
  listener, a port or a token (`agent.InProcessStub` +
  `grpcclient.NewWithStub`). Nothing uses it yet, so no behaviour change. The
  local path runs the same handlers and the same encodings as the remote one,
  which is what stops a local engine from ever answering differently.

## v3.134.2 - 2026-08-25

### Changed
- Internal: an engine running in this process can now present itself as an
  agent (`localAgentClient`). Not yet wired to anything, so no behaviour
  change. Listing, stats and per-torrent reads go straight to the engine, while
  node-level calls reuse the agent server that already carries the shard
  traffic: performance where it was measured to matter, proven code elsewhere.

## v3.134.1 - 2026-08-25

### Changed
- Internal: the agent registry now holds an `AgentClient` interface instead of
  a concrete gRPC client. No behaviour change. This is the first step toward
  one engine per agent, which needs an engine running in this process to be
  registrable exactly like a remote one. The compiler checked the whole
  surface: 27 methods, 43 call sites, and four methods that were being used
  without anyone having listed them.

## v3.134.0 - 2026-08-25

### Fixed
- **Extra local engines kept the tunnel they were born with.** A shard created
  from the Agents menu stores its own copy of the egress settings in
  `engines.json`, frozen at creation. Every later save on the Network tab
  rewrote `[race]`/`[hoard]` and left the shards pointed at the old interface
  or the old proxy: nothing failed, the page showed the new setting, and the
  shard went on announcing from the old address. Saving the network settings
  now carries the same egress decision to every extra engine of that role. Its
  own listen port, id and role are left alone -- two engines sharing a port
  leaves the second dead at boot.
- **The network check could not see extra engines at all.** A shard on a stale
  or broken tunnel was invisible while every line above it reported green. Each
  one is now measured through its own announce client, and a shard whose
  interface disagrees with its role's engine is reported as a failure with both
  names side by side.

## v3.133.0 - 2026-08-25

### Changed
- **Renumbered to vacate 3.132.x.** Behaviour is identical to v3.132.1; this
  release exists only to clear a version collision. Three different binaries
  were calling themselves `3.132.0` on 2026-08-25: this branch, an unpushed
  automation-engine branch, and the image that happened to be running on
  staging, which was neither. Two of them were local, but a version number that
  identifies more than one binary is worth nothing precisely when it matters
  most -- reading it off a running instance to find out what is deployed.
  Everything above 3.132.x is unambiguous again.

## v3.132.1 - 2026-08-25

### Fixed
- The network check built its own copy of the page fields and filled three of
  them, so the new per-engine warnings read zero values and reported *the race
  engine is bound to no interface* about two engines both bound to tun1. Caught
  on staging. There is now one reader of the config for both the page and the
  check, so a field added later cannot reach only half of its callers.

## v3.132.0 - 2026-08-25

### Added
- **One network interface per engine.** The Direct mode of the Network tab now
  takes a `bind_interface` for the race engine and another for the hoard
  engine, instead of one value shared by both. Give them two WireGuard tunnels
  to spread the two engines across two exit addresses, give them the same one
  to keep them together, or leave both empty on a host with no VPN. The TOML
  always had one key per section; it was this page that flattened them.

### Fixed
- **Announces ignored `bind_interface` and left by the default route.** The
  engine bound its peer sockets to the configured interface, but the tracker
  announce is dialled from the Go side and had no such pin, so peers travelled
  inside the tunnel while the tracker recorded this host's own address. No
  error, no log, and the network check reported green. Announces are now bound
  to the same interface as the peers, and an interface name that does not
  resolve makes the announce **fail** rather than fall back to the default
  route: a failed announce is visible, a silent fallback is not.
- A binding pinned to an interface no longer builds an IPv6 announce client.
  The pinned source address is that interface's IPv4, so every v6 announce on
  it could only fail while the dual-family report counted it as a live path.
  A tracker explicitly pinned to IPv6 on such an engine is now refused out
  loud instead of dialled from somewhere else.
- The network check measured the peer path on the hoard engine alone and
  labelled it as though it spoke for both. With one tunnel per engine that
  reported the hoard's address as the race engine's. Both paths are now
  measured, compared, and reported per engine — and the check no longer skips
  the announce/peer comparison in Direct mode, which is exactly where a
  per-engine interface now lives.
- A setup with one engine bound and the other on the default route is called
  out. It is the healthiest-looking failure available: the page shows a real
  tunnel, for half the traffic.

### Changed
- **The `vpn` network mode is now called `gluetun`.** Nothing in it was ever
  about VPNs in general: what separated it from Direct was the presence of
  `bind_interface`, and what it uniquely does is read a forwarded port off a
  gluetun control server. Interface binding moved down into Direct, where a
  bare-metal WireGuard host can finally sit. The mode is now deduced from the
  gluetun keys instead. **No config is rewritten**: an existing install with
  `bind_interface` set and no gluetun keys keeps working exactly as before and
  simply displays as Direct.

## v3.131.1 - 2026-08-24

### Fixed
- **The free-space reserve computed a refusal nobody read.** The add path
  called the variant that drops the error, so a category whose every agent sat
  below its reserve went on placing torrents on the fullest disk instead of
  refusing. The native add now answers 507 and says which category and which
  reserve.

## v3.131.0 - 2026-08-24

### Added
- **Placement strategies that look at the disk, not at a torrent count.**
  A category could only fan out to every agent or pick the one with the fewest
  torrents, and a torrent count is a poor proxy for anything: ten thousand
  small torrents and ten remuxes are the same number and nowhere near the same
  disk. Three strategies join it, all measured at the CATEGORY'S OWN PATH on
  each agent (categories already carry a per-agent path, and two agents can
  point the same category at very different filesystems):
  `most_free_space` (most room), `least_load` (fewest bytes/s moving right
  now) and `fill_then_next` (fill each agent in written order until it hits
  its reserve, so a collection stays on one node instead of being striped
  across all of them).
- **A free-space reserve per category (`min_free_bytes`).** An agent with less
  than that left at the category path gets no new torrents whatever the
  strategy, `all` included, and an add whose every candidate is below the
  reserve is refused rather than quietly sent to the fullest disk.

### Fixed
- **`least_load` was documented but never implemented.** Selecting it fell
  through to the default, which is fan-out: instead of balancing load it
  multi-homed every torrent onto every agent, silently.

## v3.130.3 - 2026-08-24

### Fixed
- **A race torrent stopped by the user read back as `queued` one tick later.**
  Stopping it stamped the intent on the cached row, but the periodic refresh
  rebuilds that row from the engine snapshot, and the engine has never heard of
  a user pause -- so the flag was dropped and the row reverted to the
  scheduler's own word for a hold it may undo. Visible in the UI, in
  `/api/race/torrents` (`user_paused: false`), and to anything reading either.

## v3.130.2 - 2026-08-24

### Fixed
- **A paused torrent kept accumulating seed time.** The eligibility test read
  the state string alone, but the race engine reports a user-stopped torrent as
  `queued` -- the intent lives in `user_paused` -- and `queued` is a state that
  legitimately counts (a scheduler holding a seed is still seeding). Measured
  on staging: 308 seconds credited over a 307 second pause. The counter now
  reads the intent flag as well.

## v3.130.1 - 2026-08-24

### Fixed
- **`seeding_time` was missing from the native list endpoints.** The field was
  on the struct, but the list rows are built by a hand-written projection that
  did not carry it, so `/api/hoard/torrents` and `/api/race/torrents` answered
  without it -- the exact endpoint a retention rule would read.

## v3.130.0 - 2026-08-24

### Added
- **A real cumulative seed time.** `seeding_time` was `now - completed_time`:
  a torrent stopped for a month still reported a month of seeding, and so did
  one whose machine had been off. It is now a counter that only advances while
  the torrent is actually available to seed -- complete, and not stopped by
  the user. A torrent held by a scheduler or force-choked by the disk slot
  manager still counts, because a tracker sees no difference. The counter
  lives in the store, keyed by info_hash alone, so it survives restarts and
  follows a torrent handed between the race and hoard engines.
- **`seeding_time` in the torrent list.** It used to exist only on the detail
  endpoint, so evaluating it over a catalogue meant one RPC per torrent.

### Fixed
- **The qBittorrent shim reported `seeding_time: 0` for everything.** Every
  external retention script -- \*arr, cross-seed, anything reading the shim --
  concluded "never seeded" about the entire catalogue. It now reports the real
  counter.

### Note
- Existing torrents have no history, so the upgrade seeds them **once** from
  the old formula as a documented upper bound; starting the whole catalogue at
  zero would have meant no retention rule could fire for weeks. Everything
  accumulated after the upgrade is really observed.

## v3.129.0 - 2026-08-24

### Added
- **The announce cadence is now graphed in the Benchmark tab.** Every number
  on that page described bytes; how often we actually talk to trackers, the
  one thing a tracker sees and rate-limits on, was visible only as a rolled-up
  log line when `announce_rate_limit` happened to bite. The engine now counts
  announces at the single point they all pass through (http:// and udp://,
  hoard and race, primary and secondary), the bench tick differences those
  counters into announces/second, and a new chart plots the per-engine cadence
  with failures as a dashed subset of it. Sizing a rate limit stops being an
  arithmetic guess from the torrent count.

## v3.128.0 - 2026-08-23

### Fixed
- **A cross-filesystem category move copied the whole payload and only then
  refused it.** Nothing checked the destination before the copy started: the
  only test happened once every byte was written, so a move onto an occupied
  path spent its entire copy to reach a refusal that was knowable in the first
  second. The destination is now examined during preflight and the move is
  refused up front, with `reason: "target_exists"` on the 409 so the UI can say
  what is in the way.
- **An empty destination directory blocked the move for no reason.** Sonarr and
  Radarr create the save path when they grab a release, well before anything is
  downloaded into it, so the ordinary case is a destination that exists and is
  empty. That is no longer an obstacle: an empty directory is removed and the
  payload renamed into its place. Anything with content in it still stops the
  move, untouched.
- **The refusal blamed a race that had not happened.** It always read "target
  appeared during the copy", including when the destination had been sitting
  there since before the move was submitted. It now says which of the two it
  was.
- **The category shown on a row changed even when nothing had moved.** The list
  repainted every selected row at click time, including rows whose payload was
  only queued for a background move that can fail hours later. Only a completed
  relabel updates the row now; a row being moved keeps its category until the
  job is done.

## v3.117.0 - 2026-08-22

### Fixed
- **Opening a torrent that lives on an agent showed nothing.** The hoard list
  already merged rows from every agent, but clicking one asked the local engine
  for the detail and the Content tab, so in a split front + agent deployment
  both came back empty for anything the controller did not hold itself. Detail
  and file listing now go to the agent that owns the torrent, and the row
  carries which agent that is, so the panel matches the line that was clicked.
  Thanks to @the-sblah (#29).
- **The UDP tracker wire test could not run under the race detector.** Its fake
  tracker recorded what it had been told from the serving goroutine while the
  test read those fields back on its own, and a UDP datagram is not a
  synchronisation edge between the two, so `go test -race ./internal/engine/`
  reported a data race and failed. The recorded fields now live behind a mutex
  and are copied out in one go. Test-only: nothing that ships was affected.

## v3.116.0 - 2026-08-22

### Fixed
- **A front that started before its agents were reachable never picked them
  up.** The boot dial ran once; an agent that was still starting, or briefly
  unreachable, stayed unregistered until the whole front was restarted. A
  background loop now re-dials the configured agents every minute until each
  one registers and answers a ping, so the order the machines boot in stops
  mattering. Thanks to @the-sblah (#28).
- **Deleting an agent declared in the TOML no longer undoes itself.** The
  retry loop replayed every `[[agent]]` block unconditionally, and a delete
  made from the Agents menu can only tombstone entries that live in
  agents.json, so an agent declared in the config came back on the next tick.
  A delete now records itself for TOML agents too, and the retry loop skips
  everything in the removed store; restoring an agent still brings it back at
  once.

## v3.115.0 - 2026-08-22

### Added
- **A dedicated agent node now answers a health probe.** Agent-only runs no
  api.Server, so a container built around one had nothing to reply to a health
  check with and every agent came up as "unknown" to whatever orchestrated it.
  The node now serves `GET /health` and nothing else: other paths 404, writes
  405. Healthy means every engine answers a ping rather than merely that the
  process is alive, because an engine can die with the gRPC server still
  replying normally, and a check that only proves the process exists keeps a
  node in rotation that can seed nothing. Each ping is bounded so a wedged
  engine fails the probe instead of hanging it, and the body names the engine
  that failed. The listener defaults to `[daemon] api_host:api_port`, free on
  an agent for want of an api.Server and already published by whatever runs the
  container; `--health-addr` moves it and `--health-addr=off` drops it
  entirely. Thanks to @the-sblah (#27).

## v3.114.0 - 2026-08-22

### Changed
- **A controller node no longer shows an Exit IP in its navbar.** In front-only
  mode the machine running the web UI drives remote agents and holds no engine
  of its own, so the address it egresses from is not the one any torrent
  announces from. Displaying it invited exactly the wrong conclusion when
  checking whether the fleet was leaking. The stat is now gone from the header
  in that mode, and with it the two-minute poll that fetched it; per-node
  addresses stay where they mean something, in the agents tab. Thanks to
  @the-sblah (#26).

## v3.113.0 - 2026-08-22

### Added
- **The agents tab now shows each node's IPv6 exit address next to its IPv4
  one.** The header had been reporting both families for a while, but a remote
  node in the agents table still showed a lone v4 line, so a dual-stack agent
  was indistinguishable from a v4-only one at a glance. Both places now render
  through the same helper: one masked line per family, every address repeated
  in the tooltip so a column too narrow to fit an IPv6 literal never becomes
  the only copy. When IPv6 is enabled in the settings but the host has none,
  the cell says so instead of quietly showing the v4 line alone, which used to
  pass for a working dual stack. Thanks to @the-sblah (#25).

## v3.112.0 - 2026-08-21

### Fixed
- **The slim listing added to v3.111.0 was fetched far more often than it
  needed to be, and gave back only part of what it should have.** Two causes,
  both in how it was cached. Its snapshots lived in a slot of their own, so the
  scheduling loops stopped piggybacking on a listing another caller had already
  paid for. And its lifetime was shorter than the loops' own period, so a 10s
  loop missed its previous snapshot every single firing by construction. The
  frames got 3.9x smaller but there were more of them, which ate most of the
  win.

  A slim request now takes a fresh full snapshot when there is one -- a full row
  carries every field a slim caller reads -- and the slim slot outlives the loop
  period. A full listing is still never served slim rows: that direction would
  blank most of TorrentStatus silently instead of failing.

## v3.111.0 - 2026-08-21

### Changed
- **`list_torrents` can return just the fields the scheduling loops read.** The
  announce reconcile, verify batching and download-slot loops poll the listing
  every 10 to 30 seconds and look at eight fields out of thirty-two. They now
  ask for `slim: true`, and the engine skips what the rest would cost: the name,
  save path, current tracker and announce error strings, and the three mutex
  acquisitions per torrent needed to read them. At 196k torrents this decode was
  54% of everything the Go side allocated.

  Both projections derive state, progress and bytes-done from one shared
  function, so they cannot disagree about a torrent. Without the parameter the
  response is byte-identical to before, and a remote agent answers with the full
  listing rather than needing a newer wire protocol -- the slim field set is a
  subset, so callers cannot tell.

## v3.110.0 - 2026-08-21

### Changed
- **`GET /api/port-forward` no longer builds the whole torrent listing to add
  up one integer.** It summed `num_peers` by materialising a 30-key map per
  torrent -- 196k of them per call -- for a total the engine already keeps in
  its cached stats and exposes through `GetAllStatus`. This was 2.2GB per 300s,
  17% of everything the process allocated. The endpoint is polled by the UI and
  sits in the logger's `SkipPaths`, so none of it appeared in the access log:
  it took an allocation profile to find, not a slow request.
- **The category filter moved into the hoard engine.** The adapter still had to
  copy all 196k `TorrentStats` before dropping the ones it did not want; the
  engine now filters while walking its own cache, so neither the copy nor the
  discarded rows happen.

## v3.109.0 - 2026-08-21

### Changed
- **Answering one category of the qBittorrent shim no longer builds the whole
  catalogue.** Sonarr and Radarr poll `/api/v2/torrents/info?category=...` once
  per category; the handler built a row for all 196k torrents and then threw
  away everything outside the category asked for. The five categories they poll
  hold 4.4k torrents between them, so 97.7% of that work was discarded -- and it
  was the largest single allocator in the process (2.4GB per 90s, 28% of all
  allocation). The hoard side now filters on the struct before building any row,
  and snapshots are cached per scope so a category poll neither builds nor
  invalidates the full listing. An unfiltered listing is unchanged.
- **The list decode no longer grows its slice from nothing.** `encoding/json`
  grows a slice it decodes into by repeated doubling, so decoding 196k torrents
  discarded roughly the whole array again in intermediates -- 2.2GB per 90s,
  25% of all allocation. The decode is now handed a slice sized from the
  previous one.
- **The shared list snapshot is no longer copied on every cache hit.** It is
  handed out directly and is read-only by contract: every caller ranges and
  reads, a refresh replaces the whole result rather than writing through it, and
  nothing sorts or mutates it. The copy it replaces guarded against a sort in
  `enforceDownloadSlots` that now runs only on slices that function derives
  itself.
- **`enforceDownloadSlots` stopped snapshotting the swarm-seed map.** It copied
  all 196k entries every 30s to look up the few thousand incomplete torrents;
  it now looks them up as it needs them, and sizes its index map for what it
  actually holds.

## v3.108.0 - 2026-08-21

### Fixed
- **Announcing leaked memory for as long as the process ran: ~0.3 GB/h at 196k
  torrents, 9 GB of live heap after 29 h.** None of the HTTP clients Hydra
  builds by hand set `TLSHandshakeTimeout`, and a `http.Transport` literal
  zero-values it, which means "no limit" -- only `http.DefaultTransport` sets
  one, and nothing here inherits from it. A tracker that accepted the TCP
  connection and then never finished the TLS handshake therefore blocked its
  dial forever. That alone would only cost one announce, but `net/http` purges
  `Transport.dialsInProgress` from the front only, so the stuck dial pinned
  every `wantConn` queued behind it, each retaining the `connectMethod` built
  from its announce URL. With keep-alives disabled every announce dials, so the
  queue grew by one retained object per announce: 36M live objects behind three
  pinned dials, for 54 requests actually in flight. The `http.Client` timeout
  never covered this -- the dial is detached from the request, so cancelling
  the request does not unblock it. All five hand-built transports now bound
  both the handshake and the response headers, and a test fails the build on
  any `http.Transport` literal that does not.
- **A SOCKS5 proxy that went silent mid-handshake blocked the dial forever.**
  Only the initial connect honoured the context; the greeting, the auth
  exchange and the CONNECT reply were deadline-free socket I/O. The handshake
  is now bounded (and never past the caller's own deadline), and the deadline
  is cleared before the connection is handed back so it cannot leak into the
  data phase.

## v3.107.1 - 2026-08-21

### Fixed
- **Adding a torrent to a remote agent no longer fails with `engine "race" not
  wired on agent`.** An agent names its engines from its own config, where the
  id is free-form (`race-0`) and the role is what says what the engine is. The
  add path put the *role* on the wire as the engine id, so the agent -- which
  indexes its engines by id -- found nothing unless the id happened to be
  spelled exactly like the role. Every other routed call already carried the
  real id, which is why only add broke, and only on agents whose ids are not
  literally `race`/`hoard`. The control plane now resolves a selector (id or
  role) to the agent's real engine id before the call, and an agent that hosts
  no such engine is reported as that, rather than as an opaque gRPC failure.

## v3.107.0 - 2026-08-21

### Fixed
- **The header no longer clips the IPv6 exit address.** The address line was
  capped at 23 characters, which is shorter than a full IPv6 literal, so a
  perfectly ordinary address was shown truncated with an ellipsis and had to be
  hovered to be read. The line is now sized for the longest address there is,
  39 characters, which the header has the room for.

## v3.106.0 - 2026-08-21

### Fixed
- **Torrents living on an agent are back in the hoard list.** The list is
  hydrated and kept live entirely over SSE, and that stream carried the local
  engine only, so a torrent placed on an agent had no row in /#hoard at all --
  it ran, announced and answered over /api/hoard/torrents while looking like it
  had vanished the moment it was moved. The agents' rows are now polled on one
  loop and published into the same stream, feeding the hydration, the live
  push, /api/hoard/torrents and the tab header from a single cache.
- **Stop and start work on an agent's torrents.** Both were applied to the
  local engine, which has never heard of the hash: a 404 on a monolith, and a
  silent no-op on a front-only node whose local engine answers "fine" to
  everything. The intent is now recorded through the agent's own engine, so its
  slot manager stops handing the torrent a slot on the next pass.
- **A routed add keeps its .torrent.** The blob was materialised into a file
  deleted on return, so the five-minute store reconcile -- which captures it by
  reading that path -- counted every routed add a miss and never inserted its
  row. The torrent then carried no category, save path or tags across a
  restart.
- **A front-only node has a working web UI.** Its empty hoard engine returned a
  nil event hub, and /api/events refuses to serve without one, which left the
  whole interface permanently empty.

## v3.105.0 - 2026-08-21

### Added
- **Move or duplicate a torrent between nodes, payload included.** Right-clicking
  a torrent offers an Agent group, present only when there are agents to send to,
  with "Duplicate to agent" (both nodes keep it) and "Move to agent" (the source
  is released once the target is verified and running). The destination is the
  path the torrent's own category defines for that agent, so re-categorising
  stays a separate action instead of being smuggled into a move.
- The bytes travel over the existing authenticated agent connection, one whole
  piece at a time, and every piece is checked against the SHA-1 already in the
  torrent before the receiver writes it. An interrupted transfer therefore
  resumes from the target's own bitfield: nothing else is recorded, because
  nothing else has to be. A move refuses up front when the target has no room,
  and either end may be the node running the front.
- **`POST /api/agents/:name/action`** runs one per-torrent action on a named
  agent: pause, resume, verify, reannounce, remove, and the two category forms.
  The per-torrent endpoints resolve their target by looking locally first, which
  is only unambiguous while a hash lives in one place.
- **`GET /api/agents/torrents`** returns the agent slice of the list on its own,
  so rows living on an agent stay current without reviving the full-list fetch
  that SSE hydration replaced.

### Fixed
- **`--agent-only` could never start on Windows**: the agent built a Unix socket
  path for its engine while the Windows engine only listens on TCP loopback, and
  the monolith's "one race and one hoard" check ran before the agent-only branch,
  so a dedicated agent had to declare engines it never runs.
- **A torrent added to an agent disappeared on restart**: the shipped `.torrent`
  was written to a temporary file deleted as soon as the add returned, while the
  engine kept that path as the torrent's durable location. Nothing was logged.
- **Torrents living on an agent were missing from the list entirely.** The REST
  list has aggregated agents all along, but the list stopped reading it when
  hydration moved to SSE, and SSE streamed only this node's engines.
- **An interrupted cross-node job died on the very restart it was built to
  survive**: unfinished jobs were resumed before the agents were registered.
- **Duplicates broke every "one hash, one place" assumption**: the list keyed
  rows by hash so the second copy replaced the first; selecting one row selected
  both; and per-torrent actions tried the local engines first, so they always hit
  the local copy. Rows and selections are now identified by node and hash.
- Changing the category of a torrent held by an agent no longer refuses with a
  cross-filesystem error measured between two different machines' paths, and
  editing its trackers no longer reports "no such torrent".
- **Deleting a torrent's data left its folder behind, empty.** The torrent's own
  folder is now pruned when emptied, and only ever its own: a single-file torrent
  stored unwrapped has the category directory as its save path.
- Every browser alert and confirm is now Hydra's own modal: styled, non-blocking,
  dismissible, and a confirmation can be declined.
- Context submenus open beside the menu, level with the row that opened them,
  instead of replacing the menu's contents.

## v3.100.0 - 2026-08-21

### Added
- **`HYDRANOS_LOG_STDOUT` streams the log to stdout instead of `hydra.log`.** Under
  Docker, systemd or any other supervisor the log belongs on stdout, where
  `docker logs` and the journal pick it up and rotate it; a file inside the
  config volume is the wrong place to look. Set the variable to anything but
  `0`/`false`/`no`/`off` and no `hydra.log` is opened at all. The mirror is
  attached when the logger is built rather than after the config path is
  resolved, so unlike the file mirror it also carries the lines logged while
  the config is still being read. `ERROR` is no longer echoed to stderr in that
  mode, since the mirror already puts it on the console. The startup banner
  names whichever destination is in use.
- The shipped `docker-compose.yml` now caps the Docker json-file log at
  128 MiB x 5, the ceiling the file mirror already applies to itself. The
  driver caps nothing by default, and this is a chatty log: it reached 41 GB in
  production before the file mirror was capped, and routing it to stdout
  without this would have brought that back.

### Fixed
- **The stdout mirror can no longer stall Hydra.** Every hub entry is formatted
  into the mirror while the hub lock is held, so a mirror that blocks blocks
  every log producer in the process -- the engines' stdout ingestion, gin,
  every `slog` call. A file write returns; a pipe whose reader has stopped does
  not. The stdout mirror therefore writes through a bounded queue and drops
  lines rather than blocking, reporting the number dropped as soon as the
  consumer catches up. The file mirror is unchanged.

## v3.99.0 - 2026-08-20

### Changed
- **Hydra now refuses to start when it is given a positional argument**, instead
  of ignoring it. `flag.Parse` stops at the first non-flag argument and drops
  every flag behind it in silence, so a compose `command:` that repeated the
  binary name -- the form the wiki used to document -- lost `--agent-only` /
  `--front-only` and booted two monoliths: the agent never opened its gRPC
  data-plane, the front came up with local engines of its own, and neither log
  said a word. If your `command:` starts with `hydra`, drop it: the container
  entrypoint already runs `hydra --config <config> "$@"`, so `command:` carries
  the extra flags only, e.g. `command: ["--agent-only", "--agent-addr", ":9090"]`.
  The error names the stray argument and, when it is the binary itself, prints
  that form. Subcommands (`hash-password`, `reset-password`, `set-listen-port`)
  are unaffected.

### Fixed
- A front-only node reports itself ready once its API is up. It has no local
  engine and no state to page back in, so it was fully started already, but the
  readiness flag was never set: `/api/startup` stayed `{"ready":false}` forever
  and the web UI sat behind its "Initializing..." overlay against a backend that
  was answering every other route. Not gated on the agents being reachable --
  agent health belongs to `/api/agents`, and gating here would restore the same
  permanent overlay the moment an agent went down.
- An `[[agent]]` block missing `name` or `addr` is logged instead of skipped in
  silence, naming the field at fault. The documented front-only config omits
  `name`, so the front dialed nothing and said nothing about it, which reads
  exactly like having no agents configured at all.

## v3.98.1 - 2026-08-20

### Fixed
- The category rollups no longer read the whole database. `GROUP BY category`
  had no index, so it scanned every torrents row -- blob included -- which at
  195k torrents is 4 GB and ~19 s, spent holding the store's single connection:
  the tracker list, Add torrent and everything else queued behind it. A
  covering index on `(category, session, save_path)` brings the same query to
  ~0.2 s. The index is built once, at the first boot on this version (~1 min on
  a large database).
- Page load no longer fetches the category rollups when the categories screen
  is not open; the poll loop already did that, per tab.

## v3.98.0 - 2026-08-20

### Changed

- **The peer_id fingerprint is derived from the version instead of being kept
  in step with it by hand, and encodes in base62.** The prefix has four
  characters between `-HY` and the closing dash, and the old encoding spent
  them on decimal digits: one for the major, two for the minor, one for the
  patch. That overflows into a ninth byte at 3.100.0, which the length guard
  truncated back to eight, dropping the closing dash and leaving a malformed
  prefix that trackers accept without complaint. At roughly four minor bumps a
  day, 3.100.0 was days away. The four characters are now base62 -- one for the
  major, two for the minor, one for the patch -- which holds a minor up to 3843
  instead of 99, and the value is computed from `Version` at package init so
  there is no second copy to drift. A version that does not fit panics at
  startup and under test rather than being silently truncated onto the wire.
  `3.98.0` is `-HY31a0-`.

  This changes the prefix for a given version: 3.97.0 was `-HY3970-` and would
  now be `-HY31Z0-`. Nothing on the protocol depends on it, the peer_id being
  regenerated per session, and no third-party client reads it correctly either
  way -- a generic Azureus-style parser takes four independent single-character
  fields, so libtorrent has always rendered 3.97.0 as "HY 3.9.7.0". Base62 is
  what Transmission writes and what its `clients.cc` decodes, and it agrees
  with the base36 libtorrent emits on every value below 36.

## v3.97.0 - 2026-08-20

### Added

- **The agent token can be set from the config file or the environment.** `--agent-token` was the only way to give a node's gRPC data-plane its shared secret, which meant putting it in the command line of every agent -- visible in `ps`, and in the Kubernetes manifest or compose file that spells the command out. It now comes from `[daemon] agent_token` or `$HYDRANOS_AGENT_TOKEN` as well, so the token can travel as a mounted config or a secret reference like every other credential. Precedence runs `--agent-token`, then `$HYDRANOS_AGENT_TOKEN`, then `[daemon] agent_token`; an empty or absent environment variable falls through to the config rather than silently disabling authentication, and `--agent-token=""` remains the explicit way to turn it off. The value is trimmed, because a secret arriving from an env file or a mounted volume usually carries a trailing newline and a token off by one invisible byte fails with nothing on either side to explain why. Where the token came from is logged; the token itself is not. `agentprobe` reads the same variable when `-token` is not given.

## v3.96.3 - 2026-08-20

### Fixed

- **The Jobs table was capped at 600px.** It was wrapped in the add-form
  container, which is the right width for a form and the wrong one for a table
  whose two interesting columns are a release name and a filesystem path: both
  wrapped into narrow ribbons while two thirds of the screen sat empty. The
  table now sits straight in the section, with its controls moved up beside the
  title. Its columns are fixed rather than automatic, so they no longer resize
  on every two-second tick as the byte counts grow a digit.

## v3.96.2 - 2026-08-20

### Changed

- **A job names the torrent it is acting on.** The Jobs list identified a
  torrent by the first twelve characters of its hash, which is unreadable and,
  since the torrent filters do not search by hash, not something that could be
  pasted anywhere useful either. The name is now captured into the job at
  submission rather than resolved when the list is drawn: a job outlives the
  torrent it acted on, so a lookup against currently loaded rows would leave
  exactly the finished and failed entries blank. Jobs created before this fall
  back to the last segment of the destination path, which for a move is the
  release folder. The hash is still shown in full, monospaced and select-all,
  because it is what gets pasted into an API call or grepped out of a log.

## v3.96.1 - 2026-08-20

### Added

- **A Jobs tab.** The move endpoints told the operator to follow the work in
  Jobs and there was no such place. There is now: state, progress, destination,
  and a cancel button while a job is still running. It polls only while it is
  on screen, because a table nobody is looking at does not need refreshing.

### Fixed

- **A move that came back EXDEV gave up instead of falling back to a copy.**
  `stat` cannot promise that a rename will succeed - a source that is itself a
  mount root will not be renamed at all, and overlay and network filesystems
  have rules of their own - so the rename is now the probe and the copy is the
  fallback. On EXDEV the move re-checks the things a copy needs and a rename
  did not: free space, and consent to break hardlinks, which was never asked
  for because the operator had been told this would be a rename. The torrent is
  restarted before the copy begins rather than held stopped for its duration.
- **A torrent whose content root was a mount point would have been relocated
  and then deleted.** Pointing the first real move at a torrent seeding
  directly from a bind-mounted share would have moved the entire volume and
  removed the original. `Inspect` now refuses any source that is a mount point,
  in the preview as well as at submission.

## v3.95.2 - 2026-08-20

### Fixed

- **The category picker did not open on race rows, and the tag picker threw.**
  The previous release meant to drop the hoard-only guard from the category
  submenu. The guard is two lines that appear verbatim in both submenu
  builders, and the edit landed on the first one it found, which was the tag
  picker: category items were shown on race rows but clicking them returned
  immediately, while the tag picker lost the binding the rest of its body reads
  and threw instead of opening. Both are now edited from anchors that include
  the function signature, so each edit can only match one place. Tags stay
  hoard-only, which is why that guard belongs where it is.

## v3.95.1 - 2026-08-20

### Added

- **Change category is offered on race rows, and breaking hardlinks is asked
  about once.** The context menu hid both category items unless the selection
  contained a hoard row, because the endpoint behind them was hoard-only. It is
  not any more: setting a category on a race torrent is precisely how that
  torrent is handed to the hoard. Each torrent is now addressed on the engine
  that actually holds it instead of always on `/api/hoard`. A move that would
  break hardlinks comes back as 409 with a reason rather than a generic
  failure; the browser collects those refusals across the whole selection, asks
  once with the file count and the total size, and retries the ones the
  operator accepted. A queued move answers 202, so a right-click that starts an
  hour of copying does not look like a right-click that did nothing. Recheck
  and tags stay hoard-only: those really are hoard-only operations.

## v3.95.0 - 2026-08-20

### Added

- **Changing a torrent's category relocates its payload data.** On one
  filesystem that is a rename and finishes in milliseconds; across filesystems
  it is a copy that runs for as long as it runs. Both go through the job runner
  rather than one being special-cased into the request, so there is a single
  answer to what is happening to a torrent regardless of which case it fell
  into. An engine handover and a data move compose: a race torrent given a
  hoard-mode category whose `save_path` is elsewhere is handed over first, then
  moved. Refusals are machine-readable because the operator has to answer them:
  breaking hardlinks returns 409 with the count, the bytes, example filenames
  and `retry_with: allow_breaking_hardlinks`; not enough space returns 507 with
  what was needed and what was free. A torrent whose data sits loose in a
  shared category directory is refused outright, because moving it would move
  every other torrent in that directory with it. `GET move-preview` answers the
  same questions without touching anything.
- **Durable background jobs.** Relocating a payload across filesystems takes
  minutes to hours, so it cannot live inside a request: the caller would hold a
  connection open for the duration, a restart would lose track of what was
  half-done, and nothing else could ask what is running. The jobs table and
  runner are deliberately general - a move is the first type, not the only one.
  The move is split in two: `Inspect` only looks, walking the payload and
  counting multiply-linked files, and its findings are what a caller turns into
  a prompt; `Execute` acts, and only after being told explicitly that those
  findings are acceptable, a permission captured in the job's params so a
  resumed job never silently re-answers it. Ordering is the whole design. A
  cross-filesystem move copies into a staging directory beside the target while
  the torrent keeps seeding from the source, verifies what landed, stops the
  torrent, swaps, repoints the engine, restarts it, and only then removes the
  old copy. The source is never removed before the destination is verified and
  in place, so an interruption leaves the payload where the torrent is still
  seeding from it, plus a staging directory the next attempt reuses. Refusals -
  not enough free space, a target inside the source, a target that already
  exists - happen up front, because discovering any of them two hours into
  copying a 400 GB release is the worst possible moment to find out.
- **`[daemon] move_max_mb_per_sec` caps move throughput, at 200 MB/s by
  default.** A cross-filesystem move reads and writes the same disks the
  torrents are served from, and left uncapped it takes whatever the array can
  give while the seeding is what gives way. 200 MB/s sits clearly below what
  the array sustains and still finishes 100 GB in roughly eight minutes. The
  setting distinguishes unset from zero: unset gets the default, an explicit
  zero means no cap at all. Only the copy path is affected, a same-filesystem
  move being a rename that moves no bytes.

### Fixed

- **A job was cancelled the instant the request that created it returned.**
  Jobs were started with the HTTP request's context. The manager now holds the
  daemon's context and `Submit` takes none at all: a job outliving its request
  is the definition of a job, so the API must not offer a way to say otherwise.
  The safety ordering held while this was broken - the source was untouched,
  the target absent, and the torrent still seeding.

## v3.94.0 - 2026-08-20

### Added

- **Per-torrent state moved out of the resume directory and into SQLite.** That
  directory was not slow to read: at production scale, reading the records is
  about 5% of a cold start against 94% spent re-parsing `.torrent` files. It
  was expensive to write. `save_all_resume` rewrote every torrent on every
  five-minute tick whether or not it had changed - roughly 200k file
  create/write/rename cycles every 300 seconds, about 666 per second, on a
  machine that was otherwise idle. Each few-hundred-byte record occupies a
  whole filesystem block, so a sweep dirtied around 780 MiB of copy-on-write
  blocks that the hourly snapshots then pinned, which made the resume directory
  the dominant source of snapshot growth on the pool. A directory of files also
  has no transaction: durability was hand-rolled with `.tmp` plus rename,
  deletions leaked orphans, and a torrent's identity in the Go-side store could
  silently disagree with its progression. Typhon now writes only the rows whose
  fingerprint moved - the hot set rather than the total - in a single
  transaction, to one database per engine. The legacy directory is imported
  once on first start and deliberately left on disk, so rolling back is just
  running an older build. `TYPHON_STATE_DB=0` falls back to the old scheme
  entirely, and `TYPHON_RESUME_JSON=1` keeps both in step.
- **A torrent changes engine by changing its category.** A category already
  carries the engine its torrents belong in, so setting a torrent's category to
  one whose mode differs from its current engine now performs the handover: the
  target adopts the exported record - bitfield, counters, edited trackers,
  added and completed times - and only then does the source let go, so an
  interruption leaves the torrent in both engines rather than in neither.
  Because the record that crosses is the same one a restart would read back,
  the torrent does not re-check a byte. Payload files are deliberately not
  relocated here: the adopting engine seeds the data where it already is.
  Moving a torrent to or from a remote agent is refused outright rather than
  half-performed.

## v3.93.1 - 2026-08-19

### Fixed

- **The first announce after a start left directly, ignoring `announce_proxy`.**
  The race engine built its tracker announcer from a listen port alone, so every
  other announce-egress setting defaulted to nothing - `announce_proxy` included.
  A relay setup whose hoard announced through the proxy therefore had its race
  announces go straight out, handing the tracker this host's own address. It
  showed at startup because the seed keepalive fires on its first tick after a
  restart, when no torrent has a recent announce yet; once the proxied loops had
  run, nothing was due again for 25 minutes and the path looked clean. The
  tracker was left holding a second seeding location per restart, which on a
  tracker that caps locations makes later announces fail outright. `announce_ip`
  and `enable_ipv6` were dropped on the same floor and are now carried too.
  The built-in network check could not have caught this: it runs on demand,
  always in the steady state where the path really is correct.

- **Race announces minted a new peer_id every 30 seconds.** The keepalive built
  a fresh announcer per tick, and building one generates an identity, so the
  tracker saw a stream of distinct peers claiming the same port rather than one
  peer refreshing. The announcer is now built once and rebuilt only when the
  bound port actually moves.

## v3.93.0 - 2026-08-19

### Fixed

- **A resume record could be left truncated by a crash.** Saving one wrote
  straight to its final path, so an interruption part-way through - a crash, an
  OOM kill, a full disk - left a half-written or zero-byte file. Loading can
  only warn and skip such a record, so the torrent silently lost its resume
  state at the next start. Two records were sitting in exactly that state in a
  195k-torrent library, months old and unnoticed, because one warning line in a
  busy log is invisible. Saves now write a sibling temporary file and rename it
  into place, which is atomic: a reader sees the old record or the new one,
  never a partial one.

### Added

- **Startup now reports where its time actually goes.** Reloading the library
  does two very different things: it reads the resume records, then it re-parses
  the .torrent file each record points at. The second is where the piece hashes
  live and is far the larger of the two, but with a single duration in the log
  there was no way to tell them apart, and a slow start got blamed on whichever
  half was easier to imagine. The engine now logs both, with the record count
  and the bytes of .torrent re-parsed.

### Changed

- **A temporary resume file left behind by an interrupted save is now swept.**
  Nothing ever reads one, so without this they would accumulate one per crash
  and never leave.

## v3.92.2 - 2026-08-19

### Added
- **Edit a torrent's trackers from its detail panel.** Add, remove or rename them: the whole list is edited as text, one URL per line, a blank line starting a new tier. Tiers are tried in order, so they are kept rather than flattened. The editor opens from the card header rather than the table, which refreshes on a timer, and that table stops redrawing while the editor is open. The change applies from the next announce and is written to disk, so it survives a restart.
- **`GET` and `POST /api/torrents/:hash/trackers`**, with `add`, `remove`, `replace` and `set` operations. Adding a tracker that is already there reports that nothing changed, so a bulk pass can skip the work; removing the last URL of a tier drops the tier; replacing keeps the URL's position, which is what makes a domain migration safe across many torrents.
- **The tracker panel shows when each tracker last answered**, next to when the next announce is due. Only successful announces move it, so a failing tracker shows how long since it actually worked rather than since we last tried.

### Fixed
- **`POST /api/torrents/:hash/add-tracker` did nothing and answered 200.** It called a no-op on both engines, so every caller since believed it had added a tracker.
- **The tracker list reported only the first URL of each tier**, hiding every fallback a tier held.
- **A tracker edit did not survive a restart.** The engine reloads from its resume records, which carried no tracker URLs, so the list fell back to what the .torrent file said. It is now part of the resume record and wins over the file. The stored .torrent is rewritten as well, with the info dict copied through byte for byte: editing trackers cannot change a torrent's infohash.
- **The race panel showed no announce timings at all**, and its "next announce" read "now" forever. Typhon's internal announce loop is disabled for both engines, so the Go announce cycle is the only source of tracker state, and the race half of that feed had never been connected.
- **The Exit IP block stretched the header.** It was the only header stat with no width limit and the only one carrying horizontal padding, so it ran to roughly 300 pixels and opened a 44 pixel gutter around itself against 24 elsewhere. One address per line now, in a rounded box sized to its content, with the full pair on the tooltip and the incognito masking applied there too.
- **The peer fingerprint still advertised 3.88.0** after three version bumps.

## v3.91.0 - 2026-08-19

### Fixed
- **A missing config file at an explicit `--config` path was fatal.** Only a config Hydra was left to find on its own was ever seeded; passing `--config /config/default.toml` at a path that did not exist logged "Failed to load config" and exited, so a container starting on an empty volume died before it could write one, and died again on every restart. That path is now seeded from the embedded template like any other, in every mode -- `--agent-only` and `--front-only` included -- with `data_dir` pointing at the config's own directory when the path is absolute, matching what `entrypoint.sh` writes on a first run. Deployments that bypass the entrypoint (Kubernetes, in particular) now come up on an empty volume instead of crash-looping. The seed is written to a temporary file and renamed into place, so the agent and the front end of one pod starting together never read a half-written config, and a config seeded as root is handed to `PUID`/`PGID` the way the entrypoint would have. A path that exists but cannot be read, and a path that is a directory, are reported rather than written over, and seeding an explicit path is logged as a warning: a typo in `--config` lands there too, and a fresh config means an instance that knows nothing about the data it was meant to pick up.

## v3.88.0 - 2026-08-18

### Fixed
- **hydra.log grew forever.** Every hub entry was mirrored to a file nothing ever truncated, and the engines log a line per inbound peer connection, so the production instance reached 41 GB on its cache SSD. The mirror now rotates at 128 MiB and keeps five generations, capping it at 640 MiB whatever the traffic.
- **Engine log lines were all filed as INFO,** warnings and errors included, so the Logs tab level filter did nothing for engine sources. The level is written with ANSI colour codes wrapped around it, which the parser did not expect.

## v3.87.0 - 2026-08-18

### Fixed
- **Stopping a torrent left its DHT lookup running forever.** The `get_peers` task only ever exited on the removal flag, and only when the stream happened to yield a peer, so stopped torrents kept querying the DHT for the life of the process. Tasks are now cancelled on stop and on remove, and re-armed on start.
- **The DHT peer lookup had no ceiling on work in flight.** Requests were pushed into an unbounded queue fed by an unbounded channel, and each answer enqueued up to eight more nodes, so a large torrent set grew the heap without bound — the hoard engine reached 28.9 GB before the kernel killed it. Both ends are now capped.

## v3.86.1 - 2026-08-18

### Fixed
- **Dropdowns in the settings looked like plain text fields.** The shared input style used the `background` shorthand, which resets `background-image` and so erased the chevron drawn for every `<select>`. Both the VPN interface and the engine that takes the forwarded port read as a value someone else had set rather than something to click.

## v3.86.0 - 2026-08-18

### Added
- **Choose which engine takes the forwarded port from gluetun.** A provider forwards one port, so one engine gets it and the other keeps its own; until now that was always the hoard, with no way to say otherwise. Hoard seeds around the clock, so being reachable pays off continuously, while race needs peers quickly on a fresh torrent. Turning the choice around moves the setting off the engine that had it in the same save, so the two can never end up bound to the same port.

## v3.85.0 - 2026-08-16

### Added
- **Reset every setting to defaults**, from the button at the right of the settings toolbar. It rebuilds the config from the one a fresh install ships, keeping only the login, the API key and the data directory, since losing those cannot be undone from the UI. The previous config is copied next to it first, under its own name so the next save cannot overwrite it.

## v3.84.2 - 2026-08-16

### Changed
- **The unsaved-changes dialog offers "Save and restart" when the edits need one.** Saving and leaving dropped the user on another page with a restart still owed and the notice about it back on the page they had just left. Settings that apply live still offer "Save and leave".

## v3.84.1 - 2026-08-16

### Fixed
- **The unsaved-changes prompt never appeared.** It used a pluralisation helper that is not a global, so building the dialog threw before it was shown: the page switch was blocked and nothing explained why.

## v3.84.0 - 2026-08-16

### Added
- **Leaving the settings page with unsaved changes now asks first.** Switching to another page discarded them silently, with nothing to show they had existed. The prompt offers three explicit ways out, since two of them lose work: save and leave, discard and leave, or stay. Closing the browser tab warns as well.

## v3.83.4 - 2026-08-16

### Fixed
- **The restart notice sits under the save button instead of at the top of the card.** Saving happens at the end of a long panel, so a notice above everything meant scrolling back up to learn a restart was owed.

## v3.83.3 - 2026-08-16

### Fixed
- **A pending restart no longer disappears when you move around.** Re-rendering the settings page cleared the notice, so changing tab after a save left the daemon running settings nobody could see any more. It is remembered until the restart happens.
- **Every tab announces the restart in the same place.** The Network tab put it at the bottom of its own panel while the others used the banner at the top; there is one banner now, kept in view at the bottom of the card.

## v3.83.2 - 2026-08-16

### Fixed
- **Clicking the address dropped the IPv6 one.** Two pieces of code wrote the header address and only the polling one knew about IPv6, so a manual refresh replaced both addresses with the v4. There is a single renderer now.

## v3.83.1 - 2026-08-16

### Fixed
- **v3.83.0 did not build.** Its commit carried unrelated engine changes that reference a symbol not yet published, so the release tag failed to compile. Only the inbound counter remains.

## v3.83.0 - 2026-08-16

### Added
- **Reachability is now proven by the peers that reach you.** The engine counts connections opened to it, excluding our own addresses so a probe cannot validate itself, and one stranger getting through settles the question in every mode, including inside a tunnel where a self-sent probe is structurally blind. No third-party port checker, nothing about your address or port handed to anyone.

## v3.82.0 - 2026-08-16

### Fixed
- **The reachability dot no longer reports a working VPN as unreachable.** The probe leaves through your own tunnel and comes back to the provider's address, which is not obliged to return it to its own client: measured on ProtonVPN, a port that peers reach perfectly well answers nothing from inside the tunnel. A refusal is now only reported as closed when the probe genuinely came from outside, through a proxy; otherwise the state is unknown and says why, mentioning gluetun's forwarded port when there is one.

## v3.81.3 - 2026-08-16

### Changed
- **The reachability dots are labelled.** Hoard and Race are written beside them, and the tooltip now covers the whole row rather than the dot alone.

## v3.81.2 - 2026-08-16

### Changed
- **Hoard sits above race in the header, and the dots are a little larger.**

## v3.81.1 - 2026-08-16

### Changed
- **The reachability dots lost their letters and now sit one above the other.** With R and H inside them they read as lottery balls; the position carries the engine and the tooltip names it.

## v3.81.0 - 2026-08-16

### Fixed
- **IPv6 turned on but unavailable is now visible.** The setting only makes Hydra listen on IPv6 if the host has an address; on a host without one, ticking it changed nothing and looked exactly like it had worked. The header now shows "IPv6 unavailable" where the second address would be, with the reason on hover.

## v3.80.0 - 2026-08-16

### Added
- **A gluetun mode in the VPN setup.** Tick it and the hoard engine asks gluetun for the port the provider forwarded, binds that, and follows it when the lease rotates. Crucially it does not announce before it has one: publishing the configured port first hands every tracker an address that answers nobody for a whole announce cycle, so announces and peer dials are held from boot until the port is bound. A tunnel that never yields a port releases the hold after ten minutes rather than staying silent forever, since a wrong port is visible and fixable while silence is not.

## v3.79.0 - 2026-08-16

### Changed
- **The header dot now reports whether peers can reach you, not whether you have peers.** It was lit by a peer count, which every connection you opened yourself satisfies: a node nobody could reach looked healthy and stayed leech-only. A background probe connects to the address a tracker publishes for you and completes a BitTorrent handshake, which only your own client can answer, and the dot follows that. Unknown is shown as such rather than as success.
- **One dot per engine.** They listen on different ports and a port forward can cover one and miss the other.
- **Both addresses are shown on a dual-stack host**, since being reachable over one family says nothing about the other.

## v3.78.1 - 2026-08-16

### Fixed
- **A browser could keep serving an old copy of the WebUI.** The page itself was already sent with no-cache, but the scripts and stylesheets carried no cache header, so a browser could hold onto them on its own terms and show bugs that were fixed versions ago on that machine only. They are revalidated now.

## v3.78.0 - 2026-08-16

### Added
- **Apply a client spoof to every tracker in one action.** `POST /api/announce/clients/bulk` and a button in the Trackers tab. Spoofing tends to be an all-or-nothing decision, and doing it host by host is where entries get missed. An empty prefix clears it everywhere the same way.

### Fixed
- **Trackers you have configured stay listed while nothing is announcing.** The listing is built from announces that actually happened, so pausing everything emptied it, exactly when someone is likely to be reconfiguring a tracker. Hosts carrying a spoof or a passkey are now always shown, with no torrent count.

## v3.77.7 - 2026-08-16

### Changed
- **Per-tracker client spoofing and announce IP modes moved to the Trackers tab.** Both are per-tracker settings, but neither was listed under any domain, so they landed in the Other catch-all.

## v3.77.6 - 2026-08-16

### Changed
- **The race drain settings moved to the Session Race tab.** They govern that engine's disk, so filing them under Maintenance split one engine's settings across two tabs.

## v3.77.5 - 2026-08-16

### Fixed
- **The default shown for `data_dir` was wrong.** The settings page announced `/configs`, the shipped config uses `/config`.

## v3.77.4 - 2026-08-16

### Changed
- **Connectivity settings now live only in the Network tab.** Ports, interface, IPv6 and proxy credentials also appeared in the flat Session Race and Session Hoard lists, where they could be set one at a time: a SOCKS5 host without an announce proxy is exactly the combination that relays the traffic while the tracker still records your own address. The Network tab writes them as a set, so it is now the only place that offers them.

## v3.77.3 - 2026-08-16

### Changed
- **The VPN interface is picked from a list instead of typed.** The host already knows which interfaces exist, and a typed name invites a typo or a plausible wrong pick. A value already in the config that matches nothing is kept in the list rather than silently dropped.
- **The network interface card no longer sits above every settings page.** It was informational noise everywhere except the one place the interface is chosen, which is now the picker itself.

## v3.77.2 - 2026-08-16

### Changed
- **The settings save button is now a full-sized button at the end of each panel.** It was a small control in the card header, away from the fields being edited and off screen once a panel scrolls, which is also where the result banner sits: the page now scrolls to it after a save.

## v3.77.1 - 2026-08-16

### Fixed
- **The Network tab's fields no longer form a staircase.** They were plain inputs stretching to whatever space the label left them, so each row started at a different place. They now use the same fixed-width field as the rest of the settings page.

## v3.77.0 - 2026-08-17

### Added
- **A torrent whose files have gone missing is now parked in an error state instead of silently rejecting every request forever.** Until now a torrent could keep its seeding state, keep being announced and keep accepting peers long after its data had disappeared, answering each request for a piece with a reject and nothing else. Nobody was told: not the peers, who kept asking, and not the user, whose torrent looked healthy. A read that fails with "no such file or directory" now moves the torrent to `error`, records the path that could not be opened so it can be read from the torrent's details, and stops both serving and announcing it. Only a missing file triggers this. A transient failure such as running out of file descriptors leaves the torrent alone, so a storage hiccup cannot take a whole catalogue down. Recovery is deliberate: restore the files and recheck, the same as qBittorrent's missing files state.

## v3.76.2 - 2026-08-16

### Fixed
- **The connectivity check gave no sign it was running.** It takes up to a minute, and the button stayed idle throughout, so the click looked like it had done nothing. The button now reads "Checking" and is held disabled until the report arrives.

## v3.76.1 - 2026-08-16

### Fixed
- **The inbound test now proves that the thing answering is your client.** A bare TCP connect was not enough: measured on a real VPN tunnel, the provider accepts every port from inside its own tunnel, forwarded or not, so a port no peer could ever reach was reported as open. The probe now completes a BitTorrent handshake for a torrent the engine actually holds, which nothing else can answer, and reports the peer id that replied.

## v3.76.0 - 2026-08-17

### Removed
- **The announce mode that stopped announcing to a single tracker, added in v3.72.0, has been withdrawn.** A client able to fall silent on one tracker while remaining in its swarm is what private trackers screen their whitelists for, and they screen on whether the client can do it rather than on how it is used: from the tracker's side there is nothing to observe but an absence, so a careful use is indistinguishable from a ratio cheat, and no amount of care on our part is visible to them. The honest need it was meant to serve is already met, and met better, by pausing the torrents: that emits `event=stopped`, so we leave the swarm openly instead of disappearing from it. A tracker still carrying the withdrawn setting in `[announce_ip_modes]` is announced to normally again and logs a warning at startup, rather than being dropped without a word.

## v3.75.1 - 2026-08-16

### Fixed
- **The VPN mode now says when the interface picked is not a tunnel.** Picking an ordinary interface such as eth0 sends peer connections outside the tunnel, or nowhere at all, and the check reports that as the likely cause instead of a bare dial error.
- **The inbound test no longer claims a probe came from inside the local network when it left through a tunnel.** A refusal is now only reported as closed when the probe genuinely reached us from outside, through a proxy; through a tunnel or on a direct setup it turns around at the provider or the router, so the result is inconclusive rather than negative.

## v3.75.0 - 2026-08-16

### Added
- **The connectivity check now tests inbound reachability.** It opens a TCP connection to the exact address and port a tracker hands out for you, leaving by the route peer connections use. Behind a proxy or a tunnel that connection really does arrive from outside, so the answer is firm; on a direct setup it goes out and back over the same WAN address, which tests the router's loopback rather than the outside world, and the report says so instead of giving a verdict it cannot support.

## v3.74.4 - 2026-08-16

### Fixed
- **The connectivity check called a working VPN a leak.** It compared the announce address against the daemon's own address, but inside a tunnel every path shares one address, which is correct rather than suspicious. It now compares the announce path against the peer path, which is what actually catches a relay that carries the traffic without the identity, and it states plainly that a check run from inside a tunnel cannot see an address that exists outside it.

## v3.74.3 - 2026-08-16

### Added
- **French translation of the Network tab.** All 62 new strings, including the mode descriptions, the warnings and the connectivity report.

## v3.74.2 - 2026-08-16

### Fixed
- **The SOCKS5 mode no longer presents itself as a complete setup.** A plain SOCKS5 proxy carries outgoing connections only, so the address announced through it answers nobody and only self-initiated peer connections work. The mode card, the warnings and the connectivity check all say so now, and the check reports inbound reachability as failed rather than untested.

## v3.74.1 - 2026-08-16

### Changed
- **Clearer wording on the Network tab's proxy field.** It explained yesterday's bug instead of saying what the field does, and read as though two addresses were being handed out.

## v3.74.0 - 2026-08-16

### Added
- **A Network tab in the settings, with the connectivity setups as four choices.** Direct, VPN, SOCKS5 proxy, or SOCKS5 plus a PROXY-v2 relay. Only the chosen mode's fields are shown, and saving clears the keys of the other three, so a half-finished attempt from last week cannot survive as something that looks deliberate. The proxy is entered once and wired to both peer connections and tracker announces, which is the pair that used to come apart silently.
- **A "check what actually happens" button.** It measures the address a tracker sees, through the announce path itself, next to the address peers see and this host's own address. When a relay carries the traffic but not the identity, the three no longer agree and the report says so. Setups that cannot work are refused at save time with the reason in words, and environment variables that override the page are listed instead of applying behind it.

## v3.73.0 - 2026-08-16

### Added
- **`announce_proxy`, so tracker announces can be relayed too.** `socks5_outbound_*` only ever covered peer connections; announces were issued by a different code path that read one environment variable and nothing else. A relay configured entirely in the config file therefore hid the peer traffic while the tracker still recorded the host's own address. Set `announce_proxy = "socks5h://user:pass@host:port"` under `[race]`/`[hoard]` to send them through the proxy as well. UDP trackers are skipped while it is set, because SOCKS5 carries TCP only.
- **`announce_ip`** fills the BEP-7 `ip=` announce parameter. Empty (the default) omits it and lets the tracker observe the source address, which stays the right answer for nearly every setup.

### Fixed
- **A proxied peer setup no longer leaks its address in silence.** When a session dials peers through a SOCKS5 proxy but has no announce proxy, startup now says so plainly instead of leaving the operator with a setup that looks correct from every angle they can check.

## v3.72.0 - 2026-08-16

### Added
- **A "none" mode to stop announcing to one tracker.** Set it from the Trackers tab, or as `"none"` under `[announce_ip_modes]`. The tracker is skipped silently rather than recorded as failing, so switching one off does not leave a permanent error in the list, and no rate-limit token is spent on a request that is never sent.

## v3.71.1 - 2026-08-16

### Fixed
- **The announce IP selector could not be used.** It sat in a table row that carries a torrent count and a last-announce time, so the row is rewritten on every poll and the open dropdown was torn out mid-click. The family now moves to the Edit form beside the client spoof and the passkey, and the row shows it read-only.

## v3.71.0 - 2026-08-16

### Added
- **Announce IP column in the Trackers tab.** The per-tracker address family was only reachable by editing the config or calling the API, which made it a setting nobody would find. Each tracker row now carries an auto/v4/v6 selector that applies on that tracker's next announce, and the listing reports the mode in `ip_mode`.

## v3.70.0 - 2026-08-16

### Changed
- **Dual-stack hosts now announce on both address families.** Most trackers record only the address an announce arrives from, so leaving by one family made us unreachable for peers on the other — with nothing failing and nothing logged. Hydra now announces once per family with the same peer_id, one peer at two addresses, which is what libtorrent has always done. A family the host does not have, or that a tracker has no address on, is not tried.
- **`[announce_ip_modes]` "auto" means both families**, not the kernel's pick. Pin `v4` or `v6` for a tracker that miscounts the pair or caps peers per account.

## v3.69.0 - 2026-08-16

### Added
- **Per-tracker announce address family.** On a dual-stack host a plain dial prefers IPv6, so announces leave over v6 and a tracker that records only the announce source address holds a v6 address for us — IPv4-only peers then get a peer entry they cannot dial, with no error logged anywhere. Set `v4` (or `v6`) for a tracker under `[announce_ip_modes]`, or hot via `POST /api/announce/ip-modes`; the default `auto` keeps the previous behaviour. Ignored when an announce proxy is configured, since the egress family is then the proxy's.

## v3.68.0 - 2026-08-15

### Added
- **A Re-check paths button in the import wizard.** The reachability figure was computed once, against the mapping Hydra guessed, so correcting a mapping left the warning stale until you pressed Import and found out. The button re-tests the folders you have typed and marks each row, and it only stats those folders rather than re-listing the library, so it stays instant however large the library is.

## v3.67.0 - 2026-08-15

### Fixed
- **Checkboxes were drawn as full-width empty boxes.** A global rule styled every `input` as a text field, `appearance: none` included, so a checkbox lost its tick and stretched across the dialog. The import wizard's "import everything stopped" option was the visible casualty: it has been there since v3.54.0 and on by default since v3.62.0, but nobody could recognise it as a switch, let alone see that it was already set.
- **A partial torrent could re-download data it already had.** Before adding, the engine probes the disk to decide whether to hash-check instead of downloading, but it only looked at the torrent's *first* file. A partial download very often lacks exactly that one, and the probe then reported an empty disk for a torrent holding most of its payload. Measured on a three-file torrent with two files present: 67% recovered when the missing file was last, 0% when it was first.

### Added
- **The qBittorrent import now says when it cannot find your data.** It samples the library before writing anything and refuses to start if nothing is reachable under the current path mapping, which is what a wrong volume bind looks like. The preview reports the same count, and the final report carries a `data_missing` tally. A complete torrent whose payload is missing is no longer added in seed-mode, which would have announced us as a seeder with nothing to serve. Pass `force: true` to import anyway.

## v3.66.0 - 2026-08-15

### Added
- **`block_mse`, a hot flag that turns encrypted peer connections away.** An encrypted peer cannot use the zero-copy serve path, so it costs RC4 on every byte plus a heap copy per write. The flag refuses MSE in both directions and closes the encrypted sessions already running, since those are the long-lived ones and leaving them in place would hide the effect for hours. Off by default: refusing MSE turns away real peers, which is a trade to measure rather than a default to assume.
- Engine diagnostics gained `mse_inbound_refused`, `mse_outbound_skipped` and `mse_sessions_dropped` so a flip can be confirmed rather than presumed.

## v3.65.0 - 2026-08-14

### Added
- **Hydra updates itself on Windows.** Right-click the tray icon and pick *Check for updates*: it compares against the newest published release, asks before doing anything, then downloads the archive, verifies it against the SHA-256 published beside it, replaces the two executables and starts Hydra again. Settings and data are never part of the archive, so an in-place update is the one route that cannot lose them - unzipping a release into a fresh folder is what leaves people wondering where their torrents went.
- The archive now carries a third file, `hydra-update.exe`. It is a separate program because Windows locks a running executable, so Hydra cannot overwrite itself: the updater is handed Hydra's process id and waits for it to exit before touching a single file. Hydra stops through the tray's own Quit path, the only one on Windows that flushes resume data, so an update costs no re-check.

### Changed
- Nothing is replaced unless the whole download succeeded and matched its checksum, and if any executable fails to land the previous ones are put back. A half-applied update, a new front end against an old engine, is the outcome worth the most effort to avoid. If the updater cannot start at all, Hydra says so and keeps running rather than stopping for an update that never began.

## v3.64.0 - 2026-08-14

### Added
- **Force download, from the torrent list.** Right-click a hoard torrent and pick *Force download*: it holds a download slot from then on, ahead of the seed-rank quota and exempt from the activity cooldown. The engine has been able to do this for a while, but the only way to ask was a hand-written API call. A matching *Forced* filter chip sits next to *Downloading*.
- **Filter counts now follow the filtering.** Each group of chips is counted with the other groups applied but never its own, so picking a category makes every tracker report what it holds *inside* that category, while the tracker list stays whole and switchable. Previously every chip showed its total against the entire hoard no matter what was selected, and the numbers only refreshed when the list itself changed.

### Changed
- **Pins moved from a JSON file to the database.** They were kept in `hoard_pinned.json` beside the engine; they are now a `pinned` column on the torrent row, next to `paused`. The row dies with the torrent, so a pin can no longer outlive what it points at - the old file had accumulated 140 pins on torrents removed long ago. Nothing is carried over from it: a pin only claims a download slot, so a pin on a finished torrent meant nothing worth keeping.
- **A pin now ends when it stops meaning anything.** The slot manager drops any pin whose torrent is no longer incomplete, whether it finished or was removed, and pinning a torrent that has already completed is refused outright rather than accepted and quietly reaped moments later.

## v3.63.0 - 2026-08-13

### Added

- **Hydra now lives in the Windows notification area.** Hovering the icon shows
  the current download and upload rate and the torrent count; double-clicking
  opens the web UI; the right-click menu opens it or quits Hydra.

- **No more cmd.exe window on Windows.** Double-clicking `hydra.exe` starts it
  in the background, with the tray icon as its visible presence. Started from a
  terminal it attaches to that terminal and prints as before, so nothing is
  hidden from anyone who asked to see it; `--console` forces a console for the
  cases in between (a shortcut, a scheduler, debugging). Every line still goes
  to `hydra.log` and to the UI Logs tab either way.

  The two arrived together on purpose: with no console there is no Ctrl+C, and
  Windows never delivers SIGTERM, so removing the window on its own would have
  left no clean way to stop Hydra -- and the clean stop is what flushes resume
  data (v3.61.2). **"Quit Hydra" in the tray menu is that path.**

### Fixed

- **The engine subprocess no longer opens a console window of its own** on
  Windows (`CREATE_NO_WINDOW`), which it would have done as soon as the app
  itself stopped having one to lend it.

- **The Windows README no longer tells you to copy a password out of the
  console.** No password has been generated since v3.55.0 -- you create the
  admin account in the browser on first run. Same stale instruction as the one
  fixed for `install.sh` and the wiki in v3.61.5, missed on Windows.

## v3.62.0 - 2026-08-13

### Changed

- **Imports now land everything stopped by default.** The option existed since
  v3.54.0 but was off, so a migration started announcing before you had a chance
  to check the paths. Uncheck the box to get the old behaviour. Callers of
  `/api/import/{qbit,transmission}/start` that omit `start_stopped` are affected
  too: omitted now means stopped.

### Fixed

- **The import wizard's exit button no longer says "Skip" when opened from
  Settings**, where it cancels rather than skips. It also stopped silently
  dismissing the first-run import prompt when used that way.

- **The progress dialog stops saying "Importing..." once the import is done**,
  which contradicted the "Import complete" line right under it.

## v3.61.5 - 2026-08-13

### Fixed

- **`reset-password` now accepts `--config <path>`**, the form everyone tries
  first because it is how the daemon takes it. It used to store the literal
  string as the filename and fail with `open --config: no such file or
  directory`. The positional path still works.

- **A subcommand placed after other arguments says so instead of starting the
  daemon.** `hydra --config … reset-password …` used to boot the server and sit
  there, which reads as a hang rather than as a mistake.

- **The bare-metal instructions were wrong.** `install.sh` and the wiki told you
  to find the admin password with `journalctl -u hydra | grep -i password`, but
  no password has been generated since v3.55.0 replaced it with a first-run
  screen. On a remote host that screen is refused — it only answers a private
  network, so an instance exposed to the internet cannot be claimed by a
  stranger — which left a seedbox user with no documented way in. The installer
  and the wiki now point at `reset-password`, and the wiki has a section for
  installing without root.

## v3.61.4 - 2026-08-13

### Fixed

- **The release tarballs would not run on an older distribution.** The engine
  was built against the runner's glibc and against OpenSSL as a shared library,
  so it demanded `libssl.so.3` and glibc 2.34 — while the hosts that most want a
  bare-metal install, seedboxes, commonly run Debian 11 (glibc 2.31, OpenSSL
  1.1). The failure was immediate and opaque:

      hydra-engine: error while loading shared libraries: libssl.so.3:
      cannot open shared object file: No such file or directory

  The engine is now built against musl and links nothing at all, matching the
  Go binary which was already static. Verified running on Debian 11, Debian 10
  (glibc 2.28) and Alpine, which has no glibc. Container users were never
  affected and nothing changes for them.

  Release builds now fail if the engine links any shared library, so this
  cannot come back unnoticed.

  The tarball is a little larger as a result. If you hit this, download the
  v3.61.4 tarball and replace both binaries; your config and data are
  untouched.

## v3.61.3 - 2026-08-13

### Fixed

- **The qBittorrent and Transmission imports lost the completion date.** The
  original add date was carried over, but every imported torrent recorded as
  having finished at the moment of the import, so seeding-time rules and the
  "completed on" column read wrong for the whole library.

## v3.61.2 - 2026-08-13

### Fixed

- **The engines never saved their resume data on shutdown.** Every stop, on
  every install since the Typhon engine landed, ended with both engines killed
  after ignoring the shutdown signal for ten seconds apiece — twenty seconds of
  waiting, and nothing written. What survived was whatever the five-minute
  periodic save had last put on disk, so a restart re-hashed pieces that were
  already complete and a torrent that had just finished could come back at 0%.

  The engine now handles SIGTERM and SIGINT and flushes before it exits. A
  clean stop is also much faster: twenty seconds of dead waiting becomes well
  under one.

### Added

- **`HYDRANOS_STOP_TIMEOUT`** sets how long each engine gets to flush before it is
  killed (default `10s`; accepts `45s`, `2m`, or a bare number of seconds). The
  default suits an ordinary instance — a full resume sweep runs at roughly
  36 000 torrents per second on an SSD. Raise it if you hold several hundred
  thousand torrents, and raise your supervisor's stop timeout with it: the two
  engines are stopped one after the other, so the container needs more than
  twice one engine's share.

- **A shutdown budget in the shipped deployment files.** `docker-compose.yml`
  now sets `stop_grace_period: 30s` and the systemd unit `TimeoutStopSec=30`.
  Docker's own default is to kill a container ten seconds after SIGTERM, which
  is not enough for both engines. If you run Hydra from your own compose file
  or `docker run`, add the same budget — see the README and the wiki.

## v3.61.1 - 2026-08-12

### Fixed

- **v3.61.0 shipped without container images.** The new multi-architecture
  build pushed both images correctly and then failed handing their digests to
  the step that publishes the tags, so no image was published at all — neither
  arm64 nor amd64. Nothing was wrong with the images themselves, and v3.61.0's
  binaries and tarballs were unaffected.

  If you pull the container, use v3.61.1: it is v3.61.0 plus this fix. If you
  installed from a tarball, v3.61.0 is already what this release contains.

## v3.61.0 - 2026-08-12

### Added

- **`max_dials_per_sec`, a limit on new outbound peer connections** (per engine,
  under `[race]` and `[hoard]`, in dials per second, `0` = unlimited and the
  default). This is the setting that VPN users behind Proton and similar
  providers actually need. `announce_rate_limit`, added in v3.59.0, capped how
  often Hydra announced but not what each announce produced: one announce asks
  a tracker for 200 peers and every peer that comes back was dialed at once, so
  even 20 announces a second could open thousands of new flows through a single
  tunnel and knock it over. qBittorrent's equivalent knob is connections per
  second rather than announces per second, and this is ours. As a starting
  point, a few hundred dials a second is generous for most links; if a tunnel
  still drops, halve it. The engine's `get_config` now reports a
  `dial_governor` block (live connections, refusals, delays) so a limit set too
  tight is visible rather than guessed at.

- **`start_paused`, holding an engine's outbound traffic at startup** (per
  engine, default `false`). With it set, no announces and no peer dials leave
  Hydra until you press **Start now** in the banner at the top of the page, or
  call `POST /api/startup-pause/release`. It exists because the boot-time wave
  of a large library is exactly what knocks a tunnel over, and until now there
  was no way to reach the settings before it left.

  This hold is process-level and writes nothing: torrents you paused yourself
  stay paused, and releasing the hold does not resume them.

- **Official arm64 container images.** `ghcr.io/kheopsian/hydranos` is now a
  multi-architecture image covering `linux/amd64` and `linux/arm64`, so a Pi,
  an Ampere box or an Apple-silicon Docker host pulls the right one with no
  change to the pull command or the compose file. Linux arm64 *binaries* have
  shipped for a while; only the container was amd64-only.

  Both architectures build in parallel on native runners rather than one of
  them through emulation, and the tags are published as a manifest list once
  both succeed — a tag never carries one architecture and not the other.

### Fixed

- **`max_connections` was doing nothing at all.** The key was parsed and
  reported back by the engine, but no code ever enforced it, so any value you
  set was silently ignored. It is now a real ceiling: at the limit Hydra stops
  dialing new peers. Inbound peers still count towards the total, and so do
  shut dialing down, but they are never turned away — refusing someone who
  wants to leech from you would trade upload against a number. The live count
  can therefore sit above the ceiling; what it will not do is get there by
  Hydra's own dialing.

  **Check your value before upgrading.** Because the setting never had an
  effect, existing values were never chosen against real behaviour, and a
  number that looks reasonable may sit well below what your instance actually
  runs. It is now enforced as written. When the key is absent Hydra no longer
  substitutes a default of its own: unset means unlimited, which is what every
  install has effectively been running until now.

## v3.60.2 - 2026-08-12

### Fixed

- **The Changelog tab showed raw `**` markers and spilled text out of its
  bullets.** The renderer worked one line at a time, so a bullet written across
  several lines ended at the first newline: the rest became a loose paragraph
  outside the list, and emphasis opened at the end of one line never found its
  closing marker on the next, leaving the asterisks on screen. Lines are now
  folded into their block before any formatting is applied, which is what a
  soft-wrapped paragraph or list item actually is. A blank line between two
  bullets no longer splits them into two separate lists either, and backslash
  escapes such as `\*` render as the character rather than the escape.

### Changed

- **The changelog is no longer confined to a narrow column**, going from 820px
  to 1200px so long-form entries use the space the page already has.

## v3.60.1 - 2026-08-12

### Fixed

- **`session_uploaded` lost bytes on every torrent you removed, and never got
  them back.** The session delta is `current total - offset captured at boot`,
  and the total is a sum over the torrents an engine currently holds — so
  removing one makes it drop. The per-engine offsets are decremented to match,
  which keeps their delta honest; a third, combined offset was not, so it drifted
  further from reality with every removal. On a library that churns, the damage
  is not subtle: measured at **2.35 TiB reported against 11.82 TiB actually
  sent**, a factor of five, inside a single afternoon. `/api/status` was
  contradicting itself as a result — `day_uploaded`, built from the per-engine
  deltas, showed five times what `session_uploaded` did for the same window.
  `getSessionDelta()` now sums the two per-engine deltas rather than keeping a
  counter of its own, and the combined offset is gone. The qBittorrent shim
  serves this number too, so anything reading session stats through it (\*arr,
  cross-seed, autobrr) was seeing the same shortfall.

- **Per-torrent `total_uploaded` / `total_downloaded` were always zero in the
  store.** The periodic sync writes every other column of a torrent's row and
  simply never wrote these two, so they sat at 0 for every torrent, forever —
  the intended writer (`UpdateStats`) had no callers at all. They are now filled
  from the engines on the same five-minute cycle, which already rewrites each
  row, so this costs no extra writes. They are written with `MAX()` rather than
  assignment: an engine still loading reports 0 for a torrent it has not reached
  yet, and an absolute write would erase that torrent's history on the next tick.

### Known issues

- **Session stats still start out counting bytes sent before this boot.** The
  offset that makes a session delta mean "since this process started" is
  captured while the engines' stats cache is still empty, so it lands at zero;
  seconds later the loaded torrents' lifetime totals show up and are booked as
  traffic from the current session. Gating the capture on the store import does
  not fix it — the capture already happens after the import. It needs to wait
  for the stats cache to reflect the loaded set. Telemetry only: announces read
  the engine's per-torrent counters, so tracker credit is unaffected.

## v3.60.0 - 2026-08-12

### Fixed

- **A torrent added in seed mode showed 0% for up to a minute.** Adding data you
  already hold is meant to be instant, but progress only caught up on the next
  60-second refresh, which reads as a stall. The `torrent_added` handler now
  reports `progress = 1.0` straight away for a seed-mode add, and the 1 Hz stats
  snapshot derives the same conclusion from the engine's own state instead of
  waiting for the slow path.

## v3.59.1 - 2026-08-11

### Fixed

- **The interface language could only be picked once, on the first-run screen.**
  After the admin account was created there was no way back to it: the choice
  lived in the browser and nothing in the UI exposed it, so anyone who clicked
  past that screen, or who joined an install someone else had set up, was stuck
  with whatever the browser had asked for. Configuration now carries a
  **Language** card next to Display units, listing the same languages. Picking
  one reloads the page, which is the honest way to do it: a DOM that has already
  been translated cannot be translated again, the English keys it was built from
  are gone by then.

## v3.59.0 - 2026-08-11

### Added

- **`announce_rate_limit`: cap how fast announces leave, in announces per
  second.** A large library announces in waves — the scheduler wakes every
  torrent whose deadline has passed and sends them all at once. Behind a VPN
  that wave is a burst of new outbound flows through a single tunnel, and some
  providers (Proton among them) throttle or drop its tail, which shows up as
  tracker failures for no visible reason. The new per-session setting puts a
  token bucket in front of every announce, so the same announces go out spread
  over time instead of in a burst. It covers both `http://` and `udp://`
  trackers. `0` (the default) keeps the previous unlimited behaviour, and
  fractional rates are allowed (`0.5` = one announce every two seconds). Size it
  above your library divided by the announce interval: 16k torrents at a
  30-minute interval need roughly 9 per second to keep up, so a limit of 20
  smooths the burst with room to spare. When the configured rate cannot sustain
  the volume, Hydra says so in the log once a minute rather than silently
  falling behind.

### Fixed

- **`enable_ipv6 = false` did not stop the announce going out over IPv6.** The
  setting governed the peer listener, the tracker's `peers6` list and the
  self-dial filter, but not the announce, which is the only part a tracker
  sees. Go's dialer prefers IPv6 wherever the host has it, so a tracker
  registered a v6 address for someone who had asked for none. The announce is
  now pinned to IPv4 when the setting is off. A configured SOCKS proxy is left
  alone, since the egress family is then the proxy's; a host with no IPv4 says
  so once at boot rather than failing every announce separately.
- **`enable_ipv6` never appeared in an upgraded config.** It was missing from
  the settings written into existing `default.toml` files, so an install made
  before 3.58.0 had no line to find or change: the setting was off, and
  invisible.

## v3.58.4 - 2026-08-11

### Fixed

- **Adopting an orphaned category proposed the wrong engine.** The form opened
  on race with an empty save path, so adopting a label whose torrents all live
  in hoard moved every one of them to the other engine, with nothing on screen
  to say so. The orphan listing now reports the engine most of a label's
  torrents are actually in and the directory most of them sit under, and the
  form starts from those. It proposes rather than imposes, since a majority can
  be unrepresentative; an empty save path never wins that vote, so the real
  directory of a minority beats a blank one.

## v3.58.3 - 2026-08-11

### Added

- **A database that moved to a share can be converted from the interface.** A
  database created on local disk is journalled with WAL, which a share cannot
  host: the fallback opens with `nolock`, and SQLite refuses `nolock` on a WAL
  file outright. Pointing `data_dir` at a share therefore left an install that
  would not start, for a reason nothing on screen explained. Hydra now checks
  before it opens, and when that is what happened it comes up in repair mode:
  no store, no sidecar migration and no engines, since a daemon that runs on
  without its store rewrites its carry-over files from an empty memory. The
  interface explains it and offers one button, which copies each database to a
  `.bak`, converts it, verifies it opens the way a share will, and asks for a
  restart.

### Fixed

- **A JSON sidecar that came back could overwrite the store.** The one-shot
  import of the carry-over files was unconditional, and it overwrites rather
  than merges. Every sidecar is renamed aside once imported, so finding one
  again means a boot that could not open the store wrote it from an in-memory
  state that had never been loaded. Upgrading out of that state then imported
  those files over the real numbers: a lifetime upload counter became a file of
  zeroes, and a category list became whatever single screen its owner had
  opened while degraded. A sidecar is now imported only when the store has
  nothing of its own to lose; anything else is set aside unread as
  `.superseded` and reported at boot.
- **A category label with no category can be adopted, not just deleted.** When
  a definition goes missing the torrents keep the name, and the only action
  offered on the leftover was Delete, which strips the label off every one of
  them. Adopting it defines a category with that name, and since a torrent
  points at its category by name, every torrent already wearing it joins.
- **The categories table stopped flickering.** It was painted twice per
  refresh, once before the orphan list arrived and once after, and rebuilt in
  full every second even when nothing had changed.

## v3.58.2 - 2026-08-11

### Fixed

- **An install that already had a database stopped opening it.** The filesystem
  probe that decides whether `data_dir` needs the network fallback was asked
  about `data_dir/hydra.db` rather than about `data_dir` itself. Where that file
  already existed the probe resolved to the file, then tried to create its test
  socket inside it, which cannot work; it read the resulting `ENOTDIR` as a
  share refusing a socket and put a perfectly local install onto the network
  fallback. That fallback's connection string carries `nolock=1`, and `nolock`
  cannot open a database in WAL mode, so the store failed to open on every boot
  with `SQLITE_CANTOPEN` and Hydra carried on without it: no categories, no
  lifetime counters, and the JSON sidecars rewritten from an empty in-memory
  state. A fresh install has no database file yet, so the walk-up landed on the
  directory and everything worked, which is why only upgrades were affected.
  The probe now asks the directory that would actually hold the socket.

## v3.58.1 — 2026-08-11

### Fixed

- **The engine could dial itself over IPv6.** Turning IPv6 on in production
  opened 8348 connections whose local address was also the remote one: the
  engine calling itself on a Docker bridge address. The self-dial filter only
  ever held our detected *public* addresses, which is all IPv4 ever needed,
  since a machine's own addresses are RFC1918 there and no peer list can hand
  one back. Under IPv6 every address on the host is globally routable, the
  wildcard listener accepts on all of them, and a box running Docker carries one
  per bridge. The filter now also holds the host's own IPv6 addresses, loopback
  and link-local aside, refreshed on the same two-minute push. Installs without
  IPv6 push exactly what they pushed before.

## v3.58.0 — 2026-08-11

### Added

- **IPv6, off by default, per engine.** `enable_ipv6` under `[race]` and
  `[hoard]` makes an engine listen for peers over IPv6 and accept the IPv6
  peers trackers and PEX hand out. Left off, nothing changes: the engine binds
  v4 only, exactly as before, and a tracker that volunteers `peers6` still gets
  its v6 list dropped. Turned on, a v6-only listener is added *beside* the v4
  one rather than replacing it, so v4 peers keep their v4 addresses everywhere
  in the UI, the dedup and the stats. Enable it only where IPv6 actually works:
  announcing an address nobody can reach costs connections.
- **Our own IPv6 is detected, not configured.** With the setting on, the public
  v6 address is looked up the same way the v4 one already was, and pushed to the
  engine self-dial filter alongside it. Without it a tracker handing our own v6
  back to us would have us dialling ourselves. Off, no v6 lookup is made at all.

### Fixed

- **IPv6 peers handed to the engine were silently dropped.** `add_peers` built
  its socket address as `"{ip}:{port}"`, which is only ever valid for v4: a bare
  v6 literal came out as `2001:db8::1:6881`, failed to parse, and the peer was
  skipped without a word. The address is now parsed on its own and paired with
  the port. This also unblocks the v6 peers the DHT already returns.

## v3.57.0 — 2026-08-11

### Added

- **The interface speaks other languages.** A language selector sits on the
  first-run screen, and the choice survives a reload. French is complete across
  the whole UI; German, Spanish, Italian, Dutch and Portuguese cover onboarding
  and navigation. Translating is editing one JSON file, no Go and no JavaScript
  required. The key *is* the English text, so English can never regress: a
  missing entry renders the key, which is already the right English, and a
  partial translation is a valid state rather than a broken screen.

### Fixed

- **The upload chart follows your speed unit again.** On the Benchmark tab it
  had its formatter hard-coded to the *size* unit, so it printed KiB/s whatever
  you had chosen, while every other rate in the UI honoured the setting. It now
  reads the speed unit like the rest, in bytes/s or bits/s.
- **Three French strings no longer leak into the English UI.** The bulk-add
  result line and three chart labels had been written in French and shipped
  that way to everyone. They are English again, and translated properly.
- **The per-tracker chart label reads correctly.** It said `Chart tracker`,
  which parses as neither the chart nor the tracker. It is `Tracker chart`.

## v3.56.0 — 2026-08-10

### Added

- **UDP trackers work.** Announces to `udp://` trackers (BEP 15) were skipped
  outright, so a torrent whose trackers are all UDP had only the DHT to find a
  swarm on. Both announcers now speak it: connect, announce, and a peer list in
  either address family. Connection ids are cached per tracker rather than
  renegotiated for every torrent, which at 100k torrents over a handful of
  trackers is the difference between a normal client and a flood.
- **A UDP announce refuses to run outside your proxy.** SOCKS5 carries TCP; a
  datagram cannot be relayed through it without UDP ASSOCIATE, which Hydra does
  not implement. Rather than quietly send the announce direct, and with it your
  real address, an announce is skipped while `TYPHON_ANNOUNCE_PROXY` is set.

### Fixed

- **The engine package's tests compile again.** They had not since v3.53.0: the
  magnet work added a method to the client interface without updating a test
  stub, so the whole package was skipped, including the download-slot tests that
  guard against churn regressions seen in production.

## v3.55.0 — 2026-08-10

### Added

- **You pick your own admin password on first run.** A fresh install no longer
  invents one: it opens a setup screen and asks. Hydra used to generate a
  password early in boot and only report it at the very end, so a start that
  failed in between left the account taken and the password nowhere, with no
  way in short of `hydra reset-password`. Nothing is generated now, so nothing
  can be lost. Setup answers only while no account exists, and only from
  localhost or a private network. `admin-credentials.txt` is gone with it: a
  plaintext password next to the config, written too late to help.
- **Config on network storage is detected and supported.** Pointing `data_dir`
  at a CIFS/SMB, NFS, 9p, AFS or CephFS mount used to fail at boot with
  `database is locked`, because SQLite's write-ahead log needs a shared memory
  file no share can provide, and because the engines' sockets cannot exist on
  one at all. The store now falls back to a rollback journal held under an
  exclusive lock, the sockets move to local scratch, and a warning says so on
  startup and in the web UI. Read the warning: without the write-ahead log, a
  share that drops mid-write can corrupt the database, so keep backups or keep
  `data_dir` on a local disk. Your downloads can live on the share either way.

### Fixed

- **Torrent data on a share was never the problem.** It only ever needed
  positional reads and writes, which every network filesystem does; it was
  `data_dir` that could not move. The two are now separate concerns.

## v3.54.1 — 2026-08-10

### Fixed

- **A complete torrent that has never run now reports 100%, not 0%.** Seed-mode
  torrents carry no piece map, so one imported stopped read as empty until it
  was started. It is also, at last, no longer re-announced by the race seed
  keepalive while stopped.

## v3.54.0 — 2026-08-10

### Added

- **Import everything stopped.** Both import wizards (qBittorrent and
  Transmission) now offer a checkbox that lands the whole library stopped, so
  you can try Hydra on a real library without a single announce going out.

## v3.53.1 — 2026-08-10

### Fixed

- **A magnet placed on a remote agent now resolves through the right tunnel.**
  The resolution was handed to whichever engine came first on the agent, so a
  hoard placement had its metadata fetched by the agent's race engine. Each
  engine dials out through its own binding, so the lookup — and the address
  peers saw — left by the wrong route.

## v3.53.0 — 2026-08-10

### Added

- **Magnet links work, on race, hoard and remote agents.** A magnet carries no
  metadata, so there was nothing to place: race refused them outright and hoard
  silently dropped the URI and added nothing. The info dict is now fetched from
  the swarm first (BEP 9 ut_metadata) and turned into a real .torrent, which
  then takes the existing add path — so placement, save_path rules and qBit
  shim behaviour are unchanged. The add returns immediately rather than
  blocking on the swarm, and the torrent shows as resolving (metaDL to qBit
  clients) until its metadata lands. Resolution runs on whichever node will
  hold the data, so a remote agent resolves over its own network, and always
  leaves through a configured binding rather than the default route.

- **Hydra serves metadata as well as asking for it.** Peers resolving a magnet
  can now fetch the info dict from us. The raw dicts are not held in memory;
  the .torrent is re-read from disk on the rare occasion a peer asks.

### Note

- Magnet trackers are HTTP(S) only for now: Typhon has no UDP tracker client,
  so udp:// entries in a magnet are skipped and the DHT covers those swarms.

## v3.52.2 — 2026-08-10

### Fixed

- **The restored categories now survive the first save.** The v3.52.1 repair
  wrote them back and lost them minutes later: the boot import dropped the
  store's record for every torrent the engine had already rebuilt from resume
  data, which carries no category, and the next sync wrote that blank view over
  the repair. The import now hands those fields to the engine, no sync runs
  before it finishes, and the repair is allowed one more pass.

## v3.52.1 — 2026-08-10

### Fixed

- **Categories lost on upgrade are restored.** v3.50.0 retired `state.json`
  without moving the categories into the store, so every torrent added before
  that release came up uncategorised. They are read back from the
  `state.json.migrated` the upgrade left behind, once, on the next start.

## v3.52.0 — 2026-08-09

### Fixed

- **Outgoing encrypted connections work again.** The MSE handshake read the
  peer verification constant without skipping PadB, so it landed in the padding
  and every handshake to an encryption-only peer failed. Measured on 15 live
  swarms: 0 of 45 outgoing MSE handshakes succeeded before, 10 of 78 after.

### Added

- **Dial diagnostics.** The plaintext and MSE legs now count separately
  (`dial_plain_*`, `dial_mse_*`), the dial queue is accounted for, and
  `TYPHON_DIAL_TRACE_IH` traces a single info_hash through every dial decision.

## v3.51.0 — 2026-08-09

### Fixed

- **The listen port shown is the one the engine is bound to.** The port-forward
  panel, the Engines table and the qBit shim all read the boot-time config, so
  a hot rebind left them showing a dead port — and the health check probing it.
- **A failed rebind no longer answers OK.** The native endpoint, the shim and
  the gluetun hook all reported success regardless, which left a node on a port
  nothing forwarded. A port set at runtime is now written back to the TOML, so
  it survives a restart.

### Added

- **`POST /api/v2/app/setPreferences`** in the qBit shim, the route VPN
  port-forward scripts expect. `listen_port` is applied; other keys are
  accepted and ignored, as qBittorrent does.

## v3.50.0 — 2026-08-08

### Changed

- **One home for durable state.** The category list, the import provenance and
  the content-layout flag move into the SQLite store, next to the torrents they
  describe. The TOML keeps the daemon's configuration. Existing files are
  imported on first boot and renamed aside, never deleted.
- **`state.json` is gone.** It was the last thing rewritten in full — tens of
  megabytes on every save — for data the store already held.

## v3.49.1 — 2026-08-08

### Fixed

- **The import panel in Config no longer says qBittorrent only.** It opened the
  wizard that offers both clients, but the heading hid Transmission.

## v3.49.0 — 2026-08-08

### Added

- **Import from Transmission.** Point Hydra at Transmission's config folder — or
  upload a zip of it — and it takes the lot: save paths, labels as tags, upload
  history, add dates, and which torrents were stopped. It reads the folder
  rather than the RPC, so Transmission does not even have to be running, which
  is usually how a migration goes. Optionally creates one category per
  destination folder.

### Fixed

- **Imports keep the state torrents had in the client they came from.** A
  torrent you had paused in qBittorrent or Transmission arrives stopped instead
  of quietly starting to seed.

## v3.48.0 — 2026-08-07

### Added

- **Stop and start, the way qBittorrent 5 means them.** A torrent you stopped
  now reads `stopped` and stays that way; one held back by a scheduler reads
  `queued`. Both have their own filter chip, and the qBit shim answers to
  `/torrents/stop` and `/torrents/start` (`pause`/`resume` still work) with
  `stoppedUP`/`stoppedDL`.
- **Stopping tells the trackers you are leaving.** Hydra now sends an
  `event=stopped` announce instead of just going quiet, so the tracker stops
  counting you as an active peer straight away.
- **Bulk stop/start on a whole filter.** Ctrl+A selects everything the current
  filters match, not just the rows on screen, and the action travels as the
  filter rather than as one hash per torrent.

## v3.47.0 — 2026-08-07

### Added

- **PUID/PGID support in the container.** Set both and Hydra drops privileges at
  start, so what it writes belongs to your user instead of root — what the *arr
  stack needs to hardlink it. Unset (the default) still runs as root. Switching
  an existing install over? Chown your data directory first: Hydra only chowns
  its config, never your payload.

### Fixed

- **An add into a directory Hydra cannot write is refused, with the reason.** It
  used to be accepted and then sit in `downloading` forever, failing silently
  whenever a piece arrived.

## v3.46.0 — 2026-08-07

### Added

- **Thread-per-core session pinning, behind a hot flag, off by default.** Pins
  each peer session to one single-threaded runtime so its socket is never
  contended; toggle with `session_pinning` on `POST /api/opt/flags`. Only new
  sessions follow a flip, so it lands over minutes as peers churn.

## v3.45.0 — 2026-08-07

### Added

- **See what is inside a .torrent before adding it.** The Add screen reads the
  files you pick and lists their contents beside the form, parsed in your
  browser — nothing is uploaded until you press Add. A checkbox turns it off.

- **A Content tab in the torrent detail panel**, on both race and hoard: every
  file with its size and share of the total, plus swarm piece availability where
  it exists. Seeding torrents carry no piece map, so there it reads n/a.

## v3.44.2 — 2026-08-06

### Fixed

- **A deleted category no longer comes back after a restart.** Deleting a
  category removed it from the category list and cleared its label from the
  torrents that carried it — in memory only. The label also lives in the store,
  which is what the daemon reloads from at boot, so every one of those torrents
  came back wearing a category the user had deleted. It looked like the deletion
  had been ignored, when in fact it had worked and then been undone by the next
  boot. The sidebar chips are built from the torrents' own labels rather than
  from the category list, which is why the ghosts were so visible. The label is
  now cleared in the store as part of the deletion, in one statement rather than
  a write per torrent — at a hundred thousand torrents that is a single scan
  instead of as many transactions. The race engine gained the in-memory clear
  the hoard engine already had: until now a race torrent kept its label even
  before a restart.

  Two consequences worth stating. Labels stranded by a deletion made *before*
  this fix are not cleared by upgrading — they are still on the torrents, and
  the delete route used to refuse them with a 404 because the category was no
  longer in the list, which left them unreachable. That route now accepts an
  orphaned label and clears it; 404 is reserved for a name nothing carries at
  all. `GET /api/categories/orphans` lists those labels, and the categories
  screen shows them with a delete button, since that screen holds the only one.
  They are deliberately kept out of the add-torrent dropdown: a category that no
  longer exists is not something to assign.

  Closes #7.

## v3.44.1 — 2026-08-06

### Fixed

- **A tracker override set from the interface now survives a restart.** The
  tracker editor writes a client spoof, a passkey or a secondary-stats mode
  straight into the announce registry, where it takes effect on the very next
  announce. Nothing ever wrote it down. At boot that registry is rebuilt from
  the config file alone, so every override placed through the UI was silently
  gone the moment the daemon came back, and the only way to keep one was to
  hand-edit `default.toml` — which is why anyone who had done that never saw
  the bug. The three routes now mirror what they set into `[announce_clients]`,
  `[announce_passkeys]` and `[announce_secondary_stats]`, reusing the settings
  editor's machinery: the file is edited line by line so comments, ordering and
  every unrelated line survive, the result must still parse *and* still decode
  into the typed config before it is committed, and the write goes through a
  backup and an atomic rename. Persisting is deliberately not allowed to fail
  the request — the hot change has already applied, so a read-only config file
  yields `"persisted": false` and a warning rather than an override that looks
  rejected while being live. Clearing an override removes it from the file, and
  takes the enclosing table with it once it holds nothing else. One gap remains,
  and it is worth stating: overrides are pushed to remote agents when they are
  set, but an agent that restarts does not get them back, because the control
  plane does not re-push at boot. Single-node installs never meet this.

  Closes #3.

## v3.44.0 — 2026-08-06

### Changed

- **Four control-plane optimisations are now on by default**, measured at
  −41% CPU on the Go process with resident memory unchanged. Each one stays
  switchable at runtime through `/api/opt/flags`.
- **`list_cache` fires at all now.** Its lifetime was a three-second constant
  while the schedulers sharing it tick at ten seconds and above, so every
  caller always found it expired. It is adjustable now and defaults to nine.

### Notes

- `gogc` stays a knob at the Go default of 100: raising it bought 6.6 points of
  CPU for three extra gigabytes of resident memory.

## v3.43.2 — 2026-08-06

### Added

- **Five runtime knobs for profiling the control plane, all off by default**:
  `ipc_prealloc`, `qbit_snapshot`, `totals_cache`, `list_cache_ttl_ms` and
  `gogc`, switchable through `/api/opt/flags`. They ship off so each can be
  measured against the running system; nothing changes until one is turned on.

## v3.43.1 — 2026-08-06

### Fixed

- **Per-peer transfer rates are no longer reported as zero.** The peer panel
  showed every connection at 0 B/s no matter what it was doing, on torrents
  visibly moving hundreds of megabytes. Nothing was wrong with the display or
  with the plumbing between the engine and the control plane: the engine had
  simply never filled the field, emitting a literal `0` for both directions next
  to a TODO. The cumulative byte counters per peer already existed, so only the
  derivative was missing. Rates are now sampled inside the `get_peers` call
  rather than from a background tick — at a hundred thousand torrents, sweeping
  every connected peer on a timer would cost O(all peers) forever to feed a
  panel that is almost never open, whereas this call only happens while someone
  is actually looking. The delta therefore lands over the caller's own polling
  interval. One consequence worth knowing: the first reading for a freshly
  connected peer is still 0, by design. The rate tracker seeds its reference
  point before it will emit anything, which is what stops a peer restored with a
  resumed byte count from reporting a single absurd spike.

## v3.43.0 — 2026-08-06

### Changed

- **The control plane no longer parses every engine reply up to four times.**
  A CPU profile of a 107k-torrent instance showed the Go side burning roughly a
  third of its time in the IPC read loop, on a listing it had already read: each
  frame from the engine was decoded once to test whether it was an event, once
  more for its id, again for its error field, and only then by the caller that
  actually wanted the data. On a `list_torrents` frame — about 100 MB at this
  scale — that is three full JSON walks thrown away per reply. Routing now takes
  a single header-only decode. Measured over 600-second windows on a live
  instance, the Go process drops from 88-96% of a core to about 75%; the
  drift between two identical control windows was around 9%, so the win is well
  clear of the noise but should be read as a range, not a figure.
- **Frame assembly stopped re-scanning what it had already scanned.** Reading a
  frame walked the entire accumulated buffer again on every refill, the way
  `bufio.Scanner` does internally — quadratic in frame size, which is exactly
  the wrong shape for a 100 MB listing. Frames are now assembled in one pass.
  This one deletes a measurable ~27 seconds of rescanning per 600-second window,
  but its effect on total CPU sits below the noise floor: it ships because it
  cannot cost anything, not because the total moved.

### Added

- **`GET`/`POST /api/opt/flags` toggles each IPC optimisation at runtime.**
  Turning a flag off restores the previous code path exactly, which makes it a
  faster rollback than any restart — and restarts are not free here, since they
  reset the per-torrent upload counters that trackers credit by maximum. The
  same switch is what let each optimisation be measured in isolation against a
  real baseline rather than a remembered one. `ipc_frame` and `ipc_route` ship
  on; `list_cache` ships off, because a 3-second shared snapshot never survives
  callers that tick 10 seconds apart — sharing that snapshot deliberately is a
  different change.

### Fixed

- **The profiler had been dead in production for two weeks without saying so.**
  pprof bound to `127.0.0.1:6060`, but Hydra runs with host networking and
  CrowdSec already holds 6060 there, so the bind failed and the error was logged
  at warning level and never seen — while `curl` against the port answered 200,
  because CrowdSec was answering. It now defaults to 6061, honours
  `HYDRANOS_PPROF_ADDR`, logs the address it listens on, and reports a failed bind
  as an error.

## v3.42.2 — 2026-08-04

### Fixed

- **An empty torrent listing is now an empty array, not `null`.** The qBittorrent-compatible `/api/v2/torrents/info` handed out a JSON `null` whenever it had nothing to report, where real qBittorrent always answers with an array. Clients dereference that body directly - cross-seed calls `.find()` on it - so the null threw a `TypeError` in the client instead of reading as "no torrents". The window is narrow but real: during boot, before the engines have restored their state, the default `filter=all` skips every filter and the listing is genuinely empty. Requests that filtered by hash were already safe; only the unfiltered listing could go null.

## v3.42.1 — 2026-08-04

### Fixed
- **A deleted torrent came back after a restart.** Removing a torrent dropped it
  from the engine immediately but left its row in the store until the next
  five-minute sync, and booting reloads from the store — so a restart inside
  that window resurrected it, tags, category and all. The row is now dropped in
  the same transaction that carries the torrent's lifetime bytes away, at the
  moment of removal. (Issue #13, reproduced on a test instance: delete, restart
  within five minutes, torrent back.)
- **The torrent list never exposed the pause intent.** `/api/hoard/torrents`
  builds each row field by field and had no `user_paused`, so the UI could not
  tell a torrent you paused from one a scheduler is holding — the same omission
  that hid `tracker_host` in v3.29.3.
- **Tags and pause set on a freshly added torrent were lost on restart.** Both
  are written with an UPDATE, which quietly touches nothing while the torrent's
  row does not exist yet — and the row only appears at the next five-minute
  sync. Both now ride along with that sync, so the state lands whichever path
  gets there first.
- **A restored pause did not show as paused until the next stats refresh**, as
  the intent was not projected into the stats cache the way tags and category
  already were.

## v3.42.0 — 2026-08-04

### Added
- **Manual pause, and it stays paused.** Torrents can be paused and resumed
  from the right-click menu, from the native API, and through the qBittorrent
  shim — whose pause and resume verbs had been acknowledging requests without
  doing anything. What gets recorded is the *intent*, on the torrent's own row
  in the store, so it survives a restart. This is deliberately not the same
  thing as being stopped: the download and disk slot managers stop and start
  torrents constantly, and a torrent they are holding back now reads as
  **queued** while one you paused reads as **paused**. The schedulers read the
  intent and never write it, so freeing a slot can no longer quietly undo your
  decision. Pausing everything persists too — a restart after "pause all" would
  otherwise resume the whole library.

### Changed
- **The database schema can be upgraded now.** The table definitions were
  `CREATE TABLE IF NOT EXISTS`, which meant a new column would silently only
  ever reach people who started from an empty database. Schema changes are now
  ordered migrations recorded in `PRAGMA user_version`, each applied in one
  transaction with its own version bump. Opening a database written by a newer
  Hydra fails with an explanation instead of running against a shape it does
  not understand.
- **Tags and the lifetime counters moved out of their JSON sidecars** and onto
  the torrent row and a counters table. `tags.json`, `tags_registry.json`,
  `baseline.json` and `baseline_trackers.json` are imported once at startup and
  renamed `.migrated` — kept, never deleted. A node with no database of its own
  (front-only) still uses the files.

### Fixed
- **Removing a torrent can no longer lose or double-count its lifetime bytes.**
  Folding a removed torrent's upload into the carry-over totals and deleting its
  row were two writes to two different files with no transaction spanning them,
  so a crash in between either counted the torrent twice on the next boot or
  dropped its bytes permanently — and lifetime upload cannot be recomputed from
  anything else. Both now happen in a single commit.
- **A torrent waiting for a slot no longer reports itself as stalled to the
  \*arr apps.** The state a stopped torrent actually carries had no case in the
  qBittorrent state mapping and fell through to `stalledDL`/`stalledUP`, which
  is what Sonarr treats as a broken download. It now reports `queuedDL`/
  `queuedUP`, and a genuinely user-paused torrent reports `pausedDL`/`pausedUP`.

## v3.41.3 — 2026-08-04

### Fixed
- **Two blank rows in the race policy header.** The drain-result and warning
  messages each lived inside a permanent row wrapper, so while the message was
  hidden the wrapper still contributed its padding and separator line — the
  panel showed two empty stripes between the disk gauge and the policy toggles.
  The message elements are now the rows themselves, so hiding a message hides
  its stripe.

## v3.41.2 — 2026-08-04

### Fixed
- **The new per-tick eviction cap could hold the pool far above its slot limit.** The cap reprieves evicted torrents, and was meant to pay for each reprieve by dropping an incoming one — but when there were no incoming torrents it reprieved them for free. Right after boot that is exactly the situation: stagger start has every incomplete torrent running and nothing is waiting to come in, so the pool stayed near its full size and shed only a few slots per tick. Observed on the v3.41.1 deploy: 19976 active slots against a 2000 limit. A reprieve is now strictly a swap, so the pool can never exceed its limit and converges on the first tick.

## v3.41.1 — 2026-08-04

### Fixed
- **The download slot manager was pausing healthy downloads, constantly.** With more incomplete torrents than slots, the pool was rebuilt from scratch on every 30s tick and ranked purely on tracker-scrape seed counts — whether a torrent was *currently downloading* carried no weight at all. Two things then made that ranking unstable: the sort was unstable and most of the pool is tied at zero scrape seeds, so the "top N" was effectively redrawn each tick; and the probe quota (a fifth of the slots) rotated on last-attempt time, which taking a slot immediately updated, so a probe slot lasted exactly one tick. Observed in production on a 2000-slot pool over 20k incomplete torrents: up to 1800 slots swapped per tick. Stop/start drops every peer connection, so nothing could stay connected long enough to download, and the progress check then demoted the survivors with escalating cooldowns up to an hour — for a stall the manager had caused itself. A torrent that holds a slot and is making progress now keeps it, ranking runs only for the remaining slots, ties break on info_hash, and a new slot is held for a minimum of 5 minutes before it can be rotated. Rank-driven eviction is additionally capped at 5% of the pool per tick as a backstop.
- **The progress check could demote a genuinely downloading torrent.** It compared completed bytes, which the engine quantises to whole pieces, so a download spread across several large partial pieces could report no progress over an entire window. Live download rate is now accepted as evidence of progress.

## v3.41.0 — 2026-08-04

### Changed
- **In the age/ratio policy, a threshold of 0 now means "no constraint", not "off".** "Older than 0h" and "ratio at least 0" are true of every torrent, so leaving both at 0 makes the policy match everything past the keep floor — which is what the fields read like. The toggle is the on/off switch; the thresholds no longer double as one. The keep floor (`min_age_minutes`) is unchanged and remains the only guard.
- **"Drain now" is no longer greyed out when both thresholds are 0**, since that is now a working policy rather than a dead one.

### Added
- **A warning when an unconstrained policy is set to Delete.** Both thresholds at 0 with the Delete action erases every race torrent past the keep floor. The panel says so, and "Drain now" asks for confirmation before running it. Move → hoard is unaffected.

## v3.40.2 — 2026-08-03

### Fixed
- **"Drain now" looked dead when only the age/ratio policy was on.** The button did run, but the result was thrown away: the check applied the age/ratio policy first and then returned nothing whenever the emergency drain was disabled, so the API always answered `no_drain_needed` — even right after graduating torrents. The age/ratio outcome is now what the check returns in that case.
- **The panel never showed what a drain did.** The button swallowed both the response and any error, so "moved 3 torrents", "nothing matched" and "request failed" all looked identical: nothing. It now prints a one-line result, including the failure message.
- **A policy with no trigger now says so.** Age/ratio enabled with both `max_age_hours` and `min_ratio` at 0 can never match a torrent. The button is greyed out with an explanation instead of appearing armed, and the API reports `no_threshold`.
- **Torrents that match but cannot graduate are no longer silent.** A race category with no hoard category linked made the mover skip the torrent without a word. The result now counts them separately, so a configuration gap is not read as a quiet success.

## v3.40.1 — 2026-08-03

### Fixed
- **Graduation tooltip no longer assumes ZFS/NVMe.** It described the move as "copied to ZFS, removed from the NVMe"; reworded to the hoard category's storage and the race disk, since deployments use all kinds of filesystems.

## v3.40.0 — 2026-08-03

### Added
- **Live progress for race\u2192hoard graduation copies.** While a torrent is being moved to the hoard, the race policy panel shows a progress bar (bytes copied / total) per in-flight graduation, backed by a new /api/drain/graduations endpoint. A torrent already being graduated is never picked twice.

## v3.39.2 — 2026-08-03

### Added
- **The categories table shows each category's graduation target.** A new "Graduate to" column displays the linked hoard category (or a dash), so the race\u2192hoard routing is visible at a glance without opening the editor.

## v3.39.1 — 2026-08-03

### Changed
- **Drain now and the watermark drain now respect the Emergency-drain toggle.** The manual Drain-now button is greyed out unless a policy is enabled, and the watermark cleanup no longer runs (even manually) when Emergency drain is off — so a disabled policy truly deletes nothing.

## v3.39.0 — 2026-08-03

### Changed
- **Race policy panel redesigned into two clear, self-contained policies.** Each policy (Emergency drain; Handle old races) is now one labelled line with its own on/off toggle and an info (i) tooltip explaining exactly what it does. "Handle old races" gets an explicit enable switch (age_ratio_enabled) instead of being implicitly on when a threshold was set.
- **Dropped the hard 507 add-guard.** A new race add on a full NVMe now just triggers a background emergency drain and proceeds — missing a grab was worse than a transient disk-full the drain resolves.

## v3.38.1 — 2026-08-03

### Fixed
- **Editing a category now saves its graduation link.** The category update handler merged fields individually and never copied graduate_to, so adding or changing a race category's linked hoard category was silently dropped (creating a new category already worked).

## v3.38.0 — 2026-08-03

### Added
- **Graduation: move a matched race torrent to the hoard (race→hoard).** The age/ratio trigger gains an action selector — Delete (default) or Move → hoard. On Move, a torrent whose race category is linked (graduate_to) to a hoard category is copied NVMe→ZFS, verified, registered in the hoard in seed mode, then removed from race without re-deleting (global totals preserved). The hoard announces fresh, so there is no tracker over-credit. No link → the torrent is left in place, never deleted. Default off (action delete, and no links by default).

## v3.37.2 — 2026-08-03

### Fixed
- **qBittorrent shim reported the wrong file paths, breaking cross-seed's client-torrent search.** `torrents/files` prefixed every hoard file with the parent directory's name, so a single-file torrent came back as `Movies/movie.mkv` while its `save_path` already ended in `Movies`. Any client rebuilding `save_path + files[i].name` — cross-seed does — landed on `.../Movies/Movies/movie.mkv` and failed to link. Since single-file torrents are the common case in a film and episode library, effectively every searchee coming from the client list failed. `torrents/info`, `torrents/properties` and `torrents/files` now agree on plain BEP-3 semantics: `save_path` is the directory holding the content root, `name` is `info.name`, and file names carry the release directory only for multi-file torrents.
- **`torrents/files` returned a single made-up entry for multi-file torrents.** It never read the engine's file list, so a multi-file torrent was reported as one file named after its own directory (`Release/Release`). It now returns the real files, each with its real size.
- **A seed-mode add of a multi-file torrent pointed the engine one directory too high.** The save path had a level stripped to undo a directory join that a seed-mode add never performs, so the engine looked for the data in a directory that does not exist. The level is now only stripped when the save path really is the content root.

## v3.37.1 — 2026-08-03

### Fixed
- **Race policy fields no longer snap back after editing.** Because race settings are restart-required, the status poll kept reporting the old values and overwrote a just-made change (most visibly the AND/OR selector, which reverted instantly). Edited fields are now held until the page is reloaded.

## v3.37.0 — 2026-08-03

### Added
- **Category links for graduation (race \u2192 hoard).** A race category can now name a target hoard category. It is set in the category editor (shown only for race categories, listing hoard categories). This is the routing foundation for graduation: a graduating torrent will move to its linked hoard category's storage and label. The move itself lands in a following release.

## v3.36.0 — 2026-08-03

### Added
- **Race auto-eviction by age and/or ratio.** A second drain trigger, independent of disk pressure: delete race torrents older than N hours and/or above a ratio, combined with an AND/OR selector. Off by default (both thresholds 0); the min-age floor still protects torrents mid-race. Surfaced on the race policy bar.
- **API admission guard against a full race NVMe.** New race adds (native and the qBittorrent shim) are checked against the disk: when it is at/over the high watermark (or below a configurable free-space reserve), an emergency drain runs first, and only if it still cannot make room is the add rejected with 507. On by default; reserve 0 = act on the watermark alone.

## v3.35.0 — 2026-08-03

### Added
- **Race drain policy panel, above the Race list.** The race auto-drain used to be tailored, opaque, and buried in `[race_drain]` TOML. A compact bar now shows the NVMe usage gauge (with the low/high watermark marks), the Auto-drain toggle, the drain-to/from thresholds, the min-age floor and check interval, a Drain-now button, and a foldable drain history. Editing a value persists it and offers Apply & restart.

## v3.34.0 — 2026-08-03

### Added
- **Uncategorized and Untagged filter pills in the Hoard view.** Two meta-filters let you list torrents that have no category or no tag — handy for triaging what is left after a category or tag is removed. They appear only when categories/tags are actually in use and something lacks one.

## v3.33.4 — 2026-08-03

### Fixed
- **Deleting a category now clears it from its torrents.** Removing a category from the categories menu deleted the category but left the torrents that used it pointing at a dead label. They are now set back to uncategorized (no file move), matching qBittorrent.

## v3.33.3 — 2026-08-03

### Fixed
- **The Speedtest total-throughput labels are now English.** The cards added in 3.33.0 shipped with French labels (test only / total link); corrected for consistency with the rest of the tab.

## v3.33.2 — 2026-08-03

### Fixed
- **The Benchmark tab is now fully English.** A few labels and one error message had been left in French (the A/B comparison title, its middle-point label and Compare button, the speedtest last-test label, a validation message, and the iperf3 config error); they are translated so the tab reads in one language.

## v3.33.1 — 2026-08-02

### Fixed
- **The torrent list no longer shows a 0.00 ratio on our own uploads.** The list kept the engine's raw upload/download ratio (0 when nothing was downloaded) for any seeding torrent that wasn't refreshed by a live stats update, while the detail panel already showed the correct figure. The ratio is now computed against the data held at ingest and rendered the same way as the detail panel, so both agree.

## v3.33.0 — 2026-08-02

### Added
- **The speedtest now reports real link throughput, not just spare capacity.** The periodic speedtest shares the WAN with torrent seeding, so it only ever measured the bandwidth left over after seeding — understating the link. Each run now samples the concurrent engine throughput over exactly its own window and stores it, and the panel shows both the raw test figures and a "total link" line (test + concurrent seeding) per direction.

### Changed
- **"VPN Speedtest" is now just "Speedtest".** The label predated the move to a direct (relay-less) connection and was misleading.

## v3.32.6 — 2026-08-02

### Fixed
- **The torrent detail panel now shows the same ratio as the list.** For a torrent we uploaded but never downloaded, the engine's raw upload/download ratio is 0 (division by a zero download). The list already measures upload against the data we actually hold; the detail panel now does the same, so our own uploads display a meaningful ratio instead of a flat 0.

## v3.32.5 — 2026-08-02

### Fixed
- **The health dot no longer latches red in direct-connection mode.** The exit-IP leak detector flagged the home WAN IP as a VPN leak — correct under the old relay setup, wrong now that the node connects directly by design. It no longer forces the dot red (nor adds a LEAK row) on the home IP; the dot again reflects listen / port-forward health only.

## v3.32.4 — 2026-08-02

### Security
- **The ntfy alert topic is now opt-in via the `HYDRANOS_NTFY_TOPIC` env var, with no built-in default.** Health/watchdog push alerts are disabled unless the operator sets the topic explicitly, so a stock deployment never posts to a shared or third-party topic.

## v3.32.3 — 2026-08-02

### Fixed
- **Settings dropdowns now render dark natively instead of a washed-out light popup.** Custom `<option>` colors are ignored by Firefox-based browsers in the native popup, which left the open list light with an inconsistent selected/hover highlight. Switched to `color-scheme: dark` on the root and dropped the custom option overrides so the browser draws a coherent dark menu.

## v3.32.2 — 2026-08-02

### Fixed
- **The speed unit toggle (bytes/s ↔ bits/s) now applies to the overview and header readouts.** The Race / Hoard / Total upload & download figures were hard-coded to bits (Gbps) and ignored the *Display units → Speeds* setting. They now honor it, like the detail panels already did.

## v3.32.1 — 2026-08-01

### Performance
- **Zero-copy serving is now restricted to non-ZFS backends, so ZFS-backed torrents keep a warm ARC.** On ZFS-on-Linux, `sendfile(2)` reads go through the Linux page cache and bypass the ARC, so serving ZFS-backed pieces zero-copy pushed the hot working set into the kernel's plain LRU and starved the ARC (ZFS's compressed, scan-resistant cache with prefetch). ZFS datasets now serve through the buffered read path so blocks flow through the ARC; the zero-copy fast path is kept for non-ZFS storage (e.g. NVMe/XFS) where the workload is CPU-bound and the ARC is not involved. Detected automatically per torrent — no configuration.

## v3.32.0 — 2026-08-01

### Changed
- **Multi-seeding a torrent from both engines is now first-class.** Dropped the race/hoard anti-dual-announce gate and its announce-offset handoff — they only worked around one tracker's per-user upload crediting, and seeding the same torrent from race and hoard is perfectly legitimate. Both engines announce and seed independently.
- **Dropped the dual-family "secondary announce".** It fired a second announce with an XORed peer_id to register an extra peer, which showed up as duplicate rows in tracker peer lists. qBittorrent covers v4/v6 with a single peer_id — so do we now.

### Fixed
- **Peers can no longer show above 100% progress.** A duplicate HAVE kept incrementing a peer's piece count past the total; each piece is now counted once.

### Internal
- **Self-connection avoidance is dynamic.** Outbound dials abort at the handshake on a matching peer_id, and the self-IP filter is refreshed at runtime instead of a hard-coded list.

## v3.31.0 — 2026-08-01

### Performance
- **Seeding serves page-cache-resident pieces zero-copy, cutting serve CPU dramatically.** When a requested block is already in the OS page cache, Hydra now hands it straight from the cache to the peer's socket with `sendfile(2)`, skipping the three in-memory copies (disk cache → buffer → wire codec → kernel) the previous path paid on every 16 KiB block. On a fully resident working set this sustained ~30 Gbit/s at roughly a third of the CPU the buffered path used — the buffered path capped near 4 Gbit/s while pinning several cores. Blocks that would need a disk read are detected up front with a non-blocking `RWF_NOWAIT` probe and fall back to the buffered, thread-pool-offloaded read, so random reads from spinning storage keep their full disk concurrency and are never throttled by the zero-copy path. Only plaintext TCP peers take the fast path; encrypted (MSE) and uTP peers are unchanged.

## v3.30.6 — 2026-08-01

### Fixed
- **The health dot no longer sticks red after a transient hiccup.** The dot reflects port-forward / listen health (updated every 60s). A separate health poll every few seconds turned it red on any momentary /health failure but never turned it back, so on a busy server it stayed red even though connectivity was fine. That poll no longer touches the dot; the port-forward check is the sole owner.

## v3.30.5 — 2026-08-01

### Fixed
- **Tracker rows keep a fixed height regardless of error length.** A long last-error message wrapped onto several lines, so the row (and the whole table) grew and shrank as errors came and went. The error cell now stays on a single line, truncated with an ellipsis; the full text is still available on hover.

## v3.30.4 — 2026-08-01

### Fixed
- **The Trackers page no longer flickers on refresh.** The tracker table, the per-tracker stats table and its chart selector were rebuilt from scratch on every poll, so the whole page (notably the last-error cells) flickered a few times a second. Each is now re-rendered only when its data actually changed, and the chart reloads only when a tracker is (re)selected rather than on every poll.

## v3.30.3 — 2026-08-01

### Fixed
- **The records aggregate never blocks a request.** Computing the all-time records is a ~90s full scan on a large bench database. Previously the first request after the cache expired paid that cost (and any concurrent record requests queued behind it). GetRecords now serves the cached value immediately and refreshes in the background on the read-only connection (serve-stale-while-revalidate), the cache is warmed at startup, and its lifetime was raised to 30 minutes. The Benchmark tab stays responsive; records simply update a moment later.

## v3.30.2 — 2026-08-01

### Fixed
- **Benchmark, timeline and tracker endpoints no longer hang under a large bench database.** GetRecords computed the all-time records by running several unbounded full scans of the bench_samples table (over a million rows) while holding the single benchmark-DB mutex, taking a minute or more per call. Because every benchmark read and the 5-second sampler share that mutex, a few concurrent record refreshes starved everything else and requests piled up. The main connection now runs in WAL mode, the records aggregate is computed on a dedicated read-only connection so it never holds the write mutex, and the result is cached for a few minutes so repeated polls are instant.

## v3.30.1 — 2026-08-01

### Fixed
- **Per-tracker cumulative totals no longer drop when a torrent is removed.** The tracker stats summed only the torrents currently present, so deleting a torrent made its tracker's lifetime up/down shrink. Removing a torrent now folds its carried UL/DL into a persistent per-(engine, tracker) baseline (same mechanism as the global baseline, saved to baseline_trackers.json), so the cumulative is monotone across deletions and restarts. Trackers with no live torrents left still show their carried-over total.

## v3.30.0 — 2026-08-01

### Added
- **Per-tracker stats in the Trackers tab.** Hydra now records an upload/download rollup per tracker (split by engine) at each benchmark tick and shows it on the Trackers tab: a table with the hoard and race parts side by side — current up/down rate, peers, active/total torrents, lifetime up/down totals and ratio — plus a per-tracker time-series chart with separate hoard and race upload lines. Backed by a new `tracker_samples` table in bench.db; the rollup folds each engine's cached stats under a read lock with no full-list copy, so it stays cheap at 100k+ torrents.

## v3.29.3 — 2026-08-01

### Fixed
- **Tracker column now shows in the race list.** The Tracker column (added in v3.24.0) stayed empty for race torrents. The race list is served over REST from `torrentStatsToMap`, which builds each row field-by-field and never copied the `tracker_host` value — unlike the hoard list, which is streamed over SSE by marshaling the stats struct directly (so it always had it). Added `tracker_host` to the map builder; the race Tracker column and its filter now populate.

## v3.29.2 — 2026-08-01

### Fixed
- **Race timeline graphs and peers now render on networks without internet access.** Chart.js was loaded from an external CDN (jsdelivr), so on any network where the browser could not reach it — corporate wifi, DPI, LAN-only setups — the charting library was missing and the race timeline showed no graphs. Worse, the failed graph render threw before the peers list and event log were drawn, so those disappeared too. Chart.js is now vendored and served locally from the app's embedded assets, and each timeline section renders independently so a failure in one can never blank out the others.

## v3.29.1 — 2026-08-01

### Fixed
- **Recheck now works on seed-mode torrents.** Rechecking a torrent that was added in seed mode (skip-checking) used to fail with "cannot recheck a seed_mode torrent" because such torrents keep no piece picker. Recheck now builds a picker on demand and hash-checks the data on disk; if pieces are missing or corrupt the torrent switches to downloading to refetch them, otherwise it stays seeding. Trusted seed-mode adds still skip the check at add time, so there is no memory cost at scale — only a rechecked torrent allocates a picker.

## v3.29.0 — 2026-08-01

### Added
- **Drag-and-drop column reordering.** Grab any column header in the Hoard or Race list and drop it to change the column order; the layout is remembered per table (and per browser). The tables now render from a column registry, so this shares the same machinery as the right-click "Columns" show/hide menu, which is now keyed by column identity (surviving reordering) instead of position.

## v3.28.0 — 2026-08-01

### Added
- **Tags in the Hoard UI (phase 3).** The Hoard list shows a Tags column and a row of tag filter chips (between the tracker and category chips) to narrow the list to one tag. Right-clicking a torrent (or a multi-selection) offers "Edit tags", a submenu that toggles existing tags on/off and adds new ones, applied to every selected hoard torrent. This completes the tag feature (backend + qBittorrent parity + UI).

## v3.27.0 — 2026-08-01

### Added
- **qBittorrent tag parity (phase 2).** The qBittorrent-compatible API now exposes real torrent tags instead of a placeholder: `torrents/info` reports each torrent's actual tags (and accepts a `tag` filter), `torrents/add` honours the `tags` field, and the standard tag endpoints are implemented — `torrents/tags` (list), `createTags`, `deleteTags`, `addTags`, `removeTags`. This lets autobrr, the *arr apps and other qBittorrent clients read and manage Hydra tags the same way they would a real qBittorrent. (Tagging currently targets hoard torrents.)

### Changed
- The qBittorrent `tags` field previously returned a fixed `hydra:<engine>` placeholder; it now returns the torrent's real tags.

## v3.26.0 — 2026-08-01

### Added
- **Torrent tags (backend, phase 1).** Hoard torrents can now carry multiple qBittorrent-style tags in addition to their single category. Tags are set via `POST /api/hoard/torrents/<hash>/tags` (`op` = set/add/remove) and listed via `GET /api/tags`; they show up in the torrent stats and survive restart (persisted to a `tags.json` overlay). The qBittorrent shim parity and the UI land in follow-up releases.

## v3.25.0 — 2026-08-01

### Added
- **Recheck in the torrent context menu.** Right-clicking a hoard torrent (or a multi-selection) now offers Recheck, which hash-checks the torrent's data on disk and resumes from the verified state. It works for hoard torrents whether they run locally or on a remote agent, and the item is hidden when the selection contains no hoard torrents.

## v3.24.0 — 2026-08-01

### Added
- **Tracker column in the torrent lists.** The Hoard and Race lists now show each torrent's tracker (the announce host from its .torrent), so you can see at a glance which tracker a torrent belongs to and sort by it. In Hoard the column sits just before Category; in Race, before Added. The value is the static tracker of the torrent, so it is shown for every torrent regardless of announce state, with no extra per-torrent lookup.

- **Tracker filter chips in Hoard.** A row of tracker pills (one per tracker, with counts) sits between the status and category filters; click one to show only that tracker's torrents. Combines with the status and category filters.

## v3.23.0 — 2026-08-01

### Added
- **Trackers tab aggregates every node's trackers.** The tab now merges the local announce registry with each connected agent's, so a front-only controller (which runs no engine of its own) can see and manage the whole fleet's trackers instead of an empty list. One row per host with summed torrent counts; each row lists which nodes announce to that tracker, and setting a spoof or passkey still applies globally across the fleet.

## v3.22.0 — 2026-08-01

### Added
- **Tracker overrides now propagate to remote agents.** Setting a client spoof or announce passkey on the Trackers tab is pushed to every connected agent, so a global override stays consistent across a multi-node fleet instead of only affecting the front node. The API response reports how many agents received the push. Each agent still persists its own copy and re-seeds from its config on restart.

## v3.21.0 — 2026-08-01

### Added
- **Trackers tab.** A new top-level tab lists every tracker you are actively announcing to (the hot set of announcing torrents), showing the number of torrents per tracker, the last-announce status, and any tracker error. From each row you can override the announced client identity — the peer_id prefix and User-Agent — to pass a tracker's client whitelist (one-click presets for qBittorrent, Transmission and Deluge), or override the announce passkey. Overrides apply on the next announce with no restart, surfacing in the UI what previously meant editing `default.toml` by hand.

- **`reset-password` command for locked-out admins.** `hydra reset-password <new>` hashes the new password and writes it straight into `[auth] password_hash`, so recovering a lost admin login is a single command (`docker exec <container> hydra reset-password <new>`, then restart) instead of hand-editing TOML.

### Fixed
- **Startup banner no longer points to a nonexistent credentials file.** Once the admin login is configured, the banner claimed the credentials were "already configured (admin-credentials.txt)" — but that file only ever held the first-run temporary password and may be long gone. It now tells you how to reset a lost password instead.

## v3.20.1 — 2026-08-01

### Fixed
- **qBittorrent import now replicates the source layout exactly.** The importer derives each torrent's real content directory from qBit's `content_path` (stat distinguishes multi-file folders from loose single files), so files are found where qBit actually stored them and the per-torrent content-folder flag is recorded correctly. Fixes a regression in v3.20.0 where multi-file and subfolder single-file imports pointed at the wrong path; loose single-file (no-subfolder) imports also import cleanly now.

## v3.20.0 — 2026-08-01

### Added
- **Content layout option (`create_torrent_folder`).** Single-file torrents can now be saved qBittorrent-style — directly in the category/save folder instead of always being wrapped in a per-name subfolder. The `[daemon] create_torrent_folder` toggle (Config tab → General) controls it, **off by default** to match qBittorrent. Multi-file torrents are unaffected (they always keep their own folder). The choice is recorded per-torrent, so it only affects newly added torrents; existing torrents and their paths are untouched, cross-seed export presents loose single files correctly, and category moves relocate the bare file instead of a folder.

### Changed
- Existing installs keep their current behavior: `create_torrent_folder` was already `true` in their config, so nothing changes unless they turn it off.

## v3.19.2 — 2026-07-31

### Fixed
- **Logs tab no longer stays stuck on "Loading..." after a refresh.** Restoring the active tab from the URL hash ran at script-parse time and invoked the Logs loader before its module state was initialized, throwing a TDZ ReferenceError that silently aborted the initial fetch. Tab restoration is now deferred to DOMContentLoaded, so a hard refresh while on the Logs tab loads the backlog as expected (switching tabs already worked).
- **Logs filter selectors sit on one row again.** The global full-width form-control style was stretching each Logs filter dropdown to 100%, forcing them to wrap onto separate lines; they now size to their content and line up horizontally. The Live checkbox is no longer stretched full-width either (same global-style leak, forced back to its natural size).

## v3.19.1 — 2026-07-31

### Fixed
- **Logs tab now uses the full window width.** It was capped at 600px by the shared add-form container; the tab renders edge-to-edge so long log lines no longer wrap prematurely.

## v3.19.0 — 2026-07-31

### Added
- **Logs tab.** A new UI tab backed by the in-process log hub: filter by source, level, time window and free text, live-tail over SSE, and copy/export the current view or open a pre-filled issue from a selection.

## v3.18.3 — 2026-07-31

### Changed
- **Detached banner tuning.** The detached (headless) default is now the 80-wide logo, the version line is centered, and the rule/summary are sized to the logo width for a tidy header in log viewers.

## v3.18.2 — 2026-07-31

### Changed
- **Banner logo margins tightened.** Side margins on the logo are tight-cropped and the detached default steps up to the 100-wide logo.

## v3.18.1 — 2026-07-31

### Changed
- **Full-size logo when detached.** When no console width is reported (w==0, e.g. running detached), the banner prints the full-size logo, since those logs are typically read in wide web viewers.

## v3.18.0 — 2026-07-31

### Changed
- **Adaptive banner ladder.** The startup logo picks between 80/100/120-wide variants based on terminal width, and reads CONOUT$ so the width is detected even when stdout is redirected.

## v3.17.6 — 2026-07-31

### Changed
- **Exit IP pill cursor.** Uses a standard pointer cursor on the Exit IP pill instead of the custom refresh cursor.

## v3.17.5 — 2026-07-31

### Changed
- **Exit IP is now a hover pill.** The Exit IP block became a pill with an always-visible refresh icon and a pointer cursor on hover.

## v3.17.4 — 2026-07-31

### Added
- **Exit IP refresh button.** A refresh button in the Exit IP label, revealed on hover, that spins while a refresh is in flight.

## v3.17.3 — 2026-07-31

### Changed
- **Exit-IP refresh button moved beside the value** in the header, and a manual refresh now plays a brief slot-machine scramble animation on the IP text until the new value lands. The 2-minute background poll still updates silently (no flicker).

## v3.17.2 — 2026-07-31

### Added
- **Manual "refresh IP now" button** next to the header exit IP. It forces a fresh lookup (`/api/public-ip?refresh=1`) that bypasses the cache — handy right after switching a VPN server.

### Changed
- **Public-IP freshness.** Backend cache lowered from 5 min to 90 s and the UI poll from 5 min to 2 min. With the cache TTL now shorter than the poll interval, the old aliasing that could leave the shown IP stale for up to ~10 minutes is gone (worst case ~2 min).

## v3.17.1 — 2026-07-31

### Added
- **Platform-aware update notifications.** Releases now carry a `Platforms:` label (derived in CI from `[windows]`/`[linux]` commit markers; no marker = both), and the in-app update check only notifies when the running OS is targeted — a Windows-only fix no longer nags Linux users, and vice-versa. Releases without a label are treated as affecting all platforms.

## v3.17.0 — 2026-07-31

### Added
- **Adaptive startup banner.** Hydra detects the console width and prints a detailed hydra logo on wide terminals, a compact one on standard 80-column consoles, and a plain wordmark when very narrow — so the banner never wraps into garbage.

## v3.16.9 — 2026-07-31

### Changed
- Startup banner: refined the hydra logo eye placement.

## v3.16.8 — 2026-07-31

### Changed
- Startup banner: reptilian slit eyes on the hydra heads.

## v3.16.7 — 2026-07-31

### Changed
- Startup banner: added eyes to the hydra logo.

## v3.16.6 — 2026-07-31

### Added
- **Real hydra logo in the startup banner**, rendered as shaded ASCII from the project emblem (replaces the placeholder wordmark).

## v3.16.5 — 2026-07-31

### Added
- **In-process log hub + clean startup console.** All logs (Go, HTTP, and the Typhon engine's stdout/stderr) now funnel into a bounded ring buffer plus a `hydra.log` file next to the config, instead of flooding the console. The console shows only a human startup banner; the generated admin password is printed there in a readable box and saved to `admin-credentials.txt` — and never written to the log stream. High-frequency poll endpoints are excluded from HTTP request logging.

## v3.16.4 — 2026-07-31

### Fixed
- **Windows: the engine watchdog falsely reported the engine dead every ~30 s** and restarted in a loop. Its liveness check read `/proc/<pid>/stat`, which does not exist on Windows; it now uses `OpenProcess` + `GetExitCodeProcess`. (The per-engine RSS ceiling stays Linux-only.)

## v3.16.3 — 2026-07-31

### Fixed
- **Windows: the DHT crashed immediately with `os error 10054` (WSAECONNRESET)**, taking the engine into a restart loop. The DHT's UDP socket — created directly by `librqbit-dht`, bypassing the dual-stack helper patched in 3.16.1 — now sets `SIO_UDP_CONNRESET` on Windows and tolerates connection-reset errors in its read loop. Linux unaffected.

## v3.16.2 — 2026-07-31

### Fixed
- **Docker image build (docker workflow / GHCR) and local prod rebuilds.** The vendored `librqbit-dualstack-sockets` crate is referenced via a `[patch]` path `../third_party/...`, but the Dockerfile's Typhon build stage only copied `typhon-engine/`, so the patch path didn't resolve and the image build failed. The Dockerfile now copies `third_party/`. Release tarballs/zip were unaffected.

## v3.16.1 — 2026-07-31

### Fixed
- **Windows release build.** The vendored `librqbit-dualstack-sockets` crate's SIO_UDP_CONNRESET fix calls `WSAIoctl`, which windows-sys 0.59 gates behind the `Win32_System_IO` feature (its signature references `OVERLAPPED`). That feature was missing so `WSAIoctl` was compiled out and the Windows build failed. Added it. Linux unaffected.

## v3.16.0 — 2026-07-31

### Added
- **Per-disk seed-slot regulation (HDD quiet mode).** Advanced, opt-in via `[hoard.disk_slots]` (off by default). Bounds how many torrents actively serve pieces from each disk at once so a spinning drive stays quiet (fewer concurrent seeks/noise). Over the cap, the least-critical seeders (many sources + slow upload; rare torrents protected) are *serving-suspended* — force-choked so they do zero disk I/O while staying connected and announcing (seedtime preserved, instant resume), not paused. A waiting queue resumes the most-demanded torrent when the disk frees up, with cooldown/hysteresis/warm-up to avoid flapping. Configured per drive letter (Windows). Linux path-prefix groups and a per-disk read elevator are planned follow-ups.

## v3.15.3 — 2026-07-31

### Changed
- **qBit import now logs a failure breakdown.** On completion it emits a bucketed summary of why torrents failed (e.g. `export: timeout x280 | export: http 404 x15 | add: ...`) instead of only a bare `failed=N` count, so a slow or lossy import can be diagnosed from the logs without inspecting each torrent.

## v3.15.2 — 2026-07-30

### Fixed
- **Header exit-IP briefly showed the home WAN IP at launch.** The shared SOCKS5 exit dialer is now installed before anything can call the public-IP lookup, so the first lookup goes through the proxy instead of racing it and caching the direct (home) IP for 5 minutes. Also refreshed the front-end leak-detection list with the current home WAN IP so a real leak is flagged.

## v3.15.1 — 2026-07-30

### Changed
- **Windows: the auto-generated config binds the web UI to `127.0.0.1`** (localhost only) instead of all interfaces, so a desktop install is not exposed to the LAN out of the box. Set `api_host = "0.0.0.0"` in the generated `default.toml` if you want to reach the UI from other machines. Linux defaults are unchanged.

## v3.15.0 — 2026-07-30

### Added
- **Zero-setup start.** Run `hydra` with no `--config` and it finds a `default.toml` next to the executable (or the working directory); if none exists it writes a fresh one there and starts. A relative or empty `data_dir` now resolves next to the executable, so an unzipped build runs from anywhere and keeps its data beside it. On Windows this means: unzip, run `hydra.exe`, done — no config editing, no `--config`. Docker/systemd installs pass `--config` explicitly and are unaffected.

## v3.14.0 — 2026-07-30

### Added
- **Windows support.** Hydra now builds and runs natively on Windows (`hydra.exe` + `hydra-engine.exe`), published as a zip on each release alongside the Linux tarballs. On Windows the daemon and the Typhon engine talk over a TCP loopback socket (the Unix domain socket stays the default on Linux). VPN routing is delegated to the system VPN client — the Linux fwmark/SO_MARK path is disabled on Windows. jemalloc heap profiling stays Linux-only; Windows uses the system allocator.

## v3.13.9 — 2026-07-30

### Fixed
- **Trackers rejecting announces** ("invalid peer_id length: 21"). Since v3.11.0 the peer_id prefix was 9 bytes instead of 8 (the version encoding overflowed when the minor version hit two digits), producing a 21-byte peer_id that strict trackers reject. The prefix is now 8 bytes again, with a guard so it can never regress. Anyone on v3.11.0-v3.13.8 should update.

## v3.13.8 — 2026-07-30

### Changed
- Incognito now also masks save paths (Categories tab and torrent detail) with a fake path, so real folders/usernames don't leak in screenshots. Form fields keep the real path for editing.

## v3.13.7 — 2026-07-30

### Changed
- Incognito now also masks peer IPs in the torrent detail peers tables and the race progress graph legend.

## v3.13.6 — 2026-07-30

### Changed
- In incognito, the exit IP (header + agents) is now shown as an obviously-redacted mask instead of a realistic fake IP, so it cannot be mistaken for a real address. Peer IPs stay distinct placeholders.

## v3.13.5 — 2026-07-30

### Changed
- Incognito now also masks category names in the Categories tab, the category filter chips and category dropdowns (display only; editing/filtering still use the real names).

## v3.13.4 — 2026-07-30

### Fixed
- Removed the border box around the Incognito header icon (now a plain white icon).

## v3.13.3 — 2026-07-30

### Fixed
- Incognito header icon is now white so it is visible on the dark header.

## v3.13.2 — 2026-07-30

### Fixed
- The index page is served with `Cache-Control: no-cache` so UI updates show up without a manual hard-refresh. Made the Incognito header button clearly visible (bordered icon).

## v3.13.1 — 2026-07-30

### Changed
- Moved the Incognito toggle out of the tab bar into a small icon button in the header (next to the health dot), so it no longer looks like a navigation tab.

## v3.13.0 — 2026-07-30

### Changed
- Saving settings no longer always demands a full restart. Changes are now tiered: the peer **listen port** is applied **live** (no restart at all); engine knobs and daemon/auth settings show an accurate "restart" prompt instead of a blanket one. (Live engine-only restart for engine knobs is coming next.)

## v3.12.0 — 2026-07-30

### Added
- **Incognito mode** — a toggle next to "Add Torrent" that anonymizes the UI for screenshots and screen-sharing: torrent names become Linux ISOs, categories become distro names, and every IP (peers, tunnels, exit IP, agents) is replaced with a reserved documentation IP. Display-only and deterministic (stable labels); your real data, filters and actions are untouched. Remembered in the browser.

## v3.11.3 — 2026-07-30

### Changed
- Reworked which settings are shown by default vs behind "Show advanced" in the Configuration tab, aligned with qBittorrent's everyday options: per-engine listen port, bind interface, connection limits, upload rate and queueing (active downloads/seeds/torrents) plus WebUI/auth are now front-and-center; proxy/SOCKS, PROXY-v2, choking internals, timeouts and tuning knobs move to advanced. Also dropped stale references to removed settings.

## v3.11.2 — 2026-07-30

### Added
- The `bind_interface` setting in the Configuration tab is now a **dropdown of detected interfaces** (name — IP), not a free-text field.

### Fixed
- Existing installs now automatically gain newly-added config keys (currently `bind_interface`/`listen_interfaces`) on the next start — they are appended to `default.toml` additively (existing lines untouched) so the options appear in the Configuration editor without a manual edit.

## v3.11.1 — 2026-07-30

### Fixed
- `bind_interface` and `listen_interfaces` now ship (empty) in the default `[race]`/`[hoard]` config, so they show up as editable fields in the Configuration tab instead of being invisible until hand-added.

## v3.11.0 — 2026-07-30

### Added
- **Exit IP in the header** — the daemon's public egress IP is shown top-right next to the health dot, so you can confirm at a glance that traffic leaves through your VPN.
- **Agents show their exit IP and interfaces** — the Agents tab has an Exit IP column (each agent reports its own egress, i.e. its own tunnel), and hovering it lists that agent's network interfaces. Backed by a new node-level `node_info` agent call.

## v3.10.0 — 2026-07-30

### Added
- **Interface binding made easy**: the Configuration tab now lists the host's network interfaces (name + IP), and a new `bind_interface` setting under `[race]`/`[hoard]` pins an engine to an interface by **name** (e.g. `wg0`). The name is resolved to its current IP at engine start, so it keeps working across VPN reconnects where the tunnel IP rotates. Explicit `listen_interfaces` (IP-based) still wins when set.

## v3.9.1 — 2026-07-30

### Fixed
- The **Configuration** tab no longer returns a 500 when the config file lives outside `data_dir` (e.g. the bare-metal install: config in `/etc/hydra`, data in `/var/lib/hydra`). The settings editor now reads and writes the actual `--config` file the daemon loaded instead of assuming `<data_dir>/default.toml`.

## v3.9.0 — 2026-07-30

### Changed
- **qBittorrent import is now pipelined** — a small pool of fetchers pulls `.torrent` files from qBittorrent while a larger pool adds them to the engine concurrently, instead of one torrent at a time. Large libraries import several times faster; the fetch concurrency is kept low so qBittorrent's WebUI stays responsive.

### Fixed
- The import now carries over the **all-time upload AND download** totals into Hydra's baseline, so the overview ratio/totals reflect your migrated history (previously only a cosmetic line; download was not read at all).
- Imported torrents keep their **original add date** from qBittorrent instead of showing the moment of import.

## v3.8.0 — 2026-07-30

### Added
- **Bare-metal install**: tagged releases now ship a self-contained Linux tarball (`hydra-vX.Y.Z-linux-{amd64,arm64}.tar.gz`) with the `hydra` and `hydra-engine` binaries, a sample config, a systemd unit, and an `install.sh`. `sudo ./install.sh` drops everything under `/opt/hydra` + `/etc/hydra` + `/var/lib/hydra`, creates a `hydra` user, and enables the service (starts on boot, restarts on failure). No Docker required.
- The engine binary path is now resolved via `HYDRANOS_ENGINE_BIN`, then next to the `hydra` binary, then the Docker default — so the two binaries can live anywhere together.

### Changed
- Web UI assets (templates + static + changelog) are now **embedded in the binary**. Hydra no longer depends on a `web/` directory next to its working directory, and the changelog is served from `/changelog.md`.

## v3.7.0 — 2026-07-30

### Added
- **Agent listen-port hook** (`--listen-port-hook <port>`, opt-in): an `--agent-only` node can now serve a loopback-only (`127.0.0.1`) `POST /listen-port` endpoint so a gluetun sidecar sharing its network namespace can push the VPN's forwarded port via a plain `wget` — the piece that was missing to run the one-agent-per-engine-behind-its-own-VPN topology. Bound to loopback in hard code (never reachable off the shared netns or over the tunnel); honors `--agent-token` via the `X-API-Key` header when set.

## v3.6.3 — 2026-07-30

### Fixed
- A freshly-added torrent now shows its **category** immediately instead of appearing under "none" until the next stats refresh (the category was stored correctly but not projected into the live list on add / recheck-to-seeding).

## v3.6.2 — 2026-07-30

### Added
- Torrent **progress** now streams live in the list — no refresh needed.

### Fixed
- Changing a torrent's **category** updates the row immediately instead of only after a refresh.
- The qBittorrent import counts already-present torrents as **skipped** rather than failed.
- The update-availability check no longer polls every second (throttled on the client; the server already caches it).
- The Add form no longer breaks when no engine mode is active (falls back to race).

## v3.6.1 — 2026-07-30

### Added
- **Import** is now a sub-tab of the Config tab — re-run the qBittorrent import any time, not just at the one-time first-run prompt.

### Fixed
- The qBittorrent import wizard "Skip" button is now styled (was an unstyled white button).

## v3.6.0 — 2026-07-29

### Added
- **Choose visible columns** — right-click a table header (Race or Hoard) to show/hide columns; remembered per table.
- **Changelog tab** — this page, rendered in-app from the repository CHANGELOG.
- **Update badge** — a small badge appears next to the version when a newer release exists. Checked server-side against GitHub (cached 6h, no browser CORS); opt out with .

## v3.5.0 — 2026-07-29

### Added
- **Column visibility** — right-click a table header (Race or Hoard) to pick which columns to show. Remembered per table.
- **Display units** — choose size units (binary `MiB` vs decimal `MB`) and speed units (bytes `MB/s` vs bits `Mbps`) in the Config tab; applied to every size/speed readout.
- **Change category without moving files** — right-clicking a hoard torrent now offers both `Change category` (re-tag only) and `Change category + move files`.

### Fixed
- The **Agents** tab now loads its data when you open it, not only when arriving via the `#agents` URL.

## v3.4.0 — 2026-07-29

### Added
- **Reworked Add form** — the category is the primary field and drives the mode + save path; mode/save-path move under an Advanced section. Clear confirmation on add.
- **Persistent table sort** — the column and direction you sort by are remembered across reloads, per table.
- **Config sub-tabs** — the settings menu is split into per-domain tabs instead of one long scroll.

### Fixed
- **No more re-downloading already-complete data** on a re-add: a recheck is no longer interrupted by the download slot manager (it used to pull 100–200 MB before finishing).
- **Torrent name shows immediately** in the list after adding — it previously appeared as the info-hash until a refresh (or two).
- **Category routing** — picking a category now routes to its engine role, instead of falling back to `race`.
- Fixed the category auto-fill in the Add form.

## v3.3.0 — 2026-07-29

### Added
- **Recheck** — adding a torrent whose data is already on disk now hash-checks it and seeds the valid pieces instead of blindly re-downloading over them. Missing/corrupt pieces are fetched; a complete torrent goes straight to seeding.
  - Available as the qBittorrent `POST /api/v2/torrents/recheck` and the native `POST /api/hoard/torrents/<hash>/verify` (hoard engine only).
  - `skip_checking=true` stays the trust-fast path for cross-seed / hardlinked data.
