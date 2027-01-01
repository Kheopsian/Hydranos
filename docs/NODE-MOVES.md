# Moving a torrent between nodes

Status: built. "Today" means before it, as of 4.15.1. The code is
in `hydra/transfer.rs` (both ends), `hydra/transferjob.rs` (the side that runs
it) and `torrent/handover.rs` (the engine).

**Words.** A *node* is one Hydranos instance. An *engine* is one BitTorrent
client inside a node (`hoard`, `race`, `vpn1`). A *copy* is a torrent in one
engine. A is the node a torrent leaves, B the node that receives it.

## Goal

After a move, the torrent on B is the same torrent: same history, same dates,
same settings, same progress. For a private torrent, its trackers see by default a
client that stopped in one place and started in another, and no extra download.

The model already exists. A move between two engines of one node hands over the
engine's own record (`ResumeData`, through `export_state` and
`import_state_bytes`), and the torrent goes on as after a restart. This proposal
does the same between two nodes, and adds the transfer of the files.

## What a move does today

1. A sends the .torrent to B, and nothing else.
2. B joins the swarm as a new downloader, with A given to it as a peer.
3. B announces to the trackers and downloads from A, and from any other peer.
4. A polls B until it holds 100 % and proves it on a few random pieces.
5. A removes the torrent from every engine, with its files.

### What this costs

| Problem | Cause |
|---|---|
| The account ratio on a private tracker moves towards 1 | The transfer is swarm traffic: A reports it as uploaded, B as downloaded |
| It can be worse than that | Pieces B takes from other peers are download only |
| One more completed download ("snatch") is reported | B sends `completed` when it finishes |
| The torrent's own ratio, dates and seeding time restart | Only the .torrent travels |
| Tags, limits, priorities and file names are lost | The same |
| The wrong copy can be sent, and all are deleted | The request names a hash, not an engine |
| A large torrent can never finish moving | The wait ends 6 hours after the request, whatever the progress |

Example: 300 GB up and 100 GB down on a tracker, ratio 3. Moving those 100 GB
can make it 400 / 200, ratio 2. The gap between the two stays 200 GB. A tracker
with freeleech, or with rules of its own, may count otherwise.

## Two ways to move

| | **Direct** | **Fast** |
|---|---|---|
| Default for | Private torrents | Public torrents |
| Where the data comes from | The other node only | The swarm, the other node included |
| How | File copy between the nodes, outside BitTorrent | BitTorrent, as today |
| Counted as downloaded by the tracker | Nothing | Up to the full size |
| `completed` sent | No | Yes |
| B announces | Once it holds everything A had | From the start |
| Speed | Limited by the link between the nodes | Can be quicker when A uploads slowly and the swarm has good seeds |
| History, dates, settings | Kept | Kept |

"BitTorrent, but only from the other node" is not offered: it is still a
download that B reports, so it costs ratio and brings no speed.

**Setting:** `Move between nodes: automatic / direct / fast`, automatic by
default. Automatic reads the private flag of each .torrent: direct when it is
set, fast when it is not. A selection can hold both kinds, and each torrent
follows its own. The move dialog can change the mode for one move. Choosing fast
warns that, for a private torrent, the tracker may count up to its full size.

Fast needs no piece transfer, but the rest is the same: only the selected copy
moves, and the record is sent at the end. B adds A's history to what it moved
itself, so its figure includes the new download. That part is real traffic and
is not hidden.

The next sections describe the direct move.

## Direct move

### Principle: copy files, do not download them

Node to node, the bytes go over the nodes' own HTTP API, not through the swarm.
B is not a peer while it receives: it does not announce, connect to peers or use
DHT.

Nothing is hidden from the tracker. No peer uploaded or downloaded anything: it
is the same as copying the files to another disk by hand and adding the torrent
there.

Hiding the traffic of a real BitTorrent transfer is rejected. It would mean
reporting figures that are not what the client did.

A pushes, because A has B's address and key and B may not be able to reach A.
For a fetch, the node that asks pulls, for the same reason. Every piece is
checked against the hash in the .torrent before B keeps it. 3.x relayed pieces
through a third node; here they go straight from one to the other.

### Steps

| # | Step | If it fails |
|---|---|---|
| 1 | **Prepare.** B checks: version, engine, category, free space, torrent not already there. It reserves the folder and returns a transfer id | Nothing changed |
| 2 | **Copy.** A sends the pieces it holds. A keeps seeding | Resumes from the pieces B already has |
| 3 | **Freeze.** A stops its copy, sends `stopped` to the trackers, and takes the final record | A starts again |
| 4 | **Commit.** A sends the record. B stores it and adopts the torrent in one step | See below |
| 5 | **Start.** B announces `started` with 0 / 0 for this session | The torrent is on B, its tracker error shows there |
| 6 | **Clean up.** A removes the copy that moved | Tried again, B already has everything |

