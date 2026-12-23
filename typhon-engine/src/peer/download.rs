//! Download logic for a peer connection.
//! Manages piece requesting, block assembly, and completion.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::info;

use crate::disk::DiskManager;
use crate::torrent::meta::{PeerStats, TorrentState, TorrentStatus};
use crate::torrent::piece_bytes::{self, PieceBytes};
use crate::torrent::piece_picker::{self, Block, Owner};

const BLOCK_SIZE: u32 = 16384;
/// How many pieces in a row may fail to reach the disk before the torrent
/// stops asking for more.
///
/// Three and not one: a seedbox that drains under pressure can refuse a write
/// and accept the next. Three and not thirty: each retry is a whole piece
/// fetched from the swarm again, so guessing high is paid in other people's
/// upload.
const DISK_FAILURES_BEFORE_ERROR: u32 = 3;
/// Pieces sent entirely by one peer that failed their hash before that peer is
/// cut off. One can be bad luck -- a flipped bit on its disk -- a second is not.
const BAD_PIECES_BEFORE_CUT: u32 = 2;
/// The same for a piece that had already failed with several senders. It goes
/// on parole: one peer fetches it alone, and the shared failure was the first
/// chance, so a failure by that peer alone is proof and the bad luck of a
/// flipped bit is already allowed for. One strike.
const PAROLE_BAD_PIECES_BEFORE_CUT: u32 = 1;
/// Requests kept waiting at any peer, however slow: half a MiB of blocks.
const MAX_PIPELINE: usize = 32;
/// Requests kept waiting at a peer that delivers fast enough to need them (see
/// `Window`): 32 MiB of blocks, about 650 MB/s from a peer 50 ms away. Other
/// clients say they take as many. Pieces under 1 MiB reach
/// `MAX_STARTED_PIECES` first.
const MAX_WINDOW: usize = 2000;
/// The same on an engine whose download memory budget is under
/// `WIDE_WINDOW_BUDGET`: 8 MiB of blocks, about 160 MB/s at 50 ms.
const MAX_WINDOW_LOW_MEMORY: usize = 500;
const WIDE_WINDOW_BUDGET: u64 = 2 << 30;
/// How often `Window` looks at what the peer delivered.
const WINDOW_EVERY: Duration = Duration::from_millis(500);

/// How many requests may wait at this peer.
///
/// A peer sends at most what it was asked for: with 32 blocks asked at a time,
/// one 50 ms away could never deliver more than 10 MB/s, whatever its line. So
/// a peer is owed as many requests as it delivered blocks in a second: more
/// than a round trip's worth, hence growing, until its line or `cap` is the
/// limit. One that slows down falls back to the floor with its next block.
///
/// `MAX_PIPELINE` until the peer says how many it takes (BEP 10 `reqq`): past
/// that figure clients drop requests, and a dropped one is waited for. A peer
/// that never says stays there: were one asked for 250 to keep only 64, every
/// piece it dropped blocks of would wait out `PIECE_STALL_TIMEOUT`.
struct Window {
    size: usize,
    cap: usize,
    since: Option<Instant>,
    blocks: u32,
    /// No rate measured yet: every block delivered earns one more, so the
    /// window doubles each round trip. Held at the floor until the first
    /// measure, a download spent its first half second at the floor's rate.
    opening: bool,
    /// Blocks a second over the last few measures. One alone says little: a
    /// peer whose line is shaped sends in bursts, and between two of them its
    /// half second holds next to nothing.
    rate: Option<f64>,
}

impl Window {
    fn new() -> Self {
        Self {
            size: MAX_PIPELINE,
            cap: MAX_PIPELINE,
            since: None,
            blocks: 0,
            opening: true,
            rate: None,
        }
    }

    /// The peer said how many requests it keeps.
    fn accepts(&mut self, reqq: u32) {
        self.cap = (reqq as usize).clamp(1, MAX_WINDOW);
        self.size = self.size.min(self.cap).max(MAX_PIPELINE.min(self.cap));
    }

    /// The peer delivered a block we did not have.
    fn delivered(&mut self, now: Instant) {
        let since = *self.since.get_or_insert(now);
        self.blocks += 1;
        let took = now.saturating_duration_since(since);
        if took < WINDOW_EVERY {
            if self.opening && self.size < self.cap {
                self.size += 1;
            }
            return;
        }
        self.opening = false;
        let a_second = f64::from(self.blocks) / took.as_secs_f64();
        self.rate = Some(self.rate.map_or(a_second, |r| r + (a_second - r) / 8.0));
        self.size = (a_second as usize).clamp(MAX_PIPELINE.min(self.cap), self.cap);
        self.since = Some(now);
        self.blocks = 0;
    }
}
/// How long a peer may hold a piece without sending a block of it before the
/// piece is given back, blocks and all.
///
/// The idle timeout cannot do this job: any message keeps a session alive, so
/// a peer that chokes us, or simply stops answering, while it goes on sending
/// Haves kept its pieces for the life of the connection -- the accumulation
/// measured in production (+192 MB in 22 minutes, nothing else moving).
///
/// 120 s, not less: a piece's first block can wait behind a full pipeline of
/// the previous one (32 blocks, 512 KiB), so a peer delivering 4.3 KiB/s still
/// gets each piece's first block in time. A `Window` opened wide by a peer that
/// then drops under 273 KiB/s (2000 blocks in 120 s) loses it the pieces at the
/// end of its queue: others may take them, or this peer again once caught up.
/// Not more: it is well inside the 300 s idle timeout, so it bites before a
/// silent peer would be dropped anyway, and it bounds what a stalled torrent
/// can hold to two minutes of whatever its peers sent.
pub const PIECE_STALL_TIMEOUT: Duration = Duration::from_secs(120);

/// How long a piece taken back from a session for a stall is not given to it
/// again: long enough for every other session to have asked first (they look
/// at least once per choke tick, 10 s), short enough to cost little where this
/// peer is the only one with the piece.
const STALL_COOLDOWN: Duration = Duration::from_secs(30);
/// In the endgame a piece can open to one more peer with the clock alone, when
/// those fetching it crawl: how often "nothing to ask" is looked at again then.
const ENDGAME_RECHECK: Duration = Duration::from_secs(10);

/// Most pieces one session may hold started at once, however wide its `Window`:
/// a full one needs pieces of 1 MiB or more. A peer that answers requests with
/// blocks that are refused (a slot freed without the piece advancing) stops
/// here instead of reserving a whole torrent.
const MAX_STARTED_PIECES: usize = 32;

/// Blocks a second from which a peer is read in bulk (`is_fast_source`).
const BULK_WINDOW: usize = 128;
/// Share of the engine's download memory budget one session may reserve: a
/// quarter, so that other peers and torrents keep making progress while this
/// one holds its pieces. One piece is always allowed, however large.
const SESSION_BUDGET_SHARE: u64 = 4;
/// Pieces of one session being verified and written at once. Past it the
/// session waits for one to land before it reads on, so a peer faster than the
/// disk is slowed down instead of filling the memory.
pub const MAX_LANDING: usize = 8;

/// A piece this peer is fetching.
struct Started {
    /// When the piece was started or last advanced by this peer.
    since: Instant,
    /// Blocks of it this peer has delivered.
    got: u32,
}

pub struct DownloadState {
    torrent: Arc<TorrentState>,
    disk: Arc<DiskManager>,
    peer_bitfield: Vec<u8>,
    /// The peer has said what it holds up front (Bitfield, Have All or Have
    /// None); a later one of the three is ignored.
    announced: bool,
    pub am_interested: bool,
    pub peer_choking: bool,
    /// This session's identity on the shared picker. Releases are by owner, so
    /// letting go of a piece never takes it away from another peer racing for
    /// it in endgame, or from whoever reserved it again since.
    owner: Owner,
    /// Requests on the wire, not yet answered. A choke voids them (BEP 3), so
    /// they are kept rather than counted: after the unchoke they are the first
    /// ones owed. Merely counting them lost them -- the piece then waited
    /// forever for blocks nobody would ask for again, and its reservation
    /// stayed for the life of the connection.
    inflight: VecDeque<(u32, u32, u32)>,
    /// FIFO of blocks already picked from the picker (via start_piece) but not
    /// yet emitted on the wire. Emptied by get_requests as pipeline budget
    /// allows. Required because start_piece returns ALL blocks of a piece at
    /// once (typically ~128 for 2MB pieces) but `window` caps how many we
    /// can have in flight. Previously the remainder was silently discarded —
    /// pieces never completed on large torrents (only tiny ones with <16
    /// blocks fit in one pipeline).
    pending_block_queue: VecDeque<(u32, u32, u32)>,
    /// How many requests `inflight` may hold.
    window: Window,
    /// The `Window` rate the picker was last told.
    told_rate: Option<u32>,
    /// The last piece started was already being fetched by another peer
    /// (endgame): every block asked ahead may come twice, so no more than
    /// `MAX_PIPELINE` are.
    shared: bool,
    /// Pieces this peer has reserved on the shared picker. Each is given back
    /// when the peer chokes us before sending any of it, rejects a request for
    /// it, sends none of it for `PIECE_STALL_TIMEOUT`, or disconnects -- a
    /// reservation nobody fills is a piece nobody else may fetch, and the
    /// blocks it already holds are memory nothing else will free.
    started: HashMap<u32, Started>,
    /// The last refill stopped on the engine's download budget: wake on the
    /// next write that frees some (see `PieceMem`).
    held_back: bool,
    /// Pieces this peer alone sent that failed their hash.
    bad_pieces: u32,
    /// Too many of them: asked for nothing more, and nothing it sends is
    /// kept. The session ends the connection (see `cut_off`).
    cut_off: bool,
    /// Where this peer connects from; told to the picker with its first block.
    addr: Option<std::net::IpAddr>,
    addr_told: bool,
    /// The peer has said it holds at least one piece.
    peer_has_any: bool,
    /// The picker's `epoch` when the last pick had nothing to ask this peer:
    /// the picker is walked again only once it has changed (or the peer has
    /// announced something), however many messages arrive meanwhile. The walk
    /// is O(pieces) under the torrent's picker mutex, and a peer sets how
    /// often it is asked by how often it sends a message.
    empty_pick_epoch: Option<u64>,
    /// When that was.
    empty_pick_at: Instant,
    /// Pieces taken back from this session for a stall, and until when each is
    /// left to the others.
    cooling: Vec<(u32, Instant)>,
    /// The picker's `epoch` when a piece found for this peer could not be
    /// started for want of memory, and that piece's size: not looked for again
    /// until the epoch has moved or a piece of that size may be started.
    refused_pick: Option<(u64, u32)>,
    /// How many pieces we held, and when, at the last look at whether this
    /// peer still has one we lack (see `nothing_left_to_want`).
    interest_checked: Option<(u32, Instant)>,
    /// Losses this peer has told us of that we took (see `on_dont_have`).
    dont_haves: u32,
    /// Bytes of this session's pieces being written: still its share of the
    /// engine's download memory.
    landing: u64,
}

/// How a piece handed over by `DownloadState::receive` ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Landed {
    pub index: u32,
    len: u64,
    end: LandedEnd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LandedEnd {
    /// Verified and written: ours.
    Owned,
    /// Every block of it came from this session's peer and it failed its hash.
    /// `strikes` counts the address, over its connections; `limit` is how many
    /// it is allowed.
    Charged { strikes: Option<u32>, limit: u32 },
    /// Neither: missing again, and nobody's fault here.
    Missing,
}

impl DownloadState {
    pub fn new(torrent: Arc<TorrentState>, disk: Arc<DiskManager>) -> Self {
        Self {
            torrent,
            disk,
            peer_bitfield: Vec::new(),
            announced: false,
            am_interested: false,
            interest_checked: None,
            dont_haves: 0,
            landing: 0,
            peer_choking: true,
            owner: piece_picker::new_owner(),
            inflight: VecDeque::new(),
            pending_block_queue: VecDeque::new(),
            window: Window::new(),
            shared: false,
            told_rate: None,
            started: HashMap::new(),
            held_back: false,
            bad_pieces: 0,
            cut_off: false,
            addr: None,
            addr_told: false,
            peer_has_any: false,
            empty_pick_epoch: None,
            empty_pick_at: Instant::now(),
            cooling: Vec::new(),
            refused_pick: None,
        }
    }

    /// The address this peer connects from, so a verdict on it can ban it.
    pub fn set_addr(&mut self, ip: std::net::IpAddr) {
        self.addr = Some(ip);
        self.addr_told = false;
    }

    /// Hang up if a good copy of a piece showed this peer sent a bad block.
    fn cut_if_convicted(&mut self) {
        if self.cut_off {
            return;
        }
        let Some(picker) = self.torrent.picker.get() else {
            return;
        };
        if picker.lock().unwrap().is_convicted(self.owner) {
            tracing::warn!(
                "[download] {}: cutting off a peer that sent a block a good copy proved bad",
                &crate::torrent::hex_encode(&self.torrent.info_hash)[..8]
            );
            self.cut_off = true;
            self.on_disconnect();
        }
    }

    /// This peer sent too many pieces that failed their hash: the session
    /// should hang up, and the address should not be let back in.
    pub fn cut_off(&self) -> bool {
        self.cut_off
    }

    /// The engine's totals, when the last refill was held back by its budget.
    pub fn held_back_by(&self) -> Option<Arc<piece_picker::PieceMem>> {
        if !self.held_back {
            return None;
        }
        self.torrent.picker.get()?.lock().unwrap().mem().cloned()
    }

    pub fn is_downloading(&self) -> bool {
        self.torrent.picker.get().is_some()
            && !self.torrent.is_seed_only()
            && self.torrent.status.load(Ordering::Relaxed) == TorrentStatus::Downloading as u8
    }

    /// Process incoming Bitfield from peer. Returns whether it was taken.
    ///
    /// Only the first of Bitfield / Have All / Have None per connection counts
    /// (BEP 3, BEP 6): a repeat is ignored rather than the peer cut, since
    /// cutting risks a real client for no gain and ignoring costs nothing.
    ///
    /// A bitfield is `ceil(num_pieces / 8)` bytes (BEP 3). One of any other
    /// length is not a statement about this torrent: it is ignored, without
    /// cutting the peer, and not kept (a peer could otherwise park 256 KiB per
    /// connection). An empty one is what some clients send for "nothing yet";
    /// it changes nothing. The padding bits of the last byte are cleared rather
    /// than refused: they name no piece, and clients that leave them set are
    /// real. With the piece count unknown (0) the bitfield is taken as sent.
    pub fn on_bitfield(&mut self, data: &[u8]) -> bool {
        let num_pieces = self.torrent.meta.num_pieces() as usize;
        if num_pieces > 0 && !data.is_empty() && data.len() != num_pieces.div_ceil(8) {
            return false;
        }
        if data.is_empty() || self.announced {
            return false;
        }
        self.announced = true;
        let mut bf = data.to_vec();
        let trailing = num_pieces % 8;
        if trailing > 0 && num_pieces > 0 {
            if let Some(last) = bf.last_mut() {
                *last &= 0xFF << (8 - trailing);
            }
        }
        self.replace_bitfield(bf);
        true
    }

    /// The peer's view replaces what it said before, in the picker as here:
    /// counting a second Bitfield on top of the first left availability up by
    /// one for good, since the disconnect only takes back the last one.
    fn replace_bitfield(&mut self, bitfield: Vec<u8>) {
        if let Some(picker) = self.torrent.picker.get() {
            let mut p = picker.lock().unwrap();
            if !self.peer_bitfield.is_empty() {
                p.remove_bitfield(&self.peer_bitfield);
            }
            p.add_bitfield(&bitfield);
        }
        self.peer_has_any = bitfield.iter().any(|&b| b != 0);
        self.empty_pick_epoch = None;
        self.peer_bitfield = bitfield;
    }

    /// Process incoming HaveNone from peer. Returns whether it was taken.
    pub fn on_have_none(&mut self) -> bool {
        if self.announced {
            return false;
        }
        self.announced = true;
        true
    }

    /// Process incoming HaveAll from peer. Returns whether it was taken.
    pub fn on_have_all(&mut self) -> bool {
        if self.announced {
            return false;
        }
        self.announced = true;
        let num_pieces = self.torrent.meta.num_pieces() as usize;
        let byte_len = num_pieces.div_ceil(8);
        let mut all = vec![0xFF; byte_len];
        // Fix trailing bits
        let trailing = num_pieces % 8;
        if trailing > 0 {
            all[byte_len - 1] = 0xFF << (8 - trailing);
        }
        self.replace_bitfield(all);
        true
    }

    /// Process incoming Have from peer. Returns true iff the piece bit was
    /// NEWLY set. The caller gates num_pieces_have on this so a duplicate /
    /// redundant Have (peer re-announcing a piece already in its bitfield)
    /// can no longer inflate progress past 100% (the 200%-in-peerlist bug).
    pub fn on_have(&mut self, piece: u32) -> bool {
        // Ignore Have for an out-of-range piece index (buggy/malicious peer).
        if (piece as usize) >= self.torrent.meta.num_pieces() as usize {
            return false;
        }
        let byte_idx = piece as usize / 8;
        let bit_idx = 7 - (piece % 8);
        if byte_idx >= self.peer_bitfield.len() {
            self.peer_bitfield.resize(byte_idx + 1, 0);
        }
        let mask = 1u8 << bit_idx;
        if self.peer_bitfield[byte_idx] & mask != 0 {
            return false; // already known -> do not double-count
        }
        self.peer_bitfield[byte_idx] |= mask;
        self.peer_has_any = true;
        self.empty_pick_epoch = None;
        if let Some(picker) = self.torrent.picker.get() {
            picker.lock().unwrap().add_have(piece);
        }
        true
    }

    /// BEP 54: the peer lost a piece it had announced. It is asked for no more
    /// of it, and what was asked goes back to the picker for somebody else.
    /// Returns true iff we counted the piece as the peer's.
    ///
    /// One session gets as many of these as the torrent has pieces, and the
    /// rest are ignored. Each lets the piece be announced again, and a new Have
    /// makes `get_requests` walk the pieces under the picker mutex: without the
    /// cap a peer repeats the pair for as long as it likes. A piece whose loss
    /// is ignored is still asked for, and refused, as from a peer without
    /// BEP 54.
    pub fn on_dont_have(&mut self, piece: u32) -> bool {
        if !piece_picker::peer_has_piece(&self.peer_bitfield, piece)
            || self.dont_haves >= self.torrent.meta.num_pieces()
        {
            return false;
        }
        self.dont_haves += 1;
        self.peer_bitfield[piece as usize / 8] &= !(1u8 << (7 - (piece % 8)));
        // It may have held nothing else we lack: look again, though no sooner
        // than the walk is allowed (`nothing_left_to_want`).
        if let Some((seen, _)) = self.interest_checked.as_mut() {
            *seen = u32::MAX;
        }
        if let Some(picker) = self.torrent.picker.get() {
            picker.lock().unwrap().remove_have(piece);
        }
        if self.started.contains_key(&piece) {
            self.unbook(|r| r.0 == piece);
            self.release(&[piece]);
        }
        true
    }

    /// Copy what this session knows about the peer's side of the conversation
    /// onto the stats the peer table reads: does it choke us, do we want its
    /// pieces, how many of our requests wait for an answer.
    ///
    /// Plain stores of three values this session already holds: nothing is
    /// computed, and the table is read only when someone opens it.
    pub fn publish_to(&self, stats: &PeerStats) {
        stats
            .peer_choking
            .store(self.peer_choking, Ordering::Relaxed);
        stats
            .am_interested
            .store(self.am_interested, Ordering::Relaxed);
        stats
            .requests_in_flight
            .store(self.inflight.len() as u32, Ordering::Relaxed);
    }

    /// The peer's extension handshake said how many requests it keeps.
    pub fn on_reqq(&mut self, reqq: u32) {
        self.window.accepts(reqq);
    }

    /// The widest any window may be on this engine (no budget: no limit).
    fn widest_window(picker: &piece_picker::PiecePicker) -> usize {
        match picker.mem_budget() {
            Some(b) if b > 0 && b < WIDE_WINDOW_BUDGET => MAX_WINDOW_LOW_MEMORY,
            _ => MAX_WINDOW,
        }
    }

    /// How many requests may wait at this peer now.
    fn pipeline(&self) -> usize {
        if self.shared {
            self.window.size.min(MAX_PIPELINE)
        } else {
            self.window.size
        }
    }

    /// Blocks are due from a peer that delivers 2 MiB a second or more: worth a
    /// large read buffer (`BtCodec::set_bulk`). A line carries few peers at that
    /// rate; the others keep the small one.
    pub fn is_fast_source(&self) -> bool {
        !self.inflight.is_empty() && self.window.size >= BULK_WINDOW
    }

    pub fn on_unchoke(&mut self) {
        self.peer_choking = false;
    }

    /// The peer stops serving us.
    ///
    /// Every request on the wire is void (BEP 3): they go back to the front of
    /// the queue, to be asked again first after an unchoke. A fast-extension
    /// peer may still answer some, and the block is then simply not asked
    /// again. Pieces this peer has sent nothing of go back to the picker now,
    /// for any other peer to take: a choke can last for the rest of the
    /// connection. Pieces it has started delivering stay ours for
    /// `PIECE_STALL_TIMEOUT`, so an unchoke soon after loses nothing.
    pub fn on_choke(&mut self) {
        self.peer_choking = true;
        self.unbook(|_| true);
        while let Some(r) = self.inflight.pop_back() {
            self.pending_block_queue.push_front(r);
        }
        let untouched: Vec<u32> = self
            .started
            .iter()
            .filter(|(_, s)| s.got == 0)
            .map(|(&p, _)| p)
            .collect();
        self.release(&untouched);
    }

    /// BEP 6: the peer will not send this block. The piece goes back to the
    /// picker -- asking the same peer again could only be refused again.
    /// A Reject for a request no longer on the wire (the ones a choke already
    /// voided) changes nothing.
    pub fn on_reject(&mut self, index: u32, begin: u32, length: u32) {
        let Some(i) = self
            .inflight
            .iter()
            .position(|r| *r == (index, begin, length))
        else {
            return;
        };
        self.unbook(|r| r.0 == index);
        self.inflight.remove(i);
        self.release(&[index]);
    }

    /// The requests on the wire that `gone` names will not be answered: their
    /// bytes, booked when they were sent, go back to the download caps. To be
    /// called before they leave `inflight`.
    fn unbook(&self, gone: impl Fn(&(u32, u32, u32)) -> bool) {
        let bytes: u64 = self
            .inflight
            .iter()
            .filter(|&r| gone(r))
            .map(|r| r.2 as u64)
            .sum();
        self.torrent
            .rate_chain(crate::torrent::ratelimit::Dir::Down)
            .give_back(bytes);
    }

    /// Is this peer holding any piece? Lets the session skip the clock read
    /// for the stall check on the many connections that fetch nothing.
    pub fn has_started(&self) -> bool {
        !self.started.is_empty()
    }

    /// Give back every piece this peer has not advanced for
    /// `PIECE_STALL_TIMEOUT`, received blocks included. Returns the requests
    /// still on the wire for them, for the caller to Cancel; a block that
    /// arrives anyway finds no piece and is dropped.
    ///
    /// Runs whatever the torrent's state: a paused, errored or rechecking
    /// torrent requests nothing new, and this is what lets its pieces go.
    pub fn release_stalled(&mut self, now: Instant) -> Vec<(u32, u32, u32)> {
        let stalled: Vec<u32> = self
            .started
            .iter()
            .filter(|(_, s)| now.saturating_duration_since(s.since) >= PIECE_STALL_TIMEOUT)
            .map(|(&p, _)| p)
            .collect();
        if stalled.is_empty() {
            return Vec::new();
        }
        let cancels = self
            .inflight
            .iter()
            .filter(|r| stalled.contains(&r.0))
            .copied()
            .collect();
        self.unbook(|r| stalled.contains(&r.0));
        self.release(&stalled);
        let until = now + STALL_COOLDOWN;
        self.cooling.extend(stalled.into_iter().map(|p| (p, until)));
        cancels
    }

    /// Let go of these pieces: off our books, out of the queue and the
    /// pipeline, and released on the picker under our owner.
    fn release(&mut self, pieces: &[u32]) {
        if pieces.is_empty() {
            return;
        }
        for p in pieces {
            self.started.remove(p);
        }
        self.pending_block_queue.retain(|r| !pieces.contains(&r.0));
        self.inflight.retain(|r| !pieces.contains(&r.0));
        if let Some(picker) = self.torrent.picker.get() {
            // Reached from `Drop`: a poisoned picker must not panic again
            // while the session task unwinds.
            let mut pk = picker.lock().unwrap_or_else(|e| e.into_inner());
            for &p in pieces {
                pk.release(p, self.owner);
            }
        }
    }

    /// The piece is in, from whoever sent it (the torrent's Have broadcast).
    /// In the endgame several peers were asked for it: what this session still
    /// has on the wire for it is void now, and every byte it sent back would be
    /// a duplicate (a private tracker counts them). Drops the piece from the
    /// pipeline and the queue and returns the requests still on the wire, for
    /// the caller to Cancel (BEP 3). Nothing for a piece this session was never
    /// asked to fetch.
    pub fn on_piece_complete(&mut self, piece: u32) -> Vec<(u32, u32, u32)> {
        let cancels: Vec<(u32, u32, u32)> = self
            .inflight
            .iter()
            .filter(|r| r.0 == piece)
            .copied()
            .collect();
        if self.started.contains_key(&piece) || !cancels.is_empty() {
            self.release(&[piece]);
        } else {
            self.pending_block_queue.retain(|r| r.0 != piece);
        }
        cancels
    }

    /// Whether the interest we declared has to be withdrawn: we hold every
    /// piece this peer does.
    ///
    /// Not the negation of `should_be_interested`, which is also false while
    /// every piece the peer could give is being fetched from someone else.
    ///
    /// Looking is a walk over the pieces, so it is made only after we gained
    /// one, once a second at most; completing the torrent answers at once.
    pub fn nothing_left_to_want(&mut self, now: Instant) -> bool {
        if !self.am_interested {
            return false;
        }
        let Some(picker) = self.torrent.picker.get() else {
            return false;
        };
        let p = picker.lock().unwrap();
        let have = p.num_have();
        let total = self.torrent.meta.num_pieces();
        if !p.wants_any() {
            return true;
        }
        if let Some((seen, at)) = self.interest_checked {
            if seen == have || now.duration_since(at) < Duration::from_secs(1) {
                return false;
            }
        }
        self.interest_checked = Some((have, now));
        !(0..total).any(|i| {
            piece_picker::peer_has_piece(&self.peer_bitfield, i)
                && !p.has_piece(i)
                && p.is_wanted(i)
        })
    }

    /// Check if we should send Interested to this peer.
    ///
    /// Asked at every message while we are not interested, so it walks the
    /// pieces no more often than `get_requests` does.
    pub fn should_be_interested(&mut self) -> bool {
        if !self.is_downloading() {
            return false;
        }
        self.end_cooldowns();
        let Some(picker) = self.torrent.picker.get() else {
            return false;
        };
        let p = picker.lock().unwrap();
        if self.nothing_to_pick(&p) {
            return false;
        }
        let offered = without_cooling(&self.peer_bitfield, &self.cooling);
        let found = p.pick_piece_for(&offered, Some(self.owner)).is_some();
        if !found {
            self.empty_pick_epoch = Some(p.epoch());
            self.empty_pick_at = Instant::now();
        }
        found
    }

    /// Would `pick_piece_for` find nothing for this peer, as far as can be told
    /// without walking the pieces? So for a peer that has announced nothing,
    /// and while nothing that could change an empty answer has changed since.
    fn nothing_to_pick(&self, picker: &piece_picker::PiecePicker) -> bool {
        !self.peer_has_any
            || (self.empty_pick_epoch == Some(picker.epoch())
                // These two come free with the clock, which moves no epoch.
                && !picker.parole_takeover_for(
                    &without_cooling(&self.peer_bitfield, &self.cooling),
                    self.owner,
                )
                && (self.empty_pick_at.elapsed() < ENDGAME_RECHECK || picker.has_free_piece()))
    }

    /// Take back the pieces whose `STALL_COOLDOWN` is over.
    fn end_cooldowns(&mut self) {
        if self.cooling.is_empty() {
            return;
        }
        let (now, before) = (Instant::now(), self.cooling.len());
        self.cooling.retain(|(_, until)| *until > now);
        if self.cooling.len() != before {
            self.empty_pick_epoch = None;
        }
    }

    /// Would one more piece of `size` take this session past what it may hold?
    fn over_share(&self, picker: &piece_picker::PiecePicker, size: u32) -> bool {
        if self.started.is_empty() && self.landing == 0 {
            return false;
        }
        let started: u64 = self
            .started
            .keys()
            .map(|&p| self.torrent.meta.piece_size(p) as u64)
            .sum();
        let held = started + self.landing;
        self.started.len() >= MAX_STARTED_PIECES
            || picker
                .mem_budget()
                .is_some_and(|b| b > 0 && held + size as u64 > b / SESSION_BUDGET_SHARE)
    }

    /// Generate Request messages to send. Returns vec of (piece, offset, length).
    ///
    /// Drains `pending_block_queue` first (blocks already picked but not yet
    /// on the wire), then picks a new piece when the queue runs dry. A piece's
    /// blocks all go into the queue in order, so we always finish requesting
    /// one piece before starting another. This matters for torrents where
    /// num_blocks_per_piece > the pipeline (typical: 128 blocks for 2MB
    /// piece) — otherwise only the first 16 blocks were ever requested and
    /// pieces never completed.
    pub fn get_requests(&mut self) -> Vec<(u32, u32, u32)> {
        if self.cut_off {
            return Vec::new();
        }
        self.cut_if_convicted();
        if self.cut_off {
            return Vec::new();
        }
        self.get_requests_gated(|_| true)
    }

    /// `get_requests`, asking `admit` before each block goes into the batch.
    ///
    /// This is where a download cap bites: the first block `admit` refuses
    /// goes back to the FRONT of the queue -- it is the next one owed, and its
    /// piece must still be finished before another is started -- and the batch
    /// stops there. The pipeline is then refilled when the cap allows, instead
    /// of being sized by a number the cap knows nothing about.
    pub fn get_requests_gated(
        &mut self,
        mut admit: impl FnMut(u32) -> bool,
    ) -> Vec<(u32, u32, u32)> {
        self.held_back = false;
        // A paused torrent asks for nothing. This is the single choke point
        // for the download side: `stop_torrent` sets the flag and untracks the
        // DHT, but it does not tear down sessions that are already connected,
        // and nothing else on this path consulted the flag -- so a paused
        // torrent kept requesting blocks from every peer it already had and
        // went on downloading at full speed while the interface said stopped.
        // Blocks already in flight still arrive; the pipeline is bounded, so
        // that is a handful of them and then silence.
        //
        // A removed torrent neither: its blocks are dropped on arrival, so
        // every piece started for it was a reservation that could never
        // complete, and the next one was started as soon as the pipeline
        // drained.
        if self.torrent.is_paused.load(Ordering::Relaxed)
            || self.torrent.is_removed.load(Ordering::Relaxed)
        {
            return Vec::new();
        }
        if !self.is_downloading() || self.peer_choking {
            return Vec::new();
        }

        self.end_cooldowns();
        let picker = match self.torrent.picker.get() {
            Some(p) => p,
            None => return Vec::new(),
        };

        let mut requests = Vec::new();
        let mut picker = picker.lock().unwrap();
        let now = Instant::now();
        let source = self.addr.and_then(crate::peer::memory_source);

        let rate = self.window.rate.map(|r| r as u32);
        if let Some(rate) = rate.filter(|_| self.told_rate != rate) {
            picker.set_rate(self.owner, rate);
            self.told_rate = Some(rate);
        }
        let widest = Self::widest_window(&picker);
        while self.inflight.len() < self.pipeline().min(widest) {
            // Drain queue first.
            if let Some(req) = self.pending_block_queue.pop_front() {
                // Not ours to ask for any more: the block came in meanwhile
                // (from another peer in endgame, or from this one after a
                // choke voided the request), or the piece left our hands.
                if !picker.wants_block(req.0, req.1, self.owner) {
                    continue;
                }
                if !admit(req.2) {
                    // Our own cap makes it wait: its rate says nothing of it.
                    picker.excuse_fetch(req.0, self.owner);
                    self.pending_block_queue.push_front(req);
                    break;
                }
                requests.push(req);
                self.inflight.push_back(req);
                continue;
            }
            // Queue empty — pick the next piece, unless it is known that
            // there is none, or none that could be started.
            if self.nothing_to_pick(&picker) {
                break;
            }
            if let Some((epoch, size)) = self.refused_pick {
                if epoch == picker.epoch() {
                    if self.over_share(&picker, size) {
                        break;
                    }
                    if !picker.may_start_from(size, source) {
                        self.held_back = true;
                        break;
                    }
                }
            }
            // In the endgame (no free piece left) the picker hands out pieces
            // already reserved by others: the same piece is meant to be asked
            // of several peers at once, never of the same peer twice. Passing
            // our identity makes it skip what we already hold, so we get
            // another piece, or nothing and the loop ends.
            let offered = without_cooling(&self.peer_bitfield, &self.cooling);
            let piece = match picker.pick_piece_for(&offered, Some(self.owner)) {
                Some(p) if self.started.contains_key(&p) => {
                    if picker.holds(p, self.owner) {
                        // Not reachable now that the picker skips our own
                        // pieces; never loop on it if it ever is.
                        self.empty_pick_epoch = Some(picker.epoch());
                        self.empty_pick_at = now;
                        break;
                    }
                    // Our record outlived the reservation: another peer
                    // completed the piece and it failed its hash, say. Start
                    // it afresh rather than refuse it for good.
                    self.started.remove(&p);
                    p
                }
                Some(p) => p,
                None => {
                    self.empty_pick_epoch = Some(picker.epoch());
                    self.empty_pick_at = now;
                    break;
                }
            };
            let piece_size = self.torrent.meta.piece_size(piece);
            // Not more than a fair share of what this session may hold: the
            // pieces it already has started stay its own, and no new one
            // is reserved for it past the cap.
            if self.over_share(&picker, piece_size) {
                self.refused_pick = Some((picker.epoch(), piece_size));
                break;
            }
            // The engine's download memory is spent: start nothing new until
            // pieces in flight finish and their writes return. Joining one
            // already in flight (endgame) costs nothing more.
            // The check and the reservation are one step: other torrents start
            // pieces on the same budget under their own locks.
            let shared = picker.is_pending(piece);
            let Some(piece_requests) =
                picker.start_piece_from(piece, piece_size, BLOCK_SIZE, self.owner, source)
            else {
                self.held_back = true;
                self.refused_pick = Some((picker.epoch(), piece_size));
                break;
            };
            self.shared = shared;
            self.pending_block_queue.extend(piece_requests);
            self.started.insert(piece, Started { since: now, got: 0 });
        }

        requests
    }

    /// `receive`, then the piece it completes, if any, seen through to the disk
    /// before anything else. Returns Some(piece_index) if it is now ours.
    #[cfg(test)]
    pub async fn on_piece(&mut self, index: u32, begin: u32, data: &[u8]) -> Option<u32> {
        let landed = self.receive(index, begin, data)?.await;
        self.on_landed(landed)
    }

    /// A piece handed over by `receive` was verified and written, or was not.
    /// Returns Some(piece_index) if it is now ours.
    pub fn on_landed(&mut self, landed: Landed) -> Option<u32> {
        self.landing = self.landing.saturating_sub(landed.len);
        match landed.end {
            LandedEnd::Owned => {
                self.cut_if_convicted();
                Some(landed.index)
            }
            LandedEnd::Charged { strikes, limit } => {
                self.bad_pieces += 1;
                let charged = strikes.map_or(self.bad_pieces, |n| n.max(self.bad_pieces));
                if charged >= limit && !self.cut_off {
                    tracing::warn!(
                        "[download] {}: cutting off a peer after {} pieces that failed their hash",
                        &crate::torrent::hex_encode(&self.torrent.info_hash)[..8],
                        self.bad_pieces
                    );
                    self.cut_off = true;
                    self.on_disconnect();
                }
                None
            }
            LandedEnd::Missing => None,
        }
    }