A freezes before B starts, so the torrent is never announced from two places.
The gap in seeding is a few seconds, not the length of the copy.

**Unknown commit.** If the answer to step 4 is lost, A does not know whether B
took it. A stays stopped and asks B for the state of the transfer id until B
answers. It neither starts again nor deletes by guessing. Commit can be sent
twice with the same id and gives the same answer.

**Restart.** Both sides store the transfer as a job, so it goes on after a
restart.

**Deadline.** It counts from the last progress, not from the start. The same
change is needed in the fast move, where the limit is 6 hours in total today
(`HANDOFF_WAIT_SECS`).

**What B received is never the last copy to go.** When a move fails or is
cancelled, A says which pieces its disk still has, and B deletes what it
received only if all of it is among them. If A's copy was removed, lost its
files or cannot be read, or A does not answer, B keeps what arrived: stopped,
and free to be started or removed. The same when nobody sends anything for a
day; the move goes on from there if A comes back.

**The disk decides, not the memory.** Before B takes over, it checks that the
files it received are there with their length, and reads a few pieces back, as
many as the proof of a fast move. If not, the move fails and A goes on. B also
checks the files when A asks later whether it took over.

**A folder both nodes use.** On a NAS there is one set of files, not two. When B
found files of the torrent already there, A removes its torrent and keeps the
files. In a fast move, that is when B reports that it downloaded less than the
size of the torrent. Files that were only an old copy on B stay on A too: to be
deleted by hand, which is better than deleting the only ones.

**Torrent removed meanwhile.** Removed on B while it arrives, the move fails and
A goes on. Removed on A once B was told to commit, B gets the last record A kept
and takes over. A torrent added again is a new copy: the old move never
touches it.

**Cancel.** Possible until the commit, as above. After it, only
B can say where the torrent is, so a cancel is refused; `?force=1` is for a B that
will never answer again, and starts A's copy.

**B away.** A stops only for the last pieces and the commit. When B cannot be
reached before the commit was sent, A starts again and the copy resumes later.

### Network path and VPN

The copy takes the route the nodes already use to talk to each other. That is
not an engine's VPN: an engine ties its own BitTorrent connections to its
tunnel, and calls between nodes are made by the daemon, outside the engines.

It does not need that VPN to stay private. Peers and trackers see nothing of the
copy, and node calls are refused over plain `http://` unless the network is
WireGuard or one the user declared as trusted. An internet provider can see that
the two machines exchange data, not what it is.

Sending it through a commercial VPN would often be slower, and would not work
for a node that is only reachable on the local network. If the whole machine or
container is behind a VPN, or the node's address is a WireGuard one, the copy
goes through it without any setting.

### Incomplete torrents

The same steps. B receives the pieces A holds and the list of them, then goes on
downloading the rest from the swarm. What was already downloaded is not
downloaded again. Today it is.

## What travels

| Data | Today | Now |
|---|---|---|
| Tags, speed limits, share limits, file priorities, order, force download, renamed files, seed-only | No | Yes |
| Trackers as edited | Yes | Yes |
| Uploaded and downloaded totals, so the ratio | No | Yes |
| Seeding time | No | Yes |
| Date added, date completed | No | Yes |
| Date each tag was set (workflows read it) | No | Yes |
| Stopped state | No | Yes: B does not have to run to receive |
| Pieces held | No, downloaded again | Yes |
| A check still owed | No | No need: A waits for its own, and B checks every piece |
| Category | By name, B must have it | Same |

These stay on A, because they only mean something there:

- the folder: B uses its own category folder
- the workflow timers: they belong to A's workflows
- the identity of the disk, and the proof of what was checked on it
- the peer id: B draws a new one, so a late `stopped` from A cannot end B's
  session at a tracker
- hard links: files shared with another torrent on A become ordinary files on B

Anything a node cannot take is listed in `left_behind`. Nothing is lost
silently.

## Totals of each node

Two figures, and they must not be mixed:

- **The torrent's history** goes with it. On B it shows 300 up / 100 down,
  ratio 3.
- **The node's all-time totals** count what that node moved. They do not change
  with a move.

A already does its half: when a torrent is removed, its bytes are added to the
carry-over counters (`delete_absorb`). B shows *carry-over + sum of the loaded
torrents*, so adopting 300 GB of history would raise its total by 300 GB. At the
commit, B must therefore subtract the received history from its carry-over,
global and per tracker, in the same transaction that stores the torrent.