    /// Process received Piece data. The block that completes a piece returns
    /// the work left on it: verifying it, writing it, and answering for it if
    /// it is bad. That work stands alone, so the session can go on reading
    /// while it runs and it ends even if the session does not last; its result
    /// goes to `on_landed`.
    pub fn receive(
        &mut self,
        index: u32,
        begin: u32,
        data: &[u8],
    ) -> Option<impl std::future::Future<Output = Landed> + Send + 'static> {
        if self.cut_off {
            return None;
        }
        // Skip if torrent was removed mid-flight — otherwise write_piece
        // (create=true) would recreate the files we just deleted.
        if self.torrent.is_removed.load(Ordering::Relaxed) {
            answered(&mut self.inflight, index, begin);
            return None;
        }

        let picker = self.torrent.picker.get()?;

        // Copied, not kept as the wire's `Bytes`: that one is a view into the
        // session's read buffer, and holding it would pin the whole buffer
        // (64 KiB and up) for every 16 KiB block waiting on its piece. Before
        // the lock, for which every session of the torrent waits.
        let data = piece_bytes::copy_block(data);
        // Stored and, if it was the last block, taken in the same lock: two
        // peers finishing the same endgame piece cannot both hand it over.
        let (outcome, piece_data, still_owed) = {
            let mut p = picker.lock().unwrap();
            // A verdict lands while ANOTHER peer completes the piece, so it is
            // read here, when this peer next sends something.
            if p.is_convicted(self.owner) {
                drop(p);
                self.cut_if_convicted();
                return None;
            }
            if !self.addr_told {
                p.register_owner(self.owner, self.addr);
                self.addr_told = true;
            }
            let outcome = p.receive_block_from(index, begin, data, self.owner);
            let piece_data = if outcome == Block::Complete {
                p.take_piece(index)
            } else {
                None
            };
            // Refused for a piece this peer is fetching: not the block it was
            // asked for. That answers nothing.
            let still_owed = outcome == Block::Refused && p.holds(index, self.owner);
            (outcome, piece_data, still_owed)
        };
        // An answered request frees a place in the pipeline, and the pipeline
        // is what holds a session to a few pieces at a time. Were it freed by
        // a block that is refused, empty blocks would be enough to have piece
        // after piece reserved without sending any.
        if !still_owed {
            answered(&mut self.inflight, index, begin);
        }
        // Only a block we did not have is progress. A duplicate costs the peer
        // nothing, so letting it restart the clock would let one connection
        // keep pieces (and their share of the engine's download memory)
        // reserved for as long as it likes.
        if matches!(outcome, Block::Stored | Block::Complete) {
            let now = Instant::now();
            self.window.delivered(now);
            if let Some(s) = self.started.get_mut(&index) {
                s.since = now;
                s.got += 1;
            }
        }

        if let Some(mut taken) = piece_data {
            let senders = std::mem::take(&mut taken.senders);
            // Off this peer's books either way: the picker no longer holds it,
            // and blocks of it still queued are skipped by `wants_block`.
            self.started.remove(&index);
            let len = taken.data.len() as u64;
            self.landing += len;
            // Taken here and not when the work starts: dropped before its first
            // turn, it must still give the piece and the memory back.
            let reserved = WriteEnds(self.torrent.clone(), index);
            let writing = taken.hold.take();
            let (torrent, disk) = (self.torrent.clone(), self.disk.clone());
            let (owner, addr) = (self.owner, self.addr);
            return Some(async move {
                let data = taken.data.clone();
                let how = commit_held(&torrent, &disk, index, data, reserved, writing).await;
                let end = settle(&torrent, index, how, &taken, senders, owner, addr);
                Landed { index, len, end }
            });
        }
        None
    }

    /// Cleanup when peer disconnects. Releases pieces this peer had started
    /// but not finished, so other peers can pick them up. Without this, any
    /// piece in `started` leaks into the picker's `pending` map and is never
    /// re-picked — the torrent stalls near completion.
    ///
    /// Called explicitly at the end of a session, and again by `Drop` for every
    /// other way out. Draining `started` makes the second call a no-op.
    pub fn on_disconnect(&mut self) {
        self.unbook(|_| true);
        let pieces: Vec<u32> = self.started.keys().copied().collect();
        self.release(&pieces);
        self.pending_block_queue.clear();
        self.inflight.clear();
        if let Some(picker) = self.torrent.picker.get() {
            let mut p = picker.lock().unwrap_or_else(|e| e.into_inner());
            // The session is over: its address and any verdict go with it.
            p.forget_owner(self.owner);
            if !self.peer_bitfield.is_empty() {
                p.remove_bitfield(&self.peer_bitfield);
                // Idempotence, and it is not optional: this runs once from
                // `session::run` and once more from `Drop`. `started` is
                // drained so the piece half replays harmlessly, but
                // `remove_bitfield` DECREMENTS availability counters -- running
                // it twice would understate how rare every piece this peer held
                // is, and rarest-first picks on those counters.
                self.peer_bitfield.clear();
            }
        }
    }
}

/// Take a request off those on the wire.
fn answered(inflight: &mut VecDeque<(u32, u32, u32)>, index: u32, begin: u32) {
    if let Some(i) = inflight.iter().position(|r| r.0 == index && r.1 == begin) {
        inflight.remove(i);
    }
}

/// What a peer offers, less the pieces in `cooling`.
fn without_cooling<'a>(
    offered: &'a [u8],
    cooling: &[(u32, Instant)],
) -> std::borrow::Cow<'a, [u8]> {
    let mut offered = std::borrow::Cow::Borrowed(offered);
    for &(p, _) in cooling {
        if piece_picker::peer_has_piece(&offered, p) {
            offered.to_mut()[p as usize / 8] &= !(1 << (7 - p % 8));
        }
    }
    offered
}

/// Release reserved pieces however the session ends.
///
/// `on_disconnect` is reached from exactly one place -- the end of
/// `session::run` -- so any other way out kept every piece this peer had
/// started in the picker's `pending` map, each holding whatever had been
/// received for it, that nothing would ever free or re-pick. Early returns, a
/// panic in the session task, and task cancellation at an await point all take
/// that path, and an engine accepting 76 inbound connections a second takes it
/// often.
///
/// Measured on production 2026-09-08, two heap profiles 26 minutes apart:
/// `PiecePicker::start_piece` accounted for 459.7 MB of 457.8 MB of growth --
/// 100% of it -- reached through `session::run` -> `get_requests`. The webseed
/// pool, which shares the picker, was NEGATIVE over the same window: it
/// releases correctly, on all three of its failure paths.
///
/// A destructor rather than another call site: the bug was never a missing
/// call, it was that correctness depended on reaching one.
impl Drop for DownloadState {
    fn drop(&mut self) {
        self.on_disconnect();
    }
}

/// Verify, store and account one assembled piece.
///
/// Shared by the peer path and the BEP 19 webseed pool: both assemble a piece
/// from somewhere and then need the identical completion sequence — SHA1 through
/// the disk layer, `set_have`, the Have broadcast, the hash-table release and
/// the durable completion notice. There is deliberately ONE copy: the last time
/// a completion path diverged from what the resume writer expected, every
/// complete torrent had its bitfield erased on the following sweep.
///
/// Returns true when the piece verified and is now owned. On failure the piece
/// is simply missing again -- `take_piece_data` already took it out of the
/// picker -- so any source can fetch it anew.
pub async fn commit_piece(
    torrent: &Arc<TorrentState>,
    disk: &Arc<DiskManager>,
    index: u32,
    piece_data: impl Into<PieceBytes>,
) -> bool {
    let piece_data = piece_data.into();
    let Some(picker) = torrent.picker.get() else {
        return false;
    };
    let len = piece_data.len() as u64;
    let writing = picker.lock().unwrap().mem().map(|m| m.hold_write(len));
    commit_piece_outcome(torrent, disk, index, piece_data, writing).await == Commit::Owned
}

/// `commit_piece`, saying how it ended: a hash that does not match is not a
/// disk that refused, and the webseed answers for only one of them. `writing` is
/// the piece's place in the memory budget (`TakenPiece::hold`).
pub async fn commit_piece_outcome(
    torrent: &Arc<TorrentState>,
    disk: &Arc<DiskManager>,
    index: u32,
    piece_data: PieceBytes,
    writing: Option<piece_picker::WriteHold>,
) -> Commit {
    let reserved = WriteEnds(torrent.clone(), index);
    commit_held(torrent, disk, index, piece_data, reserved, writing).await
}

/// What the picker is told once a piece from peers was committed: who sent the
/// bad bytes, if any were, as far as that can be told.
#[allow(clippy::too_many_arguments)]
fn settle(
    torrent: &TorrentState,
    index: u32,
    how: Commit,
    taken: &piece_picker::TakenPiece,
    senders: Vec<Owner>,
    owner: Owner,
    addr: Option<std::net::IpAddr>,
) -> LandedEnd {
    let Some(picker) = torrent.picker.get() else {
        return LandedEnd::Missing;
    };
    match how {
        Commit::Owned => {
            let culprits = {
                let mut p = picker.lock().unwrap();
                p.end_parole(index);
                p.convict(index, &taken.data, taken.block_size)
            };
            if !culprits.is_empty() {
                tracing::warn!(
                    "[download] {}: a good copy of piece {index} proved {} peer(s) sent bad blocks",
                    &crate::torrent::hex_encode(&torrent.info_hash)[..8],
                    culprits.len()
                );
            }
            LandedEnd::Owned
        }
        // Several senders: the bad bytes could be any of theirs. Parole: the
        // next try has one fetcher, and its failure is its own.
        Commit::BadHash if senders.len() > 1 => {
            let mut p = picker.lock().unwrap();
            p.put_on_parole(index);
            p.record_failed(index, taken);
            LandedEnd::Missing
        }
        // Every block of it came from this peer: the bad bytes are its. The
        // last block is ours, so a sole sender can only be us.
        Commit::BadHash if senders == [owner] => {
            // The charge follows the address, not the connection: a peer that
            // reconnects after each bad piece is the same peer, and its count
            // carries over. So does the ban, which cannot wait for a session
            // that may be gone.
            let mut p = picker.lock().unwrap();
            let limit = if p.is_on_parole(index) {
                PAROLE_BAD_PIECES_BEFORE_CUT
            } else {
                BAD_PIECES_BEFORE_CUT
            };
            let strikes = addr.map(|ip| {
                let n = p.strike(ip);
                if n >= limit {
                    p.ban(ip);
                }
                n
            });
            LandedEnd::Charged { strikes, limit }
        }
        Commit::BadHash | Commit::Failed => LandedEnd::Missing,
    }
}

/// How `commit` ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Commit {
    /// Verified, written, ours.
    Owned,
    /// The bytes do not match the piece hash.
    BadHash,
    /// Not written: no picker, no hash table, or the disk refused.
    Failed,
}

/// Calls `PiecePicker::write_ended` for a piece when dropped.
struct WriteEnds(Arc<TorrentState>, u32);

impl Drop for WriteEnds {
    fn drop(&mut self) {
        if let Some(picker) = self.0.picker.get() {
            picker
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .write_ended(self.1);
        }
    }
}