| | A all-time up | B all-time up | Torrent up |
|---|---|---|---|
| Before | 300 | 0 | 300 |
| After the move | 300 | 0 | 300 |
| B then uploads 50 | 300 | 50 | 350 |
| B deletes the torrent | 300 | 50 | |

The carry-over can go below zero. The sum cannot, but every reader of the
counters takes that. The baseline an operator types (`/api/stats/baseline`) is
stored less the history of the torrents received, and read back as typed.

## Several copies on A

Only the copy that was selected moves. Its settings are the ones sent, and it is
the only one removed. Its files are kept if another copy or torrent reads them,
as a normal removal does (`remove_one_torrent`). Nothing has to be merged.

- The handoff takes a source engine. The job stores it.
- A request that names none, with several copies on A, is refused with the list
  of engines. It works as now with one copy.
- Share limits and tag dates are stored per torrent. They are copied, and stay
  on A while a copy is left.

This changes what "move" means today: the torrent can still be on A afterwards,
in another engine.

## Duplicate instead of move

A duplicate uses the same file copy, so it costs no ratio either. It takes the
settings, but not the history: the original goes on, and two copies with the
same 300 GB would count it twice. B's copy starts at 0 / 0, with a new date.

Two nodes then seed for one account. Some private trackers limit that, and the
user has to know their rules.

## Older nodes

B says in its prepare answer whether it supports this. An older node has no such
route.

A direct move to it is refused, with the reason: "this node is too old to
receive it directly". The user can choose fast, which works as today, and
`left_behind` lists the history that could not go. Direct never turns into fast
by itself.

## API

On the receiving node, with its API key:

| Route | Purpose |
|---|---|
| `POST /api/transfers` | Prepare: .torrent, engine, category, bytes that will come, an id chosen by A |
| `GET /api/transfers/:id` | State and pieces held. Used to resume, and after an unknown commit |
| `PUT /api/transfers/:id/pieces/:index` | One piece, checked on arrival |
| `POST /api/transfers/:id/commit` | The final record. Safe to repeat |
| `POST /api/transfers/:id/history` | The record of a fast move, added to what B did |
| `DELETE /api/transfers/:id` | Cancel before the commit, saying which pieces A still has |

B remembers a transfer for 30 days after its end, so that A can still ask.
What the torrents brought is kept apart, for as long as they are here.

For a fetch, the asking node does steps 1, 2 and 4 on itself. The source node
needs routes to read a piece, freeze the copy, thaw it and release it
(`/api/transfer-source`). If the asking node vanishes for good while the source is
frozen, the source stays stopped until someone calls `thaw`: starting by itself
could leave both running.

A piece can be 128 MiB, so the number sent at once is bounded by memory, and the
body limit of the route has to allow one.

The record is a format of its own with a version, not `ResumeData` as it is:
that one holds paths and disk details, and B must not trust a path it is sent.
Counters must be positive, dates not in the future, and the pieces claimed must
be those B checked.

## Order of work

0. **Deadline from the last progress.** A small fix for today's move, on its own.
1. **Move only the selected copy.** Fixes the wrong settings and the deletion of
   the others. Works with the current transfer and older nodes.
2. **Receiving side:** the transfer routes, the record and the totals.
3. **Direct move and duplicate** through it, with restart, cancel and unknown
   commit. The fast move sends the record at its end.
4. **Fetch** through it. Today a fetch leaves the copy on the other node; that
   stays the default.
5. **Interface:** the setting and its warning, progress, the freeze, and the
   warning for an old node.

## Tests that decide it is done

With two real instances and a tracker that records what it receives:

- a direct move reports 0 uploaded and 0 downloaded for the copy, and no `completed`
- ratio, totals, seeding time and dates are the same before and after
- the all-time totals of both nodes do not change, nor after B deletes it
- a torrent that was stopped arrives stopped, and never announced
- an incomplete torrent does not download again what A held
- with two copies on A, the other keeps running with its settings and files
- a crash of A or B at each step ends with one working copy, never none
- a lost commit answer never leaves both nodes running
- a fast move reports what it really downloaded, and keeps A's history
- by default a private torrent goes direct and a public one fast, also in one
  selection
- a move that still progresses after 6 hours is not stopped
- a damaged piece is refused and sent again
- a torrent removed on either side, at any step, takes no other copy with it
- received files that are gone or damaged never make A delete its own
- two nodes over the same folder keep the files, direct, fast or fetched
- a source without its files never makes the other node delete what it received

## Not in scope

- I2P engines: still refused.
- Trackers' own rules. Minimum seeding time is counted by the tracker, and most
  but not all count it per account. Nothing here can guarantee it.

## Decided

1. A direct move sends the files over HTTP. It is what protects the ratio.
2. All-time totals stay with the node that moved the bytes.
3. A move takes only the selected copy.