/// `commit_piece_outcome`, given what the piece holds until this returns or is cancelled:
/// the picker keeps it back from every source, and the engine's download
/// budget counts its bytes.
async fn commit_held(
    torrent: &Arc<TorrentState>,
    disk: &Arc<DiskManager>,
    index: u32,
    piece_data: PieceBytes,
    _reserved: WriteEnds,
    _writing: Option<piece_picker::WriteHold>,
) -> Commit {
    let Some(picker) = torrent.picker.get() else {
        return Commit::Failed;
    };
    // A seed-only torrent keeps nothing it is sent (the flag may have been set
    // while this piece was in flight): not written, and not a disk failure.
    if torrent.is_seed_only() {
        return Commit::Failed;
    }
    let len = piece_data.len() as u64;
    match disk.write_piece(torrent, index, piece_data).await {
        Ok(true) => {
            torrent.total_downloaded.fetch_add(len, Ordering::Relaxed);
            // A web seed lands pieces with no peer connected: this is the one
            // place such traffic enters the hot set the 1 Hz tick walks.
            torrent.mark_hot();
            // Under one lock: of the last pieces landing together, only one
            // finds the torrent complete, or its selection done.
            let (was_lost, is_complete, selection_done) = {
                let mut p = picker.lock().unwrap();
                let wanted = p.wants_any();
                let was_lost = p.set_have(index);
                (was_lost, p.is_complete(), wanted && p.selection_done())
            };
            // Broadcast Have to all peers
            torrent.have_sender().send(index).ok();
            if was_lost {
                // Sessions opened while we were a seed do not listen to the
                // broadcast, and told their peer this piece was gone.
                torrent.wake_sessions();
            }

            if is_complete {
                info!(
                    "[download] {} complete!",
                    crate::torrent::hex_encode(&torrent.info_hash)[..8].to_string()
                );
                torrent
                    .status
                    .store(TorrentStatus::Seeding as u8, Ordering::Relaxed);
                torrent.note_status_changed();
                // BEP 3: a tracker only learns a download finished if we say
                // so. Private trackers count snatches from this event.
                torrent.pending_announce_event.fetch_or(
                    crate::torrent::meta::ANNOUNCE_EVENT_COMPLETED,
                    Ordering::Relaxed,
                );
                // Nothing will verify this torrent again unless the user asks
                // for a recheck, so give the hash table back.
                torrent.release_piece_hashes();
                // No further piece will complete: nothing left to announce.
                torrent.release_have_tx();
                torrent.completed_time.store(
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs() as i64,
                    Ordering::Relaxed,
                );
                // The filesystem the finished data is on (see `data_vol`), and
                // the files' dates, which move no more.
                {
                    let t = torrent.clone();
                    tokio::task::spawn_blocking(move || {
                        t.note_data_vol_of_files();
                        let all = 0..t.meta.num_pieces();
                        t.proofs.settle(&crate::torrent::proof::stamps_for(&t, all));
                    });
                }
                // Write it down now. Waiting for the five-minute sweep meant a
                // restart inside that window lost the completion and
                // re-downloaded the whole torrent.
                torrent.notify_completed();
            } else if selection_done {
                info!(
                    "[download] {} holds every file that is not skipped",
                    &crate::torrent::hex_encode(&torrent.info_hash)[..8]
                );
                torrent.note_selection_done();
                let t = torrent.clone();
                tokio::task::spawn_blocking(move || t.note_data_vol_of_files());
            }
            // The disk answered. Whatever was wrong before is not wrong now.
            torrent.disk_write_failures.store(0, Ordering::Relaxed);
            torrent.clear_recheck_note();
            Commit::Owned
        }
        Ok(false) => {
            // The peer lied about its data. Asking somebody else is exactly
            // right, and it says nothing about the disk.
            // Nothing to release: the piece left the picker when it was taken
            // for this write, and is picked again like any missing piece.
            tracing::warn!("[download] piece {} SHA1 mismatch, re-requesting", index);
            Commit::BadHash
        }
        Err(e) => {
            // The disk refused. Re-requesting cannot fix a full volume or a
            // read-only mount, and each attempt pulls a whole piece off the
            // swarm again -- so this downloaded the same piece forever, at full
            // speed, making no progress and showing none.
            if torrent.is_seed_only() || e == crate::disk::LEFT {
                // Refused by the flag, or the torrent went meanwhile, not by
                // the disk: nothing to count.
                return Commit::Failed;
            }
            tracing::warn!("[download] piece {} write failed: {}", index, e);
            // The piece left the picker when it was taken for this write: the
            // buffer goes with this call, and the piece is missing again.

            let failures = torrent.disk_write_failures.fetch_add(1, Ordering::Relaxed) + 1;
            if failures >= DISK_FAILURES_BEFORE_ERROR {
                // The contract the serve path already uses when a file has
                // gone: set once, never cleared on its own, brought back by a
                // recheck. A torrent that cannot store what it fetches must
                // stop fetching.
                // One door, next to the one the serve path uses. It keeps
                // serving what we already hold: a full volume still reads.
                torrent.mark_write_error(&format!(
                    "cannot write to disk: {e}. Check the volume has space and is \
                     writable, then recheck this torrent"
                ));
            }
            Commit::Failed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::torrent::meta::TorrentMeta;
    use std::path::PathBuf;

    /// `num_pieces` pieces of `piece_length` bytes each.
    fn meta(num_pieces: u32, piece_length: u32) -> TorrentMeta {
        TorrentMeta {
            info_hash: [3u8; 20],
            name: "t".into(),
            num_pieces,
            piece_length,
            total_size: num_pieces as u64 * piece_length as u64,
            files: Vec::new(),
            trackers: Vec::new(),
            url_list: Vec::new(),
            private: false,
            multi_file: false,
            info_dict_len: 0,
            v2: false,
            renames: Default::default(),
        }
    }

    /// A torrent we are fetching: `seed_mode` false is what builds the picker.
    fn downloading(num_pieces: u32, piece_length: u32) -> Arc<TorrentState> {
        let t = Arc::new(TorrentState::new(
            meta(num_pieces, piece_length),
            PathBuf::from("/tmp"),
            false,
        ));
        t.status
            .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
        t
    }

    fn state(t: Arc<TorrentState>) -> DownloadState {
        DownloadState::new(t, Arc::new(DiskManager::new(100)))
    }

    /// A peer holding everything, unchoking us: the ordinary case the request
    /// tests need.
    fn ready(dl: &mut DownloadState) {
        dl.on_have_all();
        dl.on_unchoke();
    }

    // -----------------------------------------------------------------------
    // Have / Bitfield
    // -----------------------------------------------------------------------

    /// BEP 3: piece 0 is the high bit of the first byte.
    #[test]
    fn a_have_sets_the_bit_the_spec_names() {
        let mut dl = state(downloading(16, 16384));
        assert!(dl.on_have(0), "newly known");
        assert_eq!(dl.peer_bitfield[0], 0b1000_0000);
        assert!(dl.on_have(7));
        assert_eq!(dl.peer_bitfield[0], 0b1000_0001);
    }

    /// The 200%-in-the-peer-list bug: a peer re-announcing a piece it already
    /// had was counted twice, and progress walked past 100%. The caller gates
    /// its counter on this return value, so the guard has to live here.
    #[test]
    fn a_repeated_have_is_not_counted_twice() {
        let mut dl = state(downloading(16, 16384));
        assert!(dl.on_have(3), "the first time");
        assert!(
            !dl.on_have(3),
            "the second time tells the caller not to count it"
        );
    }

    /// A peer may send a piece index this torrent does not have. Believing it
    /// would grow the bitfield past the torrent and inflate the same counter.
    #[test]
    fn a_have_beyond_the_torrent_is_refused() {
        let mut dl = state(downloading(16, 16384));
        assert!(!dl.on_have(16), "sixteen pieces are numbered 0..15");
        assert!(!dl.on_have(u32::MAX));
        assert!(dl.peer_bitfield.is_empty(), "nothing was recorded");
    }

    /// `have all` is a bitfield of every piece and nothing more: the padding
    /// bits of the last byte must stay clear, or the peer looks like it holds
    /// pieces the torrent does not have.
    #[test]
    fn have_all_sets_every_piece_and_no_padding() {
        let mut dl = state(downloading(10, 16384));
        dl.on_have_all();
        assert_eq!(dl.peer_bitfield.len(), 2, "ten pieces need two bytes");
        assert_eq!(dl.peer_bitfield[0], 0xFF);
        assert_eq!(
            dl.peer_bitfield[1], 0b1100_0000,
            "two real pieces, six of padding"
        );
    }

    #[test]
    fn a_bitfield_is_taken_as_sent() {
        let mut dl = state(downloading(16, 16384));
        dl.on_bitfield(&[0b1010_1010, 0x00]);
        assert_eq!(dl.peer_bitfield, vec![0b1010_1010, 0x00]);
    }

    fn copies_seen(dl: &DownloadState) -> u64 {
        dl.torrent
            .picker
            .get()
            .unwrap()
            .lock()
            .unwrap()
            .availability_stats()
            .2
    }

    /// A bitfield is `ceil(num_pieces / 8)` bytes. One of another length says
    /// nothing about this torrent and must not be kept (a peer could hold
    /// 256 KiB per connection) nor counted into availability.
    #[test]
    fn a_bitfield_of_the_wrong_length_is_not_kept() {
        let mut dl = state(downloading(16, 16384));
        dl.on_bitfield(&[0xFF; 3]);
        dl.on_bitfield(&[0xFF; 70_000]);
        assert!(dl.peer_bitfield.is_empty(), "nothing was recorded");
        assert_eq!(copies_seen(&dl), 0, "and no piece was counted");
        dl.on_bitfield(&[0xFF, 0xFF]);
        assert_eq!(dl.peer_bitfield.len(), 2, "the right length is still taken");
        assert_eq!(copies_seen(&dl), 16);
    }

    /// Padding bits of the last byte name no piece: some clients leave them
    /// set, so they are cleared rather than the peer refused.
    #[test]
    fn the_padding_bits_of_a_bitfield_are_cleared() {
        let mut dl = state(downloading(10, 16384));
        dl.on_bitfield(&[0xFF, 0xFF]);
        assert_eq!(dl.peer_bitfield, vec![0xFF, 0b1100_0000]);
        assert_eq!(copies_seen(&dl), 10);
    }

    /// An empty bitfield is how some clients say "nothing yet": harmless.
    #[test]
    fn an_empty_bitfield_changes_nothing() {
        let mut dl = state(downloading(16, 16384));
        dl.on_bitfield(&[]);
        assert!(dl.peer_bitfield.is_empty());
        assert_eq!(copies_seen(&dl), 0);
    }

    /// ⭐ One peer is one copy of what it holds, however many times it says
    /// so. Each repeat used to add another copy that the disconnect never took
    /// back, and rarest-first went on trusting those counters for good.
    #[test]
    fn a_peer_that_repeats_its_bitfield_still_counts_once() {
        let mut dl = state(downloading(16, 16384));
        dl.on_bitfield(&[0b1010_1010, 0x00]);
        dl.on_bitfield(&[0xFF, 0xFF]);
        dl.on_have_all();
        dl.on_have_all();
        assert_eq!(
            dl.peer_bitfield,
            vec![0b1010_1010, 0x00],
            "the first stands"
        );
        assert_eq!(copies_seen(&dl), 4, "four pieces, one copy each");
        dl.on_disconnect();
        assert_eq!(
            copies_seen(&dl),
            0,
            "gone with the peer, nothing left behind"
        );
    }

    /// Whichever of Bitfield / Have All / Have None comes first is the peer's
    /// statement (BEP 3 / BEP 6); a later one of any of the three changes
    /// nothing, instead of costing two passes over every piece under the
    /// picker's lock each time.
    #[test]
    fn only_the_first_of_bitfield_have_all_and_have_none_counts() {
        let mut dl = state(downloading(16, 16384));
        dl.on_have_all();
        dl.on_bitfield(&[0x00, 0x00]);
        dl.on_have_none();
        assert_eq!(copies_seen(&dl), 16, "Have All stands");

        let mut dl = state(downloading(16, 16384));
        dl.on_have_none();
        dl.on_have_all();
        dl.on_bitfield(&[0xFF, 0xFF]);
        assert_eq!(copies_seen(&dl), 0, "Have None stands");
        assert!(dl.peer_bitfield.is_empty());

        let mut dl = state(downloading(16, 16384));
        dl.on_bitfield(&[0b1000_0000, 0x00]);
        dl.on_have_all();
        assert_eq!(copies_seen(&dl), 1, "the Bitfield stands");
    }

    /// A Have is not an announcement: some clients send one before their
    /// Bitfield, which is then still taken.
    #[test]
    fn a_bitfield_still_counts_after_haves() {
        let mut dl = state(downloading(16, 16384));
        assert!(dl.on_have(9));
        dl.on_bitfield(&[0b1000_0000, 0x00]);
        assert_eq!(copies_seen(&dl), 1);
    }

    /// A Bitfield that drops a piece the peer announced by Have takes that copy
    /// back: what the peer last said is what it holds.
    #[test]
    fn a_later_bitfield_replaces_what_the_haves_said() {
        let mut dl = state(downloading(16, 16384));
        assert!(dl.on_have(0));
        assert!(dl.on_have(9));
        dl.on_bitfield(&[0b1000_0000, 0x00]);
        assert_eq!(copies_seen(&dl), 1);
        dl.on_disconnect();
        assert_eq!(copies_seen(&dl), 0);
    }

    // -----------------------------------------------------------------------
    // Choke / interest
    // -----------------------------------------------------------------------

    /// A session whose peer chokes us says so on its stats, and says the
    /// opposite after the unchoke; a choke voids what was on the wire. This is
    /// what tells a seeder that holds everything and sends nothing (it chokes
    /// us) from one that is slow.
    #[test]
    fn a_session_publishes_who_is_choking_whom() {
        let t = downloading(64, 2 * 1024 * 1024);
        let s = registered(&t);
        let mut dl = state(t.clone());

        dl.publish_to(&s);
        assert!(
            s.peer_choking.load(Ordering::Relaxed),
            "BT starts with the peer choking us"
        );

        dl.on_have_all();
        dl.on_unchoke();
        dl.publish_to(&s);
        assert!(
            !s.peer_choking.load(Ordering::Relaxed),
            "false after the unchoke"
        );

        dl.am_interested = true;
        let asked = dl.get_requests().len();
        assert!(asked > 0, "the unchoked peer is asked for blocks");
        dl.publish_to(&s);
        assert!(s.am_interested.load(Ordering::Relaxed));
        assert_eq!(s.requests_in_flight.load(Ordering::Relaxed), asked as u32);
        assert_eq!(
            crate::rpc::dispatch::peers_json(&t)[0]["flags"],
            "D",
            "the table reads what the session published"
        );

        dl.on_choke();
        dl.publish_to(&s);
        assert!(
            s.peer_choking.load(Ordering::Relaxed),
            "true again after a choke"
        );
        assert_eq!(
            s.requests_in_flight.load(Ordering::Relaxed),
            0,
            "a choke voids what was on the wire"
        );
    }

    /// A peer registered on the torrent, as a session's guard does.
    fn registered(t: &TorrentState) -> Arc<PeerStats> {
        let addr: std::net::SocketAddr = "192.0.2.7:6881".parse().unwrap();
        let s = Arc::new(PeerStats::new(addr, [7; 20], "test".into(), false, false));
        t.peers.insert(addr, s.clone());
        s
    }

    /// The peer table says, per peer, who chokes whom: `flags` only ever said
    /// whether WE choke it. A fresh connection is choked by the peer and
    /// wanted by nobody (BT's defaults), and the qBittorrent download letters
    /// follow the two fields.
    #[test]
    fn the_peer_table_names_both_directions() {
        let t = downloading(8, 16384);
        let s = registered(&t);
        let row = |t: &Arc<TorrentState>| crate::rpc::dispatch::peers_json(t)[0].clone();

        let r = row(&t);
        assert_eq!(r["peer_choking"], true, "BT starts choked");
        assert_eq!(r["am_interested"], false);
        assert_eq!(r["requests_in_flight"], 0);
        assert_eq!(r["flags"], "", "nothing to say yet");

        s.am_interested.store(true, Ordering::Relaxed);
        s.requests_in_flight.store(5, Ordering::Relaxed);
        let r = row(&t);
        assert_eq!(r["flags"], "d", "we want data, the peer will not send");
        assert_eq!(r["requests_in_flight"], 5);

        s.peer_choking.store(false, Ordering::Relaxed);
        let r = row(&t);
        assert_eq!(r["peer_choking"], false);
        assert_eq!(r["flags"], "D", "we want data and it flows");
    }

    /// A choke voids everything in flight: the peer will answer none of it, and
    /// leaving the counter up would keep the pipeline shut after the unchoke.
    #[test]
    fn a_choke_voids_what_was_in_flight() {
        let t = downloading(64, 2 * 1024 * 1024);
        let mut dl = state(t);
        ready(&mut dl);
        assert!(!dl.get_requests().is_empty(), "requests went out");

        dl.on_choke();
        assert!(dl.peer_choking);
        dl.on_unchoke();
        assert!(
            !dl.get_requests().is_empty(),
            "after an unchoke the pipeline opens again"
        );
    }

    /// BEP 54: a piece the peer says it lost is not asked of it again, its
    /// requests are dropped and another peer can fetch it.
    #[test]
    fn a_piece_the_peer_lost_goes_back_to_the_picker() {
        let t = downloading(2, 2 * 1024 * 1024);
        let mut dl = state(t.clone());
        ready(&mut dl);
        let asked = dl.get_requests();
        let piece = asked.first().expect("requests went out").0;
        assert!(dl.has_started());

        assert!(dl.on_dont_have(piece));
        assert!(!dl.on_dont_have(piece), "said twice, counted once");
        assert!(!dl.on_dont_have(99), "no such piece");
        assert!(
            !t.picker
                .get()
                .unwrap()
                .lock()
                .unwrap()
                .holds(piece, dl.owner),
            "free for another peer"
        );
        let next = dl.get_requests();
        assert!(!next.is_empty(), "the other piece is still wanted");
        assert!(next.iter().all(|r| r.0 != piece));

        assert!(dl.on_have(piece), "and it may come back");
    }

    /// ⭐ BEP 54: a peer that repeats Have and `lt_donthave` for one piece buys
    /// a bounded number of walks over the picker, not one per pair.
    #[test]
    fn bep54_a_peer_cannot_repeat_a_loss_forever() {
        const PIECES: u32 = 64;
        let t = downloading(PIECES, 16384);
        let mut dl = state(t.clone());
        // Its one piece is reserved by another session: every look finds nothing.
        dl.on_bitfield(&[0x80, 0, 0, 0, 0, 0, 0, 0]);
        dl.on_unchoke();
        t.picker.get().unwrap().lock().unwrap().start_piece(
            0,
            16384,
            BLOCK_SIZE,
            piece_picker::new_owner(),
        );
        assert!(dl.get_requests().is_empty());

        let mut taken = 0;
        for _ in 0..1000 {
            taken += u32::from(dl.on_dont_have(0));
            dl.on_have(0);
            assert!(dl.get_requests().is_empty());
        }
        assert_eq!(taken, PIECES, "as many losses as there are pieces");
        let walks = t
            .picker
            .get()
            .unwrap()
            .lock()
            .unwrap()
            .scans
            .load(Ordering::Relaxed);
        assert!(
            (u64::from(PIECES)..=u64::from(PIECES) + 1).contains(&walks),
            "{walks} walks for 1000 pairs"
        );
        assert!(dl.on_have(5), "what it announces is still heard");
    }

    /// Interest is withdrawn once we hold all this peer does, and not merely
    /// because its pieces are being fetched.
    #[test]
    fn interest_ends_when_we_hold_everything_the_peer_has() {
        let t = downloading(16, 16384);
        let mut dl = state(t.clone());
        dl.on_bitfield(&[0xC0, 0x00]);
        dl.am_interested = true;
        let start = std::time::Instant::now();
        assert!(!dl.nothing_left_to_want(start));
        let have = |i| t.picker.get().unwrap().lock().unwrap().set_have(i);
        have(0);
        let later = start + std::time::Duration::from_secs(2);
        assert!(!dl.nothing_left_to_want(later), "piece 1 is still wanted");
        have(1);
        let later = later + std::time::Duration::from_secs(2);
        assert!(dl.nothing_left_to_want(later));
        dl.am_interested = false;
        assert!(!dl.nothing_left_to_want(later), "already withdrawn");
    }

    #[test]
    fn there_is_nothing_to_want_from_a_peer_that_has_nothing() {
        let mut dl = state(downloading(16, 16384));
        dl.on_bitfield(&[0x00, 0x00]);
        assert!(!dl.should_be_interested());
        let mut dl = state(downloading(16, 16384));
        dl.on_have_all();
        assert!(
            dl.should_be_interested(),
            "a peer with everything is wanted"
        );
    }

    /// A partial seed (BEP 21 upload_only) is still a source for the pieces it
    /// has; nothing about it being upload-only changes what we ask of it.
    #[test]
    fn a_partial_seed_is_still_a_source_for_what_it_has() {
        let mut dl = state(downloading(16, 16384));
        dl.on_bitfield(&[0xFF, 0x00]);
        dl.on_unchoke();
        assert!(dl.should_be_interested());
        let reqs = dl.get_requests();
        assert!(!reqs.is_empty());
        assert!(
            reqs.iter().all(|(piece, _, _)| *piece < 8),
            "only what it has: {reqs:?}"
        );
        let mut dl = state(downloading(16, 16384));
        dl.on_bitfield(&[0x00, 0x00]);
        assert!(!dl.should_be_interested());
    }

    // -----------------------------------------------------------------------
    // Requests
    // -----------------------------------------------------------------------

    /// ⭐ The regression this file exists for: a paused torrent kept requesting
    /// blocks from every peer it already held and went on downloading at full
    /// speed while the interface said stopped. `stop_torrent` sets the flag but
    /// does not tear down live sessions, and nothing on this path read it.
    #[test]
    fn a_paused_torrent_asks_for_nothing() {
        let t = downloading(64, 2 * 1024 * 1024);
        let mut dl = state(t.clone());
        ready(&mut dl);
        assert!(!dl.get_requests().is_empty(), "running, it asks");

        t.is_paused.store(true, Ordering::Relaxed);
        assert!(
            dl.get_requests().is_empty(),
            "paused means paused, including for a session already open"
        );
    }

    /// ⭐ A message that asks nothing of the picker costs nothing: a peer with
    /// nothing to offer, or with nothing we can still take, does not make the
    /// session walk every piece under the picker mutex each time it speaks.
    #[test]
    fn messages_from_a_peer_with_nothing_to_ask_do_not_walk_the_picker() {
        let scans = |t: &TorrentState| {
            t.picker
                .get()
                .unwrap()
                .lock()
                .unwrap()
                .scans
                .load(Ordering::Relaxed)
        };
        // A peer that announced it has nothing.
        let t = downloading(4096, 16384);
        let mut dl = state(t.clone());
        dl.on_have_none();
        dl.on_unchoke();
        for _ in 0..1000 {
            assert!(dl.get_requests().is_empty());
        }
        assert_eq!(scans(&t), 0, "a peer with nothing is not scanned for");

        // A peer with a piece another session already has reserved.
        let t = downloading(4096, 16384);
        let mut dl = state(t.clone());
        dl.on_bitfield(&{
            let mut b = vec![0u8; 512];
            b[0] = 0x80;
            b
        });
        dl.on_unchoke();
        t.picker.get().unwrap().lock().unwrap().start_piece(
            0,
            16384,
            BLOCK_SIZE,
            piece_picker::new_owner(),
        );
        for _ in 0..1000 {
            assert!(dl.get_requests().is_empty());
        }
        assert!(
            scans(&t) <= 2,
            "{} walks for 1000 messages that found nothing",
            scans(&t)
        );

        // And what the peer announces next is still asked for at once.
        assert!(dl.on_have(5));
        assert!(!dl.get_requests().is_empty(), "a new Have is not held back");
    }

    /// ⭐ The same for the question asked while we are not interested, which is
    /// put again at every message, keep-alives included.
    #[test]
    fn asking_whether_a_peer_is_interesting_does_not_walk_at_each_message() {
        let walks = |t: &TorrentState| {
            let p = t.picker.get().unwrap().lock().unwrap();
            p.scans.load(Ordering::Relaxed)
        };
        let t = downloading(4096, 16384);
        let mut dl = state(t.clone());
        dl.on_have_none();
        for _ in 0..1000 {
            assert!(!dl.should_be_interested());
        }
        assert!(walks(&t) <= 1, "{} walks, peer with nothing", walks(&t));

        // A peer whose only piece another session is fetching, with or
        // without a piece on parole somewhere in the torrent.
        for parole in [false, true] {
            let t = downloading(4096, 16384);
            {
                let mut p = t.picker.get().unwrap().lock().unwrap();
                p.start_piece(0, 16384, BLOCK_SIZE, piece_picker::new_owner());
                if parole {
                    p.put_on_parole(9);
                    p.start_piece(9, 16384, BLOCK_SIZE, piece_picker::new_owner());
                }
            }
            let mut dl = state(t.clone());
            assert!(dl.on_have(0));
            dl.on_unchoke();
            for _ in 0..1000 {
                assert!(!dl.should_be_interested());
                assert!(dl.get_requests().is_empty());
            }
            assert!(walks(&t) <= 2, "{} walks, parole {parole}", walks(&t));
            assert!(dl.on_have(5));
            assert!(dl.should_be_interested(), "a new Have is seen at once");
        }
    }

    #[test]
    fn a_choked_peer_is_asked_for_nothing() {
        let mut dl = state(downloading(64, 2 * 1024 * 1024));
        dl.on_have_all();
        // No unchoke: BT starts choked.
        assert!(dl.get_requests().is_empty());
    }

    #[test]
    fn a_torrent_that_is_not_downloading_asks_for_nothing() {
        let t = downloading(64, 2 * 1024 * 1024);
        t.status
            .store(TorrentStatus::Seeding as u8, Ordering::Relaxed);
        let mut dl = state(t);
        ready(&mut dl);
        assert!(dl.get_requests().is_empty());
    }

    /// ⭐ The other regression: `start_piece` hands back every block of a piece
    /// at once -- 128 of them for a 2 MiB piece -- while the pipeline caps what
    /// may be in flight. The remainder used to be dropped, so only the first
    /// blocks were ever asked for and a piece never completed on any torrent
    /// with pieces larger than the pipeline.
    #[test]
    fn a_full_pipeline_is_asked_for_and_stays_on_one_piece() {
        let mut dl = state(downloading(64, 2 * 1024 * 1024));
        ready(&mut dl);

        let reqs = dl.get_requests();
        assert_eq!(
            reqs.len(),
            MAX_PIPELINE,
            "the pipeline is filled, not the piece"
        );

        // All of one piece before any of the next: a piece half-requested from
        // two peers completes twice as slowly and pins twice the memory.
        let first = reqs[0].0;
        assert!(
            reqs.iter().all(|(piece, _, _)| *piece == first),
            "one piece at a time: {reqs:?}"
        );
        // Blocks are contiguous and of the block size.
        for (i, (_, begin, len)) in reqs.iter().enumerate() {
            assert_eq!(
                *begin,
                i as u32 * BLOCK_SIZE,
                "block {i} starts where the last ended"
            );
            assert_eq!(*len, BLOCK_SIZE);
        }
    }

    /// A piece shorter than the block size is asked for at its real length.
    /// Asking for a full block past the end is what a tracker-side "invalid
    /// request" is made of.
    #[test]
    fn the_last_short_piece_is_asked_for_at_its_real_size() {
        // One piece of 1000 bytes.
        let t = Arc::new(TorrentState::new(
            TorrentMeta {
                total_size: 1000,
                ..meta(1, 16384)
            },
            PathBuf::from("/tmp"),
            false,
        ));
        t.status
            .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
        let mut dl = state(t);
        ready(&mut dl);

        let reqs = dl.get_requests();
        assert_eq!(reqs.len(), 1, "one short block");
        assert_eq!(reqs[0], (0, 0, 1000));
    }

    /// A piece on parole whose only fetcher delivers nothing comes free with
    /// the clock; a session that cached "nothing to ask" must look again.
    #[test]
    fn an_idle_parole_piece_is_taken_over_despite_the_empty_pick_cache() {
        let t = downloading(1, 16384);
        let owner_a = crate::torrent::piece_picker::new_owner();
        {
            let mut p = t.picker.get().unwrap().lock().unwrap();
            p.start_piece(0, 16384, 16384, owner_a);
            p.put_on_parole(0);
        }
        let mut dl = state(t.clone());
        ready(&mut dl);
        assert!(dl.get_requests().is_empty(), "held by an active fetcher");
        assert!(dl.empty_pick_epoch.is_some(), "the empty answer is cached");

        t.picker.get().unwrap().lock().unwrap().age_pending(0);
        assert_eq!(
            dl.get_requests(),
            vec![(0, 0, 16384)],
            "the idle fetcher is replaced"
        );
    }

    /// ⭐ With files skipped, a peer is asked for the others only, interest
    /// ends once they are held, and it comes back when a file is wanted again.
    #[test]
    fn a_skipped_file_is_never_asked_for() {
        use crate::torrent::piece_picker::{DownloadOrder, PickOrder};
        let t = downloading(4, 16384);
        let files: Vec<_> = (0..2)
            .map(|i| crate::torrent::meta::FileEntry {
                path: PathBuf::from(format!("f{i}")),
                length: 32768,
                offset: i * 32768,
            })
            .collect();
        let order = |prio: &[u8]| {
            let o = DownloadOrder {
                file_prio: prio.to_vec(),
                ..Default::default()
            };
            let built = PickOrder::build(&o, &files, 16384, 4);
            t.picker.get().unwrap().lock().unwrap().set_order(built);
        };
        order(&[1, 0]);
        let mut dl = state(t.clone());
        ready(&mut dl);
        let mut asked: Vec<u32> = dl.get_requests().iter().map(|r| r.0).collect();
        for i in [0, 1] {
            t.picker.get().unwrap().lock().unwrap().set_have(i);
            asked.extend(dl.get_requests().iter().map(|r| r.0));
        }
        asked.sort();
        asked.dedup();
        assert!(
            !asked.is_empty() && asked.iter().all(|&i| i < 2),
            "{asked:?}"
        );
        assert!(!dl.should_be_interested());
        dl.am_interested = true;
        assert!(dl.nothing_left_to_want(Instant::now()));
        assert!(t.is_partial_seed() && t.bytes_left() == 32768);
        order(&[1, 1]);
        assert!(dl.should_be_interested(), "wanted again");
    }

    // -----------------------------------------------------------------------
    // Seed only
    // -----------------------------------------------------------------------

    /// ⭐ A seed-only torrent that is incomplete (it holds piece 0 and serves
    /// it) never declares interest and never asks for a block, whatever the
    /// peer offers. Clearing the flag lets it download again.
    #[test]
    fn a_seed_only_torrent_never_asks_for_a_piece() {
        let t = downloading(4, 16384);
        t.picker.get().unwrap().lock().unwrap().set_have(0);
        t.seed_only.store(true, Ordering::Relaxed);
        let mut dl = state(t.clone());
        ready(&mut dl);

        assert!(!dl.is_downloading(), "the choke point says no");
        assert!(!dl.should_be_interested(), "no interest declared");
        assert!(dl.get_requests().is_empty(), "no block asked for");
        assert!(
            t.picker.get().unwrap().lock().unwrap().has_piece(0),
            "what it holds is still held, to serve"
        );
        assert!(t.bytes_left() > 0, "and `left` stays honest");

        t.seed_only.store(false, Ordering::Relaxed);
        assert!(dl.should_be_interested());
        assert!(!dl.get_requests().is_empty(), "lifted: it downloads again");
    }

    /// Mid-download a partial peer whose few pieces are all reserved by
    /// others is not asked for them twice: plenty of other pieces are free, so
    /// it is not the endgame.
    #[test]
    fn a_partial_peer_is_not_sent_to_duplicate_while_pieces_are_free() {
        let t = downloading(100, 16384);
        {
            let mut p = t.picker.get().unwrap().lock().unwrap();
            for i in 0..10 {
                p.set_have(i);
            }
            for i in 10..20 {
                p.start_piece(i, 16384, 16384, 1000 + i as u64);
            }
        }
        let mut dl = state(t.clone());
        let mut bf = vec![0u8; 13];
        for i in 10..20usize {
            bf[i / 8] |= 1 << (7 - i % 8);
        }
        dl.on_bitfield(&bf);
        dl.on_unchoke();
        assert!(!dl.should_be_interested());
        assert!(dl.get_requests().is_empty());
    }

    /// Two peers race for the same last piece. When it is in, the one that did
    /// not send it is told to cancel what it has on the wire, and asks for
    /// nothing of that piece again.
    #[test]
    fn a_piece_completed_elsewhere_cancels_the_duplicate_requests() {
        let t = downloading(1, 32768);
        let mut a = state(t.clone());
        let mut b = state(t.clone());
        ready(&mut a);
        ready(&mut b);
        let ra = a.get_requests();
        let rb = b.get_requests();
        assert_eq!(ra.len(), 2, "the first owner asks for both blocks");
        assert_eq!(rb, ra, "the second joins the same piece in the endgame");

        // `a` got the piece in and it was verified.
        t.picker.get().unwrap().lock().unwrap().set_have(0);
        let mut cancels = b.on_piece_complete(0);
        cancels.sort();
        assert_eq!(cancels, ra, "every request on the wire is cancelled");
        assert!(b.get_requests().is_empty(), "and none is asked again");
        assert!(!b.has_started());
        assert!(b.on_piece_complete(0).is_empty(), "nothing more to cancel");
    }

    /// ⭐ The stall: every missing piece (more than sixteen) is reserved by a
    /// different slow peer. A complete peer must still be declared interest to
    /// and given blocks, twins of those pieces, and must not ask itself twice.
    #[test]
    fn a_seed_is_interesting_when_slow_owners_hold_every_missing_piece() {
        let t = downloading(40, 16384);
        {
            let mut p = t.picker.get().unwrap().lock().unwrap();
            for i in 0..9 {
                p.set_have(i);
            }
            for i in 9..40 {
                p.start_piece(i, 16384, 16384, 1000 + i as u64);
            }
        }
        let mut dl = state(t.clone());
        ready(&mut dl);
        assert!(dl.should_be_interested());
        let reqs = dl.get_requests();
        assert!(!reqs.is_empty(), "it is asked to help");
        let mut seen = std::collections::HashSet::new();
        assert!(reqs.iter().all(|r| seen.insert(*r)), "no block twice");
    }

    /// A commit that stores nothing gives the piece back to the picker.
    #[test]
    fn a_piece_that_was_not_stored_can_be_fetched_again() {
        let t = downloading(1, 16384);
        t.seed_only.store(true, Ordering::Relaxed);
        let disk = Arc::new(DiskManager::new(100));
        let picker = t.picker.get().unwrap();
        {
            let mut p = picker.lock().unwrap();
            p.start_piece(0, 16384, 16384, 1);
            p.receive_block(0, 0, &[0u8; 16384]);
        }
        let data = picker.lock().unwrap().take_piece_data(0).unwrap();
        assert!(picker.lock().unwrap().is_pending(0));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        assert!(!rt.block_on(commit_piece(&t, &disk, 0, data)));
        assert!(!picker.lock().unwrap().is_pending(0));
    }

    /// A piece that was in flight when the flag was set is not kept, and the
    /// refusal is not counted as a failing disk.
    #[test]
    fn a_seed_only_torrent_keeps_no_piece_that_arrives() {
        let t = downloading(4, 16384);
        t.seed_only.store(true, Ordering::Relaxed);
        let disk = Arc::new(DiskManager::new(100));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for _ in 0..(DISK_FAILURES_BEFORE_ERROR + 2) {
            assert!(!rt.block_on(commit_piece(&t, &disk, 0, vec![0u8; 16384])));
        }
        assert_eq!(t.disk_write_failures.load(Ordering::Relaxed), 0);
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Downloading as u8,
            "not parked in error for a refusal that is the user's"
        );
        assert!(!t.picker.get().unwrap().lock().unwrap().has_piece(0));
    }
}

#[cfg(test)]
mod endgame_tests {
    use super::*;
    use crate::torrent::meta::TorrentMeta;
    use std::path::PathBuf;

    /// ⭐ The bug this guards: `pick_piece` stops excluding pending pieces once
    /// sixteen or fewer remain -- endgame, and asking several PEERS for the same
    /// piece is the point of it. Asking the same peer twice is not, and
    /// `get_requests` looped until its pipeline was full of copies of the block
    /// it had just asked for.
    ///
    /// A one-piece torrent is permanently in endgame, which is what makes it
    /// the smallest case that shows this.
    #[test]
    fn endgame_does_not_make_one_peer_ask_itself_twice() {
        let t = Arc::new(TorrentState::new(
            TorrentMeta {
                info_hash: [3u8; 20],
                name: "t".into(),
                num_pieces: 1,
                piece_length: 16384,
                total_size: 1000,
                files: Vec::new(),
                trackers: Vec::new(),
                url_list: Vec::new(),
                private: false,
                multi_file: false,
                info_dict_len: 0,
                v2: false,
                renames: Default::default(),
            },
            PathBuf::from("/tmp"),
            false,
        ));
        t.status
            .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
        let mut dl = DownloadState::new(t, Arc::new(DiskManager::new(100)));
        dl.on_have_all();
        dl.on_unchoke();

        let reqs = dl.get_requests();
        assert_eq!(
            reqs.len(),
            1,
            "one piece of one short block, asked for once: {reqs:?}"
        );
        assert_eq!(
            reqs[0],
            (0, 0, 1000),
            "and at its real length, not a full block"
        );
    }

    /// The same, with room in the pipeline and several pieces: what goes out
    /// must carry no block twice.
    #[test]
    fn no_block_is_asked_for_twice_in_one_pipeline() {
        let t = Arc::new(TorrentState::new(
            TorrentMeta {
                info_hash: [3u8; 20],
                name: "t".into(),
                num_pieces: 4,
                piece_length: 32768, // two blocks each: eight in total, pipeline is 32
                total_size: 4 * 32768,
                files: Vec::new(),
                trackers: Vec::new(),
                url_list: Vec::new(),
                private: false,
                multi_file: false,
                info_dict_len: 0,
                v2: false,
                renames: Default::default(),
            },
            PathBuf::from("/tmp"),
            false,
        ));
        t.status
            .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
        let mut dl = DownloadState::new(t, Arc::new(DiskManager::new(100)));
        dl.on_have_all();
        dl.on_unchoke();

        let reqs = dl.get_requests();
        let mut seen = std::collections::HashSet::new();
        for r in &reqs {
            assert!(seen.insert(*r), "block {r:?} asked for twice in {reqs:?}");
        }
        assert!(
            reqs.len() <= 8,
            "four pieces of two blocks is eight, got {}",
            reqs.len()
        );
    }
}

#[cfg(test)]
mod disk_failure_tests {
    use super::*;
    use crate::torrent::meta::TorrentMeta;
    use std::path::PathBuf;

    /// A torrent with no piece hash table: every `write_piece` refuses before
    /// touching the filesystem, which is the failure path without needing a
    /// full disk to make one.
    fn unwritable() -> Arc<TorrentState> {
        let t = Arc::new(TorrentState::new(
            TorrentMeta {
                info_hash: [9u8; 20],
                name: "t".into(),
                num_pieces: 8,
                piece_length: 16384,
                total_size: 8 * 16384,
                files: Vec::new(),
                trackers: Vec::new(),
                url_list: Vec::new(),
                private: false,
                multi_file: false,
                info_dict_len: 0,
                v2: false,
                renames: Default::default(),
            },
            PathBuf::from("/tmp"),
            false,
        ));
        t.status
            .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
        t
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
    }

    /// One refusal is not a verdict: a seedbox that drains under pressure can
    /// refuse a write and accept the next one.
    #[test]
    fn a_single_write_failure_does_not_stop_the_torrent() {
        let t = unwritable();
        let disk = Arc::new(DiskManager::new(100));
        let ok = rt().block_on(commit_piece(&t, &disk, 0, vec![0u8; 16384]));
        assert!(!ok, "the write failed");
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Downloading as u8,
            "still going"
        );
        assert_eq!(t.disk_write_failures.load(Ordering::Relaxed), 1);
    }

    /// ⭐ The bug: a disk that cannot take the data used to make us fetch the
    /// same piece from the swarm forever, at full speed, with nothing to show
    /// for it. Past the threshold the torrent stops asking.
    #[test]
    fn a_disk_that_keeps_refusing_stops_the_torrent() {
        let t = unwritable();
        let disk = Arc::new(DiskManager::new(100));
        let rt = rt();
        for _ in 0..DISK_FAILURES_BEFORE_ERROR {
            rt.block_on(commit_piece(&t, &disk, 0, vec![0u8; 16384]));
        }
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Error as u8,
            "a torrent that cannot store what it fetches must stop fetching"
        );
        let msg = t.error_msg.lock().unwrap().clone();
        assert!(!msg.is_empty(), "and it says why, in the interface");
        assert!(msg.contains("cannot write"), "{msg}");
    }

    /// And stopping actually stops it: `get_requests` gates on the status, so
    /// this is the half that makes the loop end rather than merely be labelled.
    #[test]
    fn a_stopped_torrent_asks_for_no_more_pieces() {
        let t = unwritable();
        let disk = Arc::new(DiskManager::new(100));
        let rt = rt();
        let mut dl = DownloadState::new(t.clone(), disk.clone());
        dl.on_have_all();
        dl.on_unchoke();
        assert!(
            !dl.get_requests().is_empty(),
            "asking, before the disk gives up"
        );

        for _ in 0..DISK_FAILURES_BEFORE_ERROR {
            rt.block_on(commit_piece(&t, &disk, 0, vec![0u8; 16384]));
        }
        assert!(
            dl.get_requests().is_empty(),
            "the whole point: no more pieces are pulled off the swarm"
        );
    }

    /// Scattered failures must not accumulate into a stop. Only a run of them
    /// means the volume is gone.
    #[test]
    fn a_success_clears_what_came_before() {
        let t = unwritable();
        t.disk_write_failures.store(2, Ordering::Relaxed);
        // Simulate the reset a successful write performs.
        t.disk_write_failures.store(0, Ordering::Relaxed);
        let disk = Arc::new(DiskManager::new(100));
        rt().block_on(commit_piece(&t, &disk, 0, vec![0u8; 16384]));
        assert_eq!(
            t.disk_write_failures.load(Ordering::Relaxed),
            1,
            "counting starts again from the last success"
        );
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            TorrentStatus::Downloading as u8
        );
    }
}

#[cfg(test)]
mod release_tests {
    use super::*;
    use crate::torrent::meta::TorrentMeta;
    use std::collections::HashSet;
    use std::path::PathBuf;

    const PIECE: u32 = 4 * BLOCK_SIZE; // four blocks a piece

    fn torrent(num_pieces: u32, piece_length: u32) -> Arc<TorrentState> {
        let t = Arc::new(TorrentState::new(
            TorrentMeta {
                info_hash: [7u8; 20],
                name: "t".into(),
                num_pieces,
                piece_length,
                total_size: num_pieces as u64 * piece_length as u64,
                files: Vec::new(),
                trackers: Vec::new(),
                url_list: Vec::new(),
                private: false,
                multi_file: false,
                info_dict_len: 0,
                v2: false,
                renames: Default::default(),
            },
            PathBuf::from("/tmp"),
            false,
        ));
        t.status
            .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
        t
    }

    fn peer(t: &Arc<TorrentState>) -> DownloadState {
        let mut dl = DownloadState::new(t.clone(), Arc::new(DiskManager::new(4)));
        dl.on_have_all();
        dl.on_unchoke();
        dl
    }

    fn in_flight(t: &TorrentState) -> (usize, u64) {
        t.picker.get().unwrap().lock().unwrap().in_flight()
    }

    fn holds(t: &TorrentState, piece: u32, dl: &DownloadState) -> bool {
        t.picker
            .get()
            .unwrap()
            .lock()
            .unwrap()
            .holds(piece, dl.owner)
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    fn block() -> Vec<u8> {
        vec![0xA5; BLOCK_SIZE as usize]
    }

    /// Until its rate is measured, a peer earns a request per block it sends:
    /// one far away is not held to 32 for the whole first measure.
    #[test]
    fn the_window_opens_with_the_first_blocks() {
        let t = torrent(64, 4 << 20);
        let mut a = peer(&t);
        let now = Instant::now();
        let send = |a: &mut DownloadState, n: u32, at: Instant| {
            (0..n).for_each(|_| a.window.delivered(at));
        };
        send(&mut a, 32, now);
        assert_eq!(a.pipeline(), MAX_PIPELINE, "it never said it takes more");
        a.on_reqq(250);
        send(&mut a, 32, now);
        assert_eq!(a.pipeline(), 64, "twice as many after a round trip");
        send(&mut a, 1000, now);
        assert_eq!(a.pipeline(), 250, "no more than it takes");

        a_second(&mut a, now, 40);
        assert_eq!(a.pipeline(), 40, "its rate decides once measured");
        send(&mut a, 32, now);
        assert_eq!(a.pipeline(), 40);
    }

    /// Have the peer deliver `blocks` over a second, ending at `at`.
    fn a_second(dl: &mut DownloadState, at: Instant, blocks: u32) {
        dl.window.since = Some(at - Duration::from_secs(1));
        dl.window.blocks = blocks - 1;
        dl.window.delivered(at);
    }

    /// The window follows what the peer delivers, between the floor and what
    /// the peer said it takes, and comes back down with it.
    #[test]
    fn the_window_follows_the_peer_both_ways() {
        let t = torrent(64, 4 << 20);
        let mut a = peer(&t);
        let now = Instant::now();
        a_second(&mut a, now, 5000);
        assert_eq!(a.pipeline(), MAX_PIPELINE, "it never said it takes more");

        a.on_reqq(250);
        assert_eq!(a.pipeline(), MAX_PIPELINE, "nor has it shown it needs more");
        a_second(&mut a, now, 100);
        assert_eq!(a.pipeline(), 100);
        assert_eq!(a.get_requests().len(), 100);
        a_second(&mut a, now, 5000);
        assert_eq!(a.pipeline(), 250, "no more than it takes");
        a_second(&mut a, now, 5);
        assert_eq!(a.pipeline(), MAX_PIPELINE, "it slowed down");
        assert!(
            a.get_requests().is_empty(),
            "nothing more until it catches up"
        );

        a.on_reqq(u32::MAX);
        a_second(&mut a, now, 1_000_000);
        assert_eq!(a.pipeline(), MAX_WINDOW, "our own ceiling");
        a.on_reqq(10);
        assert_eq!(a.pipeline(), 10, "a peer that takes fewer gets fewer");
    }

    /// A peer that delivers fast enough and takes them is asked for 2000
    /// blocks at a time, 500 on an engine with little memory to download in.
    #[test]
    fn a_fast_peer_is_asked_for_2000_blocks_where_memory_allows() {
        const GIB: u64 = 1 << 30;
        for (budget, widest) in [
            (None, 2000),
            (Some(0), 2000),
            (Some(4 * GIB), 2000),
            (Some(2 * GIB), 2000),
            (Some(GIB), 500),
        ] {
            let t = torrent(64, 4 << 20);
            if let Some(budget) = budget {
                let mem = Arc::new(crate::torrent::piece_picker::PieceMem::default());
                mem.set_budget(budget);
                t.picker.get().unwrap().lock().unwrap().attach_mem(mem);
            }
            let mut a = peer(&t);
            a.on_reqq(2000);
            a_second(&mut a, Instant::now(), 1_000_000);
            assert_eq!(a.get_requests().len(), widest, "budget {budget:?}");
        }
    }

    /// However wide its window, a peer that sends nothing of what it is asked
    /// holds no more small pieces than before.
    #[test]
    fn a_wide_window_reserves_no_more_small_pieces() {
        for piece in [BLOCK_SIZE, 4 * BLOCK_SIZE] {
            let t = torrent(4096, piece);
            let mut a = peer(&t);
            a.on_reqq(u32::MAX);
            a_second(&mut a, Instant::now(), 1_000_000);
            a.get_requests();
            assert_eq!(in_flight(&t).0, 32, "{piece} byte pieces, never sent");
            let held = drain_with_refused_blocks(&mut a, &t);
            assert_eq!(held, 32, "{piece} byte pieces, sent empty");
        }
    }

    /// A block that was not asked for, or that we had, earns nothing.
    #[test]
    fn a_block_we_did_not_need_does_not_widen_the_window() {
        let t = torrent(64, 4 << 20);
        let mut a = peer(&t);
        a.on_reqq(500);
        let p = a.get_requests()[0].0;
        rt().block_on(a.on_piece(p, 0, &block()));
        assert_eq!(a.window.blocks, 1);
        rt().block_on(a.on_piece(p, 0, &block()));
        rt().block_on(a.on_piece((p + 1) % 64, 0, &block()));
        assert_eq!(a.window.blocks, 1);
    }

    /// In the endgame every block asked ahead may come twice: a fast peer
    /// joining a piece others are fetching is asked no more than before.
    #[test]
    fn a_shared_piece_is_not_asked_far_ahead() {
        let t = torrent(1, 8 << 20);
        let mut a = peer(&t);
        a.on_reqq(500);
        a_second(&mut a, Instant::now(), 5000);
        assert_eq!(a.get_requests().len(), 500, "its own piece");

        let mut b = peer(&t);
        b.on_reqq(500);
        a_second(&mut b, Instant::now(), 5000);
        let asked = b.get_requests().len();
        assert!(asked > 0, "it does join");
        assert_eq!(asked, MAX_PIPELINE);
    }

    /// ⭐ A choke gives back the pieces this peer sent nothing of, keeps the
    /// one it was delivering, and does not touch another peer's.
    #[test]
    fn a_choke_frees_the_untouched_pieces_and_only_this_peers() {
        let t = torrent(64, PIECE);
        let mut a = peer(&t);
        let mut b = peer(&t);
        let ra = a.get_requests();
        assert_eq!(ra.len(), MAX_PIPELINE);
        let a_pieces: HashSet<u32> = ra.iter().map(|r| r.0).collect();
        assert_eq!(a_pieces.len(), 8, "32 blocks of four-block pieces");
        let rb = b.get_requests();
        let b_pieces: HashSet<u32> = rb.iter().map(|r| r.0).collect();
        assert!(a_pieces.is_disjoint(&b_pieces));
        assert_eq!(in_flight(&t), (16, 0), "sixteen reserved, not a byte held");

        let first = ra[0].0;
        rt().block_on(a.on_piece(first, 0, &block()));
        assert_eq!(in_flight(&t), (16, BLOCK_SIZE as u64), "one block held");

        a.on_choke();
        assert_eq!(
            in_flight(&t),
            (9, BLOCK_SIZE as u64),
            "A's seven untouched pieces went back"
        );
        assert!(holds(&t, first, &a), "the piece A was delivering stays A's");
        for p in &b_pieces {
            assert!(holds(&t, *p, &b), "B's piece {p} is B's business");
        }

        // After the unchoke the voided requests of the kept piece go first,
        // and the block already in is not asked again.
        a.on_unchoke();
        let again = a.get_requests();
        assert_eq!(
            &again[..3],
            &[
                (first, BLOCK_SIZE, BLOCK_SIZE),
                (first, 2 * BLOCK_SIZE, BLOCK_SIZE),
                (first, 3 * BLOCK_SIZE, BLOCK_SIZE)
            ],
            "the rest of the piece, first: {again:?}"
        );
        assert!(!again.contains(&(first, 0, BLOCK_SIZE)));
    }

    /// ⭐ The production leak: a peer that stays connected and stops sending
    /// kept its pieces for the life of the connection. Past the stall delay
    /// they go back, received blocks included; a block that turns up later
    /// is dropped and costs nothing.
    #[test]
    fn a_piece_with_no_new_block_for_the_delay_is_given_back() {
        let t = torrent(64, PIECE);
        let mut a = peer(&t);
        let reqs = a.get_requests();
        let p = reqs[0].0;
        rt().block_on(a.on_piece(p, 0, &block()));
        let now = Instant::now();
        assert!(
            a.release_stalled(now + PIECE_STALL_TIMEOUT / 2).is_empty(),
            "not yet"
        );
        assert_eq!(in_flight(&t).0, 8);

        let cancels = a.release_stalled(now + PIECE_STALL_TIMEOUT + Duration::from_secs(1));
        assert_eq!(
            cancels.len(),
            MAX_PIPELINE - 1,
            "every request still on the wire is withdrawn"
        );
        assert_eq!(
            in_flight(&t),
            (0, 0),
            "the partial piece went too, blocks and all"
        );
        assert!(!a.has_started());

        // The late block: no panic, no piece, no byte held.
        assert_eq!(rt().block_on(a.on_piece(p, BLOCK_SIZE, &block())), None);
        assert_eq!(in_flight(&t), (0, 0));
        // And the peer can start afresh.
        assert!(!a.get_requests().is_empty());
    }

    /// A block this peer already sent is not progress: re-sending it must not
    /// keep the piece (and its share of the engine's download memory) alive
    /// past the stall delay.
    #[test]
    fn a_duplicate_block_does_not_restart_the_stall_clock() {
        let t = torrent(64, PIECE);
        let mut a = peer(&t);
        let start = Instant::now();
        let reqs = a.get_requests();
        let p = reqs[0].0;
        rt().block_on(a.on_piece(p, 0, &block()));
        std::thread::sleep(Duration::from_millis(300));
        // The same block again, much later.
        rt().block_on(a.on_piece(p, 0, &block()));
        std::thread::sleep(Duration::from_millis(300));
        // Counted from the genuine block (~0 s) the delay has run out here;
        // counted from the duplicate (~0.3 s) it would not have.
        let cancels = a.release_stalled(start + PIECE_STALL_TIMEOUT + Duration::from_millis(200));
        assert!(!cancels.is_empty());
        assert_eq!(in_flight(&t), (0, 0), "the duplicate kept the piece alive");
    }

    /// Answer every request with a refused (empty) block until the session
    /// asks for nothing more; returns how many pieces it holds.
    fn drain_with_refused_blocks(a: &mut DownloadState, t: &Arc<TorrentState>) -> usize {
        for _ in 0..1000 {
            let reqs = a.get_requests();
            if reqs.is_empty() {
                break;
            }
            for (i, b, _) in reqs {
                rt().block_on(a.on_piece(i, b, &[]));
            }
        }
        in_flight(t).0
    }

    /// One peer cannot reserve more than a share of the engine's download
    /// memory, so another torrent of the engine keeps starting pieces.
    #[test]
    fn one_session_cannot_reserve_the_whole_engine_budget() {
        let mem = Arc::new(crate::torrent::piece_picker::PieceMem::default());
        mem.set_budget(40 * PIECE as u64);
        let attach = |t: &Arc<TorrentState>| {
            t.picker
                .get()
                .unwrap()
                .lock()
                .unwrap()
                .attach_mem(mem.clone())
        };
        let ta = torrent(128, PIECE);
        attach(&ta);
        let tb = torrent(128, PIECE);
        attach(&tb);
        let mut a = peer(&ta);
        let held = drain_with_refused_blocks(&mut a, &ta);
        assert!(
            mem.committed() <= mem.budget() / 2,
            "one session reserved {held} pieces: {} of {} bytes",
            mem.committed(),
            mem.budget()
        );
        let mut b = peer(&tb);
        assert!(!b.get_requests().is_empty(), "the other torrent is starved");
    }

    /// With no engine budget, one session still holds a bounded number of
    /// pieces, not every piece of the torrent.
    #[test]
    fn one_session_cannot_reserve_every_piece_of_a_torrent() {
        let t = torrent(200, PIECE);
        let mut a = peer(&t);
        let held = drain_with_refused_blocks(&mut a, &t);
        assert!(
            held <= MAX_STARTED_PIECES,
            "one session holds {held} of 200 pieces"
        );
        assert!(held > 0);
    }

    /// An honest peer is not held back by the cap: it gets a full pipeline.
    #[test]
    fn the_cap_leaves_an_honest_pipeline_full() {
        let mem = Arc::new(crate::torrent::piece_picker::PieceMem::default());
        mem.set_budget(40 * PIECE as u64);
        let t = torrent(128, PIECE);
        t.picker.get().unwrap().lock().unwrap().attach_mem(mem);
        let mut a = peer(&t);
        assert_eq!(a.get_requests().len(), MAX_PIPELINE);
    }

    const MIB2: u32 = 128 * BLOCK_SIZE;

    fn budgeted(t: &Arc<TorrentState>, mem: &Arc<piece_picker::PieceMem>) {
        let picker = t.picker.get().unwrap();
        picker.lock().unwrap().attach_mem(mem.clone());
    }

    fn peer_at(t: &Arc<TorrentState>, ip: &str) -> DownloadState {
        let mut dl = peer(t);
        dl.set_addr(ip.parse().unwrap());
        dl
    }

    /// A block that is not the one asked for answers nothing: the request
    /// stays on the wire, so a peer that sends such blocks is asked for no
    /// further piece, and four of them leave the budget to other torrents.
    #[test]
    fn refused_blocks_do_not_reserve_the_budget() {
        let mem = Arc::new(piece_picker::PieceMem::default());
        mem.set_budget(64 * MIB2 as u64);
        let (ta, tb) = (torrent(400, MIB2), torrent(8, MIB2));
        budgeted(&ta, &mem);
        budgeted(&tb, &mem);
        let mut held: Vec<_> = (1..=4)
            .map(|n| peer_at(&ta, &format!("192.0.2.{n}")))
            .collect();
        for a in &mut held {
            drain_with_refused_blocks(a, &ta);
        }
        // Then a block for each piece now and again, for ten minutes.
        let rt = rt();
        for round in 0..5u32 {
            for a in &mut held {
                let pieces: Vec<u32> = a.started.keys().copied().collect();
                for p in pieces {
                    rt.block_on(a.on_piece(p, round * BLOCK_SIZE, &block()));
                }
                assert!(a
                    .release_stalled(Instant::now() + Duration::from_secs(119))
                    .is_empty());
            }
        }
        let got = tb
            .picker
            .get()
            .unwrap()
            .lock()
            .unwrap()
            .start_piece_within_budget(0, MIB2, BLOCK_SIZE, piece_picker::new_owner());
        assert!(
            got.is_some(),
            "four peers hold {} of {} bytes",
            mem.committed(),
            mem.budget()
        );
    }

    /// However many connections one source opens, on however many torrents,
    /// a peer from elsewhere can still start a piece.
    #[test]
    fn one_source_leaves_download_memory_to_the_others() {
        for many in [
            (|_| "192.0.2.50".to_string()) as fn(u32) -> String,
            // One IPv6 allocation, an address of another /64 each time.
            |n: u32| format!("2001:db8:5:{n:x}::1"),
        ] {
            let mem = Arc::new(piece_picker::PieceMem::default());
            mem.set_budget(64 * MIB2 as u64);
            let ts = [torrent(400, MIB2), torrent(400, MIB2)];
            let tb = torrent(8, MIB2);
            for t in ts.iter().chain([&tb]) {
                budgeted(t, &mem);
            }
            let _held: Vec<_> = (0..200u32)
                .map(|n| {
                    let mut a = peer_at(&ts[n as usize % 2], &many(n));
                    a.get_requests();
                    a
                })
                .collect();
            let mut b = peer_at(&tb, "198.51.100.9");
            assert!(
                !b.get_requests().is_empty(),
                "{} holds {} of {} bytes",
                many(1),
                mem.committed(),
                mem.budget()
            );
        }
    }

    /// A source alone goes well past the share it is sure of, and one that is
    /// done gives back all it was charged.
    #[test]
    fn a_source_alone_uses_three_quarters_of_the_budget() {
        let mem = Arc::new(piece_picker::PieceMem::default());
        mem.set_budget(64 * MIB2 as u64);
        let t = torrent(400, MIB2);
        budgeted(&t, &mem);
        let open = || -> Vec<_> {
            (0..100)
                .map(|_| {
                    let mut a = peer_at(&t, "192.0.2.51");
                    a.get_requests();
                    a
                })
                .collect()
        };
        for _ in 0..2 {
            let held = open();
            assert_eq!(mem.committed(), 48 * MIB2 as u64);
            drop(held);
            assert_eq!(mem.committed(), 0);
        }
        // An address many peers may share has no share of its own.
        let _held: Vec<_> = (0..100)
            .map(|_| {
                let mut a = peer_at(&t, "172.17.0.1");
                a.get_requests();
                a
            })
            .collect();
        assert_eq!(mem.committed(), mem.budget());
    }

    /// A message from a peer the budget holds back does not walk the pieces
    /// again while nothing has changed; memory given back is seen at once.
    #[test]
    fn a_session_held_back_by_the_budget_does_not_walk_at_each_message() {
        let mem = Arc::new(piece_picker::PieceMem::default());
        mem.set_budget(PIECE as u64);
        let t = torrent(4096, PIECE);
        budgeted(&t, &mem);
        let spent = mem.hold_write(PIECE as u64);
        let mut a = peer(&t);
        for _ in 0..1000 {
            assert!(a.get_requests().is_empty());
            assert!(a.held_back_by().is_some(), "it waits for memory");
        }
        let scans = {
            let p = t.picker.get().unwrap().lock().unwrap();
            p.scans.load(Ordering::Relaxed)
        };
        assert!(scans <= 2, "{scans} walks for 1000 messages");
        drop(spent);
        assert!(!a.get_requests().is_empty(), "memory came back");
    }

    /// The last piece, held by four peers that send none of it: once it is
    /// taken back from them they are not given it again before others.
    #[test]
    fn a_piece_taken_back_for_a_stall_goes_to_another_peer() {
        let t = torrent(1, 16 * BLOCK_SIZE);
        let mut held: Vec<_> = (0..4).map(|_| peer(&t)).collect();
        for a in &mut held {
            assert!(!a.get_requests().is_empty());
        }
        let mut e = peer(&t);
        assert!(e.get_requests().is_empty(), "four fetchers already");
        let later = Instant::now() + PIECE_STALL_TIMEOUT + Duration::from_secs(1);
        for a in &mut held {
            a.release_stalled(later);
            a.get_requests();
        }
        assert!(!e.get_requests().is_empty(), "the four took it again");
    }

    /// Four slow peers on the last piece do not keep it from one that would
    /// bring it sooner than they do together; from one no faster, they do.
    #[test]
    fn slow_fetchers_do_not_keep_the_last_piece_from_a_fast_peer() {
        let t = torrent(1, 64 * BLOCK_SIZE);
        let at_rate = |blocks_a_second: u32| {
            let mut a = peer(&t);
            a.on_reqq(500);
            let now = Instant::now();
            (1..blocks_a_second / 2).for_each(|_| a.window.delivered(now));
            a.window.delivered(now + Duration::from_millis(500));
            a
        };
        let mut held: Vec<_> = (0..4).map(|_| at_rate(20)).collect();
        for a in &mut held {
            assert!(!a.get_requests().is_empty());
        }
        assert!(at_rate(20).get_requests().is_empty(), "a fifth slow one");
        assert!(peer(&t).get_requests().is_empty(), "one not measured yet");
        // Between two bursts, then after a while with nothing to send.
        let fast = || {
            let mut a = at_rate(3000);
            let now = Instant::now();
            a.window.delivered(now + Duration::from_secs(1));
            a.window.delivered(now + Duration::from_secs(9));
            a
        };
        let mut first = fast();
        assert!(!first.get_requests().is_empty(), "a fast one is asked");
        assert!(
            fast().get_requests().is_empty(),
            "and no second one: it would bring the same blocks twice"
        );
        assert!(held.iter().all(|a| holds(&t, 0, a)), "nobody lost it");
    }

    /// The same with four peers that send a block of it now and again, which
    /// is never a stall: they do not count against the limit of fetchers.
    #[test]
    fn four_crawling_fetchers_do_not_keep_the_last_piece() {
        let t = torrent(1, 64 * BLOCK_SIZE);
        let mut held: Vec<_> = (0..4).map(|_| peer(&t)).collect();
        for a in &mut held {
            a.get_requests();
        }
        let (rt, picker) = (rt(), t.picker.get().unwrap());
        for round in 0..5u32 {
            picker
                .lock()
                .unwrap()
                .age_fetch(0, Duration::from_secs(100));
            for (n, a) in held.iter_mut().enumerate() {
                rt.block_on(a.on_piece(0, (round * 4 + n as u32) * BLOCK_SIZE, &block()));
            }
        }
        let mut e = peer(&t);
        assert_eq!(
            e.get_requests().len(),
            MAX_PIPELINE,
            "a fifth peer is asked for what is missing"
        );
        assert!(held.iter().all(|a| holds(&t, 0, a)), "nobody lost it");
    }

    /// A piece on parole has one fetcher. One that sends a block now and
    /// again gives way to another peer, which fetches the piece whole.
    #[test]
    fn a_crawling_fetcher_does_not_keep_a_piece_on_parole() {
        let t = torrent(1, 64 * BLOCK_SIZE);
        let picker = t.picker.get().unwrap();
        picker.lock().unwrap().put_on_parole(0);
        let mut a = peer(&t);
        a.get_requests();
        let mut b = peer(&t);
        assert!(b.get_requests().is_empty(), "one fetcher at a time");
        let rt = rt();
        for round in 0..5u32 {
            picker
                .lock()
                .unwrap()
                .age_fetch(0, Duration::from_secs(100));
            rt.block_on(a.on_piece(0, round * BLOCK_SIZE, &block()));
        }
        assert_eq!(b.get_requests().len(), MAX_PIPELINE, "B takes over");
        assert!(holds(&t, 0, &b) && !holds(&t, 0, &a), "still one fetcher");
        assert_eq!(in_flight(&t), (1, 0), "nothing kept of what A sent");
    }

    /// Where every peer is slow, each in turn is given longer than the last on a
    /// piece on parole, so that one of them finishes it.
    #[test]
    fn slow_fetchers_of_a_piece_on_parole_get_longer_each_time() {
        let t = torrent(1, 64 * BLOCK_SIZE);
        let picker = t.picker.get().unwrap();
        picker.lock().unwrap().put_on_parole(0);
        let mut turn = peer(&t);
        turn.get_requests();
        for grace in [120, 240, 480] {
            rt().block_on(turn.on_piece(0, 0, &block()));
            let age = |s| {
                let mut p = picker.lock().unwrap();
                p.age_fetch(0, Duration::from_secs(s));
            };
            let mut next = peer(&t);
            age(grace - 1);
            assert!(next.get_requests().is_empty(), "before {grace} s");
            age(1);
            assert!(!next.get_requests().is_empty(), "after {grace} s");
            turn = next;
        }
    }

    /// Fetchers that are slow because our own download cap holds their requests
    /// back do not crawl: no further peer is asked for the same blocks.
    #[test]
    fn a_fetcher_held_back_by_our_own_cap_does_not_crawl() {
        for parole in [false, true] {
            let t = torrent(1, 64 * BLOCK_SIZE);
            let picker = t.picker.get().unwrap();
            if parole {
                picker.lock().unwrap().put_on_parole(0);
            }
            let mut held: Vec<_> = (0..if parole { 1 } else { 4 }).map(|_| peer(&t)).collect();
            for a in &mut held {
                let mut room = 1;
                let asked = a.get_requests_gated(|_| {
                    room -= 1;
                    room >= 0
                });
                assert_eq!(asked.len(), 1);
            }
            // One block in, so that a piece on parole is not merely idle.
            rt().block_on(held[0].on_piece(0, 0, &block()));
            let age = Duration::from_secs(121);
            picker.lock().unwrap().age_fetch(0, age);
            for a in &mut held {
                assert!(a.get_requests_gated(|_| false).is_empty());
            }
            assert!(peer(&t).get_requests().is_empty(), "parole {parole}");
            // Without the cap in the way, the same rate is a crawl.
            picker.lock().unwrap().age_fetch(0, age);
            assert!(!peer(&t).get_requests().is_empty(), "parole {parole}");
        }
    }

    /// What was "nothing to ask" in the endgame is looked at again with time:
    /// the fetchers it was full of may have turned out to crawl.
    #[test]
    fn a_full_piece_is_looked_at_again_once_its_fetchers_crawl() {
        let t = torrent(1, 64 * BLOCK_SIZE);
        let mut held: Vec<_> = (0..4).map(|_| peer(&t)).collect();
        for a in &mut held {
            a.get_requests();
        }
        let mut e = peer(&t);
        assert!(e.get_requests().is_empty(), "four fetchers already");
        let picker = t.picker.get().unwrap();
        picker
            .lock()
            .unwrap()
            .age_fetch(0, Duration::from_secs(121));
        assert!(e.get_requests().is_empty(), "looked at a moment ago");
        e.empty_pick_at -= ENDGAME_RECHECK;
        assert!(!e.get_requests().is_empty());
    }

    /// A paused torrent asks for nothing new; the stall delay is what lets
    /// the pieces it was fetching go.
    #[test]
    fn a_paused_torrents_pieces_still_go_after_the_delay() {
        let t = torrent(64, PIECE);
        let mut a = peer(&t);
        a.get_requests();
        t.is_paused.store(true, Ordering::Relaxed);
        a.release_stalled(Instant::now() + PIECE_STALL_TIMEOUT + Duration::from_secs(1));
        assert_eq!(in_flight(&t), (0, 0));
    }

    /// BEP 6: a rejected request gives the piece back; a Reject for a request
    /// that is not on the wire changes nothing.
    #[test]
    fn a_reject_gives_the_piece_back() {
        let t = torrent(64, PIECE);
        let mut a = peer(&t);
        let reqs = a.get_requests();
        a.on_reject(999, 0, BLOCK_SIZE);
        assert_eq!(in_flight(&t).0, 8);
        let (p, begin, len) = reqs[1];
        a.on_reject(p, begin, len);
        assert_eq!(in_flight(&t).0, 7);
        assert!(!holds(&t, p, &a));
        // The rejects a fast peer sends after a choke are for requests the
        // choke already voided: they do not cost the piece being delivered.
        let q = reqs[8].0;
        rt().block_on(a.on_piece(q, 0, &block()));
        a.on_choke();
        a.on_reject(q, BLOCK_SIZE, BLOCK_SIZE);
        assert!(holds(&t, q, &a));
    }

    /// Under a download cap, a peer is asked for blocks and lets them go by
    /// `lose`: the next block another peer is asked for does not pay for them.
    /// 64 KiB/s: a burst of two blocks, then one every quarter of a second.
    fn lost_requests_cost_nobody(lose: impl FnOnce(&mut DownloadState, &[(u32, u32, u32)])) {
        use crate::torrent::ratelimit::{Admit, Dir, EngineRates, Gate};
        let t = torrent(64, PIECE);
        let rates = Arc::new(EngineRates::default());
        rates.engine.down.set_rate(64 * 1024);
        assert!(t.rates.set(rates).is_ok());

        let mut a = peer(&t);
        let mut gate = Gate::default();
        let asked = a.get_requests_gated(|len| {
            gate.admit(len as u64, &t.rate_chain(Dir::Down)) == Admit::Now
        });
        assert!(asked.len() >= 2, "the burst went out: {asked:?}");
        lose(&mut a, &asked);

        assert_eq!(
            Gate::default().admit(BLOCK_SIZE as u64, &t.rate_chain(Dir::Down)),
            Admit::Now,
            "another peer waits for bytes that will never come"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_choke_gives_its_bytes_back_to_the_cap() {
        lost_requests_cost_nobody(|a, _| a.on_choke());
    }

    #[tokio::test(start_paused = true)]
    async fn a_reject_gives_its_bytes_back_to_the_cap() {
        lost_requests_cost_nobody(|a, asked| {
            for r in asked {
                a.on_reject(r.0, r.1, r.2);
            }
        });
    }

    /// The Reject a peer may send behind `lt_donthave` finds nothing left to
    /// give back: the bytes are not returned twice.
    #[tokio::test(start_paused = true)]
    async fn a_lost_piece_gives_its_bytes_back_to_the_cap() {
        lost_requests_cost_nobody(|a, asked| {
            for r in asked {
                a.on_dont_have(r.0);
            }
            assert!(a.inflight.is_empty(), "{:?}", a.inflight);
            for r in asked {
                a.on_reject(r.0, r.1, r.2);
            }
        });
    }

    #[tokio::test(start_paused = true)]
    async fn a_disconnect_gives_its_bytes_back_to_the_cap() {
        lost_requests_cost_nobody(|a, _| a.on_disconnect());
    }

    #[tokio::test(start_paused = true)]
    async fn a_stall_gives_its_bytes_back_to_the_cap() {
        lost_requests_cost_nobody(|a, _| {
            assert!(!a
                .release_stalled(Instant::now() + PIECE_STALL_TIMEOUT)
                .is_empty());
        });
    }

    /// ⭐ Endgame: two peers on the same last piece. Each block is stored once,
    /// the piece is handed to the disk once, and nothing is left behind.
    #[test]
    fn endgame_two_peers_one_piece_one_write_nothing_left() {
        // A one-piece torrent is always in endgame. No piece hashes: the write
        // fails, which counts it -- the count IS the number of writes.
        let t = torrent(1, 2 * BLOCK_SIZE);
        let mut a = peer(&t);
        let mut b = peer(&t);
        assert_eq!(a.get_requests().len(), 2);
        assert_eq!(b.get_requests().len(), 2, "B joins the same piece");
        assert_eq!(in_flight(&t).0, 1, "one piece, two owners");
        let rt = rt();
        rt.block_on(a.on_piece(0, 0, &block()));
        rt.block_on(b.on_piece(0, 0, &block())); // duplicate
        assert_eq!(
            in_flight(&t),
            (1, BLOCK_SIZE as u64),
            "a duplicate is not stored twice"
        );
        rt.block_on(b.on_piece(0, BLOCK_SIZE, &block()));
        rt.block_on(a.on_piece(0, BLOCK_SIZE, &block()));
        assert_eq!(
            t.disk_write_failures.load(Ordering::Relaxed),
            1,
            "one write, not two"
        );
        assert_eq!(in_flight(&t), (0, 0));
        drop(a);
        drop(b);
        assert_eq!(in_flight(&t), (0, 0));
    }

    /// Disconnect and drop free what a peer held, whatever it had received.
    #[test]
    fn disconnect_and_drop_always_free() {
        let t = torrent(64, PIECE);
        let mut a = peer(&t);
        let mut b = peer(&t);
        let ra = a.get_requests();
        b.get_requests();
        rt().block_on(a.on_piece(ra[0].0, 0, &block()));
        a.on_disconnect();
        a.on_disconnect();
        assert_eq!(in_flight(&t), (8, 0), "only B's eight left");
        drop(b);
        assert_eq!(in_flight(&t), (0, 0));
    }

    /// The memory a piece costs follows the blocks received, on the engine's
    /// counters too.
    #[test]
    fn the_engine_counters_follow_the_blocks() {
        let t = torrent(64, PIECE);
        let mem = Arc::new(crate::torrent::piece_picker::PieceMem::default());
        t.picker
            .get()
            .unwrap()
            .lock()
            .unwrap()
            .attach_mem(mem.clone());
        let mut a = peer(&t);
        let reqs = a.get_requests();
        assert_eq!((mem.pieces(), mem.bytes()), (8, 0));
        let rt = rt();
        for r in reqs.iter().take(3) {
            rt.block_on(a.on_piece(r.0, r.1, &block()));
        }
        assert_eq!(mem.bytes(), 3 * BLOCK_SIZE as u64);
        drop(a);
        assert_eq!((mem.pieces(), mem.bytes()), (0, 0));
    }

    /// Sessions of DIFFERENT torrents start pieces at the same moment on one
    /// engine's budget, each under its own picker lock. The budget is checked
    /// and spent in one step, so what they hold together never passes it.
    #[test]
    fn sessions_of_different_torrents_starting_pieces_together_stay_within_the_budget() {
        use std::sync::Barrier;
        const SESSIONS: usize = 8;
        let budget = 2 * PIECE as u64;
        let mut worst = 0;
        for _ in 0..200 {
            let mem = Arc::new(crate::torrent::piece_picker::PieceMem::default());
            mem.set_budget(budget);
            let ready = Arc::new(Barrier::new(SESSIONS));
            let fired = Arc::new(Barrier::new(SESSIONS));
            let handles: Vec<_> = (0..SESSIONS)
                .map(|_| {
                    let (mem, ready, fired) = (mem.clone(), ready.clone(), fired.clone());
                    std::thread::spawn(move || {
                        let t = torrent(64, PIECE);
                        t.picker
                            .get()
                            .unwrap()
                            .lock()
                            .unwrap()
                            .attach_mem(mem.clone());
                        let mut dl = peer(&t);
                        ready.wait();
                        let _ = dl.get_requests();
                        fired.wait();
                        mem.committed()
                    })
                })
                .collect();
            for h in handles {
                worst = worst.max(h.join().unwrap());
            }
        }
        assert!(
            worst <= budget,
            "the sessions committed {worst} bytes on a budget of {budget}"
        );
    }
}

#[cfg(test)]
mod poison_tests {
    use super::*;
    use crate::torrent::meta::TorrentMeta;
    use sha1::{Digest, Sha1};
    use std::path::PathBuf;

    const PIECE: u32 = 2 * BLOCK_SIZE;

    fn good() -> Vec<u8> {
        vec![0x5A; PIECE as usize]
    }

    /// A torrent whose every piece is `good()`, its hash table in the store,
    /// so a wrong piece fails its hash rather than the write.
    fn torrent(num_pieces: u32) -> Arc<TorrentState> {
        torrent_of(num_pieces, PIECE)
    }

    fn torrent_of(num_pieces: u32, piece_length: u32) -> Arc<TorrentState> {
        let t = Arc::new(TorrentState::new(
            TorrentMeta {
                info_hash: [5u8; 20],
                name: "t".into(),
                num_pieces,
                piece_length,
                total_size: num_pieces as u64 * piece_length as u64,
                files: Vec::new(),
                trackers: Vec::new(),
                url_list: Vec::new(),
                private: false,
                multi_file: false,
                info_dict_len: 0,
                v2: false,
                renames: Default::default(),
            },
            PathBuf::from("/nonexistent"),
            false,
        ));
        t.status
            .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
        let h = Sha1::digest(vec![0x5A; piece_length as usize]);
        let mut blob = format!("d4:infod6:pieces{}:", num_pieces * 20).into_bytes();
        for _ in 0..num_pieces {
            blob.extend_from_slice(&h);
        }
        blob.extend_from_slice(b"ee");
        t.blob_source
            .set(Arc::new(move |_: &str| Some(blob.clone())))
            .ok();
        t
    }

    fn peer(t: &Arc<TorrentState>) -> DownloadState {
        let mut dl = DownloadState::new(t.clone(), Arc::new(DiskManager::new(4)));
        dl.on_have_all();
        dl.on_unchoke();
        dl
    }

    fn in_flight(t: &TorrentState) -> (usize, u64) {
        t.picker.get().unwrap().lock().unwrap().in_flight()
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    /// The last pieces of a torrent written at the same moment finish it once:
    /// a completion reported twice would run its workflows twice.
    #[test]
    fn last_pieces_written_together_complete_the_torrent_once() {
        use std::sync::Barrier;
        const PIECES: u32 = 8;
        for round in 0..2000 {
            let t = torrent(PIECES);
            let (tx, mut completions) = tokio::sync::mpsc::unbounded_channel();
            assert!(t.completed_tx.set(tx).is_ok());
            let together = Barrier::new(PIECES as usize);
            std::thread::scope(|s| {
                for i in 0..PIECES {
                    let (t, together) = (&t, &together);
                    s.spawn(move || {
                        let (rt, disk) = (rt(), Arc::new(DiskManager::new(4)));
                        together.wait();
                        assert!(rt.block_on(commit_piece(t, &disk, i, good())));
                    });
                }
            });
            assert!(completions.try_recv().is_ok(), "round {round}: not told");
            assert!(completions.try_recv().is_err(), "round {round}: told twice");
        }
    }

    /// ⭐ A torrent whose only seeder is one address downloads whole and at
    /// full pipeline, over one connection or several, on a budget of any size.
    #[test]
    fn a_single_address_seeds_a_whole_torrent_at_full_pipeline() {
        const PIECES: u32 = 256;
        for (sessions, budget_pieces) in [(1usize, 64u64), (4, 128), (1, 1), (6, 2)] {
            let t = torrent(PIECES);
            let mem = Arc::new(piece_picker::PieceMem::default());
            mem.set_budget(budget_pieces * PIECE as u64);
            let picker = t.picker.get().unwrap();
            picker.lock().unwrap().attach_mem(mem.clone());
            let mut peers: Vec<_> = (0..sessions)
                .map(|_| {
                    let mut dl = peer(&t);
                    dl.set_addr("192.0.2.77".parse().unwrap());
                    dl
                })
                .collect();
            let (rt, block) = (rt(), vec![0x5A; BLOCK_SIZE as usize]);
            let mut rounds = 0;
            while !picker.lock().unwrap().is_complete() {
                rounds += 1;
                assert!(rounds <= PIECES * 2, "stuck: {sessions} on {budget_pieces}");
                let asked: Vec<_> = peers.iter_mut().map(|p| p.get_requests()).collect();
                for (p, reqs) in peers.iter_mut().zip(asked) {
                    for (i, b, _) in reqs {
                        rt.block_on(p.on_piece(i, b, &block));
                    }
                }
            }
            if budget_pieces >= 64 {
                let full = PIECES * 2 / (MAX_PIPELINE as u32 * sessions as u32);
                assert_eq!(rounds, full, "{sessions} sessions: pipeline not full");
            }
            assert_eq!(mem.committed(), 0);
        }
    }

    /// ⭐ A lone peer fast enough to be asked for 2000 blocks drops at once to
    /// three a second. It cannot answer them before the stall delay: pieces at
    /// the end of its queue are taken back while it still sends. The download
    /// must finish all the same, with next to nothing fetched twice.
    #[test]
    fn a_fast_peer_that_turns_slow_still_finishes() {
        const PIECES: u32 = 48;
        const BLOCKS: u32 = PIECES * 64;
        let t = torrent_of(PIECES, 64 * BLOCK_SIZE);
        let picker = t.picker.get().unwrap();
        let mut a = peer(&t);
        a.on_reqq(2000);
        a.window.size = 2000;
        let mut wire: VecDeque<_> = a.get_requests().into();
        assert_eq!(wire.len(), 2000);

        let step = Duration::from_millis(333);
        let (rt, block) = (rt(), vec![0x5A; BLOCK_SIZE as usize]);
        let (mut sent, mut taken_back) = (0u32, 0usize);
        while !picker.lock().unwrap().is_complete() {
            // The clock is moved by ageing what the session remembers.
            for s in a.started.values_mut() {
                s.since -= step;
            }
            a.window.since = a.window.since.map(|t| t - step);
            for (_, until) in &mut a.cooling {
                *until -= step;
            }
            a.empty_pick_at -= step;
            for p in a.started.keys() {
                picker.lock().unwrap().age_fetch(*p, step);
            }
            if let Some((i, b, _)) = wire.pop_front() {
                sent += 1;
                rt.block_on(a.on_piece(i, b, &block));
            }
            let cancels = a.release_stalled(Instant::now());
            taken_back += cancels.len();
            wire.retain(|r| !cancels.contains(r));
            wire.extend(a.get_requests());
            assert!(sent < 2 * BLOCKS, "the same pieces go round");
        }
        assert!(taken_back > 0, "the case this test is about did not happen");
        assert!(sent <= BLOCKS + 64, "{sent} blocks sent for {BLOCKS}");
    }

    /// A task that panicked holding the picker poisons it. The destructor of
    /// a session must still go through: a second panic while unwinding would
    /// abort the process.
    #[test]
    fn dropping_a_peer_survives_a_poisoned_picker() {
        let t = torrent(1);
        let mut a = peer(&t);
        assert_eq!(a.get_requests().len(), 2);
        let t2 = t.clone();
        let died = std::thread::spawn(move || {
            let _held = t2.picker.get().unwrap().lock().unwrap();
            panic!("a task died holding the picker");
        })
        .join();
        assert!(died.is_err());
        assert!(t.picker.get().unwrap().is_poisoned());
        let dropped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(a)));
        assert!(dropped.is_ok(), "dropping the peer panicked on the poison");
    }

    /// ⭐ A peer cannot fill a piece it was never asked for: its blocks are
    /// dropped and the piece stays with the peer fetching it.
    #[test]
    fn a_block_this_peer_was_not_asked_for_is_dropped() {
        let t = torrent(1);
        let mut a = peer(&t);
        let mut b = peer(&t);
        let ra = a.get_requests();
        assert_eq!(ra.len(), 2);
        let rt = rt();
        for r in &ra {
            rt.block_on(b.on_piece(r.0, r.1, &vec![0u8; r.2 as usize]));
        }
        assert_eq!(in_flight(&t), (1, 0), "a block nobody asked B for was kept");
    }

    /// ⭐ Two pieces from this peer alone that fail their hash, and it is cut
    /// off: asked for nothing more.
    #[test]
    fn a_peer_whose_pieces_fail_twice_is_asked_for_nothing_more() {
        // Past the endgame: each piece is this peer's alone.
        let t = torrent(64);
        let mut a = peer(&t);
        let ra = a.get_requests();
        let rt = rt();
        let bad: Vec<_> = ra
            .iter()
            .filter(|r| r.0 == ra[0].0 || r.0 == ra[2].0)
            .copied()
            .collect();
        assert_eq!(bad.len(), 4, "two pieces of two blocks");
        for r in &bad {
            rt.block_on(a.on_piece(r.0, r.1, &vec![0u8; r.2 as usize]));
        }
        let again = a.get_requests();
        assert!(
            again.is_empty(),
            "still asked for {again:?} after two bad pieces"
        );
        assert_eq!(
            in_flight(&t),
            (0, 0),
            "what it held went back for others to fetch"
        );
    }

    /// ⭐ A peer that sends one bad piece, hangs up and comes back is the same
    /// peer: its second bad piece, on the new connection, cuts it off and bans
    /// its address.
    #[test]
    fn a_peer_that_reconnects_after_each_bad_piece_is_cut_off() {
        let t = torrent(64);
        let rt = rt();
        let ip: std::net::IpAddr = "198.51.100.7".parse().unwrap();
        for round in 0..2 {
            let mut a = peer(&t);
            a.set_addr(ip);
            let ra = a.get_requests();
            let bad: Vec<_> = ra.iter().filter(|r| r.0 == ra[0].0).copied().collect();
            assert_eq!(bad.len(), 2, "one piece of two blocks");
            for r in &bad {
                rt.block_on(a.on_piece(r.0, r.1, &vec![0u8; r.2 as usize]));
            }
            if round == 0 {
                assert!(!a.cut_off(), "one bad piece is not enough");
                a.on_disconnect();
            } else {
                assert!(a.cut_off(), "the second, on a new connection, is");
            }
        }
    }

    /// Nor when several peers sent the piece: the one that left while it was
    /// checked is banned once a good copy shows its block was the bad one.
    #[test]
    fn a_peer_gone_before_a_shared_bad_piece_is_checked_is_banned_by_a_good_copy() {
        let t = torrent(1);
        let rt = rt();
        let (mut a, mut b, mut c) = (peer(&t), peer(&t), peer(&t));
        let ip_a: std::net::IpAddr = "10.0.0.1".parse().unwrap();
        let ip_b: std::net::IpAddr = "10.0.0.2".parse().unwrap();
        a.set_addr(ip_a);
        b.set_addr(ip_b);
        a.get_requests();
        b.get_requests();
        rt.block_on(b.on_piece(0, 0, &good()[..BLOCK_SIZE as usize]));
        let work = a
            .receive(0, BLOCK_SIZE, &vec![0u8; BLOCK_SIZE as usize])
            .expect("the piece is whole");
        drop(a);
        rt.block_on(work);
        assert_eq!(c.get_requests().len(), 2, "C takes the piece on parole");
        rt.block_on(c.on_piece(0, 0, &good()[..BLOCK_SIZE as usize]));
        rt.block_on(c.on_piece(0, BLOCK_SIZE, &good()[BLOCK_SIZE as usize..]));
        let picker = t.picker.get().unwrap().lock().unwrap();
        assert!(picker.is_banned(ip_a), "A sent the bad block");
        assert!(!picker.is_banned(ip_b), "B sent a good one");
    }

    /// Leaving does not clear an address: pieces are charged to it once they
    /// are found bad, even when its session ended before that.
    #[test]
    fn a_peer_gone_before_its_bad_pieces_are_checked_is_banned() {
        let t = torrent(8);
        let ip: std::net::IpAddr = "10.0.0.1".parse().unwrap();
        let mut a = peer(&t);
        a.set_addr(ip);
        let mut work = Vec::new();
        for (p, begin, len) in a.get_requests().into_iter().take(4) {
            work.extend(a.receive(p, begin, &vec![0u8; len as usize]));
        }
        assert_eq!(work.len(), 2, "two pieces are whole");
        drop(a);
        for w in work {
            rt().block_on(w);
        }
        assert!(t.picker.get().unwrap().lock().unwrap().is_banned(ip));
    }

    /// An endgame piece filled by two peers that fails charges neither; it
    /// goes on parole, so the next try has one fetcher and a second failure
    /// can only be that peer's.
    #[test]
    fn a_bad_piece_from_two_peers_charges_neither_and_goes_on_parole() {
        let t = torrent(1);
        let rt = rt();
        let mut a = peer(&t);
        let mut b = peer(&t);
        assert_eq!(a.get_requests().len(), 2);
        assert_eq!(b.get_requests().len(), 2, "B joins the endgame piece");
        rt.block_on(a.on_piece(0, 0, &vec![0u8; BLOCK_SIZE as usize]));
        rt.block_on(b.on_piece(0, BLOCK_SIZE, &good()[BLOCK_SIZE as usize..]));
        assert_eq!(in_flight(&t), (0, 0), "handed over and failed");
        assert_eq!(a.bad_pieces + b.bad_pieces, 0, "neither is charged");

        assert_eq!(a.get_requests().len(), 2, "A has the piece to itself");
        assert!(b.get_requests().is_empty(), "B may not join it on parole");

        // Alone, A sends the whole piece right: it passes, and parole ends.
        rt.block_on(a.on_piece(0, 0, &good()[..BLOCK_SIZE as usize]));
        rt.block_on(a.on_piece(0, BLOCK_SIZE, &good()[BLOCK_SIZE as usize..]));
        assert!(t.picker.get().unwrap().lock().unwrap().is_complete());
    }

    /// A good copy of a piece that failed names exactly who sent the bad
    /// block: A's block differs from the good one, B's matches. A is cut off
    /// and its address banned; B is untouched. The good copy comes from C,
    /// who was not in the dispute.
    #[test]
    fn a_good_copy_of_a_failed_piece_bans_exactly_the_peer_that_sent_the_bad_block() {
        let t = torrent(1);
        let rt = rt();
        let mut a = peer(&t);
        let mut b = peer(&t);
        let mut c = peer(&t);
        let ip_a: std::net::IpAddr = "10.0.0.1".parse().unwrap();
        let ip_b: std::net::IpAddr = "10.0.0.2".parse().unwrap();
        a.set_addr(ip_a);
        b.set_addr(ip_b);

        a.get_requests();
        b.get_requests();
        rt.block_on(a.on_piece(0, 0, &vec![0u8; BLOCK_SIZE as usize]));
        rt.block_on(b.on_piece(0, BLOCK_SIZE, &good()[BLOCK_SIZE as usize..]));
        assert_eq!(
            in_flight(&t),
            (0, 0),
            "failed, and remembered block by block"
        );

        assert_eq!(c.get_requests().len(), 2, "C takes the piece on parole");
        rt.block_on(c.on_piece(0, 0, &good()[..BLOCK_SIZE as usize]));
        let done = rt.block_on(c.on_piece(0, BLOCK_SIZE, &good()[BLOCK_SIZE as usize..]));
        assert_eq!(done, Some(0), "the good copy passes");

        {
            let picker = t.picker.get().unwrap().lock().unwrap();
            assert!(picker.is_banned(ip_a), "A's address is banned");
            assert!(!picker.is_banned(ip_b), "B sent a good block");
        }
        assert!(a.get_requests().is_empty());
        assert!(a.cut_off(), "A hangs up at its next move");
        assert!(!b.cut_off(), "B is left alone");
    }

    /// A peer that sent a bad block and then, alone on parole, sends the whole
    /// piece right is still the one that sent the bad block: it completes the
    /// piece and is banned all the same.
    #[test]
    fn a_peer_that_redeems_itself_on_parole_is_still_banned() {
        let t = torrent(1);
        let rt = rt();
        let mut a = peer(&t);
        let mut b = peer(&t);
        let ip_a: std::net::IpAddr = "10.0.0.1".parse().unwrap();
        a.set_addr(ip_a);
        a.get_requests();
        b.get_requests();
        rt.block_on(a.on_piece(0, 0, &vec![0u8; BLOCK_SIZE as usize]));
        rt.block_on(b.on_piece(0, BLOCK_SIZE, &good()[BLOCK_SIZE as usize..]));

        assert_eq!(a.get_requests().len(), 2, "A is first to ask again");
        rt.block_on(a.on_piece(0, 0, &good()[..BLOCK_SIZE as usize]));
        let done = rt.block_on(a.on_piece(0, BLOCK_SIZE, &good()[BLOCK_SIZE as usize..]));
        assert_eq!(done, Some(0), "the piece is complete");
        assert!(a.cut_off(), "but its first block was bad");
        assert!(t.picker.get().unwrap().lock().unwrap().is_banned(ip_a));
        assert!(!b.cut_off());
    }

    /// The culprit may be gone by the time a good copy arrives: its address
    /// is banned all the same, and nothing is left behind for it.
    #[test]
    fn a_poisoner_that_disconnected_is_banned_when_the_good_copy_arrives() {
        let t = torrent(1);
        let rt = rt();
        let mut a = peer(&t);
        let mut b = peer(&t);
        let mut c = peer(&t);
        let ip_a: std::net::IpAddr = "10.0.0.1".parse().unwrap();
        a.set_addr(ip_a);
        a.get_requests();
        b.get_requests();
        rt.block_on(a.on_piece(0, 0, &vec![0u8; BLOCK_SIZE as usize]));
        rt.block_on(b.on_piece(0, BLOCK_SIZE, &good()[BLOCK_SIZE as usize..]));
        a.on_disconnect();

        c.get_requests();
        rt.block_on(c.on_piece(0, 0, &good()[..BLOCK_SIZE as usize]));
        rt.block_on(c.on_piece(0, BLOCK_SIZE, &good()[BLOCK_SIZE as usize..]));

        {
            let picker = t.picker.get().unwrap().lock().unwrap();
            assert!(picker.is_banned(ip_a));
            assert!(
                !picker.is_convicted(a.owner),
                "nothing kept for a gone session"
            );
        }
    }

    /// Confirms the peer-blame gap: a peer that sends a bad block into a piece
    /// that another honest peer also fills is never charged, so it keeps being
    /// asked for that piece. Each round here has the attacker send a bad first
    /// block and the honest peer the good second block. Ten bad pieces later
    /// the attacker should be cut off; if it is still being asked, the gap is
    /// real.
    #[test]
    fn a_poisoner_sharing_every_piece_with_an_honest_peer_is_cut_off() {
        let t = torrent(1);
        let rt = rt();
        let mut attacker = peer(&t);
        let mut honest = peer(&t);
        let mut asked_each_round = Vec::new();
        for _ in 0..10 {
            let ra = attacker.get_requests();
            asked_each_round.push(ra.len());
            if ra.is_empty() {
                break;
            }
            let rh = honest.get_requests();
            rt.block_on(attacker.on_piece(0, 0, &vec![0u8; BLOCK_SIZE as usize]));
            if rh.is_empty() {
                // On parole the attacker has the piece to itself and must send
                // all of it: its bad bytes can only be its own.
                rt.block_on(attacker.on_piece(0, BLOCK_SIZE, &vec![0u8; BLOCK_SIZE as usize]));
            } else {
                rt.block_on(honest.on_piece(0, BLOCK_SIZE, &good()[BLOCK_SIZE as usize..]));
            }
        }
        assert!(
            attacker.cut_off,
            "after 10 bad pieces the attacker was still being asked (requests per round: {asked_each_round:?}); bad_pieces charged = {}",
            attacker.bad_pieces
        );
    }
}
