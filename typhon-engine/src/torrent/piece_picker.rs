use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::meta::FileEntry;
use super::piece_bytes::PieceBytes;

/// qBittorrent's file priorities, the only ones Hydranos accepts.
///
/// There is deliberately no 0 ("do not download"): Hydranos is a seeding
/// client and fetches every byte of a torrent. A priority changes the ORDER
/// pieces are fetched in, never the set.
pub const PRIO_NORMAL: u8 = 1;
pub const PRIO_HIGH: u8 = 6;
pub const PRIO_MAX: u8 = 7;
/// Rank of a file's first and last piece under "first/last piece first":
/// above every file priority, like qBittorrent, which gives them the top
/// priority whatever the file's own.
const RANK_FIRST_LAST: u8 = PRIO_MAX + 1;

pub fn is_valid_file_priority(p: u8) -> bool {
    matches!(p, PRIO_NORMAL | PRIO_HIGH | PRIO_MAX)
}

/// The operator's download-order settings for one torrent.
///
/// The default (nothing set) is what nearly every torrent carries, and it is
/// never stored: `TorrentState` keeps `None` for it, the resume record omits
/// it, and the picker keeps its plain rarest-first path.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadOrder {
    /// Pieces in index order instead of rarest first.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sequential: bool,
    /// Each file's first and last piece before anything else.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub first_last: bool,
    /// One priority per file, in `meta.files` order. Empty = all normal,
    /// which is how it is kept whenever every file is back to normal.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_prio: Vec<u8>,
}

impl DownloadOrder {
    pub fn is_default(&self) -> bool {
        !self.sequential && !self.first_last && self.file_prio.iter().all(|&p| p == PRIO_NORMAL)
    }

    pub fn file_priority(&self, index: usize) -> u8 {
        self.file_prio.get(index).copied().unwrap_or(PRIO_NORMAL)
    }

    /// Set one file's priority. Anything but 1/6/7 is ignored: the callers
    /// refuse it before getting here, and a 0 that slipped through must not
    /// become a file that is never fetched.
    pub fn set_file_priority(&mut self, index: usize, num_files: usize, prio: u8) {
        if index >= num_files || !is_valid_file_priority(prio) {
            return;
        }
        if self.file_prio.len() != num_files {
            self.file_prio.resize(num_files, PRIO_NORMAL);
        }
        self.file_prio[index] = prio;
        if self.file_prio.iter().all(|&p| p == PRIO_NORMAL) {
            self.file_prio = Vec::new();
        }
    }
}

/// What `pick_piece` consults when a torrent has a non-default order: the
/// settings turned into a rank per piece, computed once when they change
/// rather than walked from the file list on every pick.
pub struct PickOrder {
    sequential: bool,
    /// Higher is picked first. `None` when every piece ranks the same
    /// (sequential alone), so a sequential torrent pays no per-piece byte.
    rank: Option<Vec<u8>>,
}

impl PickOrder {
    /// `None` for the default order: the picker then takes the exact path it
    /// took before these settings existed.
    pub fn build(
        order: &DownloadOrder,
        files: &[FileEntry],
        piece_length: u32,
        num_pieces: u32,
    ) -> Option<Box<PickOrder>> {
        if order.is_default() {
            return None;
        }
        let ranked = order.first_last || order.file_prio.iter().any(|&p| p != PRIO_NORMAL);
        let rank = if ranked && num_pieces > 0 {
            let pl = piece_length.max(1) as u64;
            let last_piece = num_pieces as u64 - 1;
            let mut rank = vec![0u8; num_pieces as usize];
            for (i, f) in files.iter().enumerate() {
                if f.length == 0 {
                    continue;
                }
                let first = (f.offset / pl).min(last_piece) as usize;
                let last = ((f.offset + f.length - 1) / pl).min(last_piece) as usize;
                // A piece straddling two files takes the higher of the two:
                // putting it off would hold back the file that asked first.
                let p = order.file_priority(i);
                for r in &mut rank[first..=last] {
                    *r = (*r).max(p);
                }
                if order.first_last {
                    rank[first] = RANK_FIRST_LAST;
                    rank[last] = RANK_FIRST_LAST;
                }
            }
            Some(rank)
        } else {
            None
        };
        Some(Box::new(PickOrder {
            sequential: order.sequential,
            rank,
        }))
    }
}

/// Who reserved a piece: one identity per peer session, one per webseed run.
pub type Owner = u64;

/// The most peers that may fetch the same piece at once in the endgame. Each
/// extra owner buys a little more protection against a slow one and costs
/// duplicate blocks on the wire; a handful is plenty, and it keeps hundreds of
/// complete peers from all piling onto the last few pieces.
pub const MAX_PIECE_OWNERS: usize = 4;

/// Does the peer's bitfield (MSB-first) have this piece?
pub(crate) fn peer_has_piece(peer_has: &[u8], piece: u32) -> bool {
    let byte_idx = piece as usize / 8;
    byte_idx < peer_has.len() && (peer_has[byte_idx] >> (7 - (piece % 8))) & 1 == 1
}

static NEXT_OWNER: AtomicU64 = AtomicU64::new(1);

/// A fresh owner identity. Never reused, so a release that comes late cannot
/// take away a reservation somebody else has made on the same piece since.
pub fn new_owner() -> Owner {
    NEXT_OWNER.fetch_add(1, Ordering::Relaxed)
}

/// One engine's pieces in flight and the bytes they really hold.
///
/// Kept by the pickers as they store and free blocks, so `/metrics` and the
/// five-minute allocator line read two atomics instead of walking a million
/// torrents. Measured on production before this existed: 17.3 GB of a 24 GB
/// heap sat under `start_piece`, and nothing short of a heap profile could see
/// it.
///
/// It is also the engine's download memory BUDGET. A piece costs its full size
/// from the moment it is started until its write is done: first as blocks
/// arriving, then as the assembled buffer `write_piece` hashes and writes.
/// Nothing bounded the sum. Every peer session holds one piece at a time, so
/// with a disk slower than the network the engine held one piece per
/// connection: measured 2026-10-14 on a 30 MB/s disk, 1 600 sessions of
/// 16 MiB pieces, RssAnon 6.7 GB at 16 s and 24.6 GB at 284 s, still climbing
/// -- the out-of-memory a Raspberry Pi install hit on a big download.
/// Over budget, no NEW piece is started; pieces already started go on, so the
/// budget drains by finishing and writing them and can never wedge.
#[derive(Debug, Default)]
pub struct PieceMem {
    pieces: AtomicU64,
    bytes: AtomicU64,
    /// Full size of every piece in flight: what they will hold when complete.
    reserved: AtomicU64,
    /// Assembled pieces handed to the disk and not yet written.
    writing: AtomicU64,
    /// Bytes `reserved + writing` may reach before no piece is started. 0 =
    /// no limit.
    budget: AtomicU64,
    /// What each source (see `peer::memory_source`) has reserved of it.
    by_source: std::sync::Mutex<HashMap<std::net::IpAddr, u64>>,
    /// Woken when a write returns: sessions held back by the budget try again
    /// at once instead of at their next choke tick.
    freed: tokio::sync::Notify,
}

impl PieceMem {
    pub fn pieces(&self) -> u64 {
        self.pieces.load(Ordering::Relaxed)
    }

    pub fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }

    /// Bytes of assembled pieces waiting for their write.
    pub fn writing(&self) -> u64 {
        self.writing.load(Ordering::Relaxed)
    }

    /// Bytes the pieces in flight and the writes in progress may come to.
    pub fn committed(&self) -> u64 {
        // In this order, as in `try_reserve`.
        self.reserved.load(Ordering::Acquire) + self.writing()
    }

    pub fn budget(&self) -> u64 {
        self.budget.load(Ordering::Relaxed)
    }

    pub fn set_budget(&self, bytes: u64) {
        self.budget.store(bytes, Ordering::Relaxed);
    }

    /// May a new piece of `size` bytes be started? Always when nothing is
    /// committed, so a piece larger than the whole budget still downloads, one
    /// at a time.
    pub fn admits(&self, size: u64) -> bool {
        let budget = self.budget();
        let committed = self.committed();
        budget == 0 || committed == 0 || committed + size <= budget
    }

    /// `admits` and the reservation in ONE step. Torrents each hold their own
    /// picker lock, so a check followed by a reservation let several of them
    /// pass the check on the same remainder and overshoot the budget by as many
    /// pieces as there were starts in that window.
    fn try_reserve(&self, size: u64) -> bool {
        let budget = self.budget();
        self.reserved
            .try_update(Ordering::AcqRel, Ordering::Acquire, |reserved| {
                // Read after `reserved`: a piece going from one to the other is
                // then seen in both for a moment, never in neither.
                let committed = reserved + self.writing();
                (budget == 0 || committed == 0 || committed + size <= budget)
                    .then_some(reserved + size)
            })
            .is_ok()
    }

    /// Share of the budget a source may hold whatever the others do, and the
    /// share only sources below it may use: a quarter.
    ///
    /// A source past its quarter goes on starting pieces as long as a quarter
    /// of the budget stays free. A download with a single seeder, over however
    /// many connections, so runs on three quarters of the budget, while a
    /// source that reserves pieces and does not send them leaves the others
    /// room to work.
    fn source_admits(&self, held: u64, size: u64) -> bool {
        let budget = self.budget();
        let share = budget / 4;
        budget == 0
            || held == 0
            || held + size <= share
            || self.committed() + size <= budget - share
    }

    /// `admits`, for a piece asked of `source`.
    pub fn admits_from(&self, size: u64, source: Option<std::net::IpAddr>) -> bool {
        self.admits(size)
            && source.is_none_or(|ip| {
                let by_source = self.by_source.lock().unwrap_or_else(|e| e.into_inner());
                self.source_admits(by_source.get(&ip).copied().unwrap_or(0), size)
            })
    }

    /// `admits_from` and the reservation in one step, charged to `source`.
    fn try_reserve_from(&self, size: u64, source: Option<std::net::IpAddr>) -> bool {
        let Some(ip) = source else {
            return self.try_reserve(size);
        };
        let mut by_source = self.by_source.lock().unwrap_or_else(|e| e.into_inner());
        let held = by_source.get(&ip).copied().unwrap_or(0);
        if !self.source_admits(held, size) || !self.try_reserve(size) {
            return false;
        }
        by_source.insert(ip, held + size);
        true
    }

    fn charge(&self, source: Option<std::net::IpAddr>, size: u64) {
        if let Some(ip) = source {
            let mut by_source = self.by_source.lock().unwrap_or_else(|e| e.into_inner());
            *by_source.entry(ip).or_insert(0) += size;
        }
    }

    fn uncharge(&self, source: Option<std::net::IpAddr>, size: u64) {
        let Some(ip) = source else { return };
        let mut by_source = self.by_source.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(held) = by_source.get_mut(&ip) {
            *held = held.saturating_sub(size);
            if *held == 0 {
                by_source.remove(&ip);
            }
        }
    }

    /// Count `len` bytes as being written until the hold is dropped.
    pub fn hold_write(self: &Arc<Self>, len: u64) -> WriteHold {
        self.writing.fetch_add(len, Ordering::Relaxed);
        WriteHold {
            mem: self.clone(),
            len,
        }
    }

    /// Resolves at the next write that gives budget back.
    pub async fn freed(&self) {
        self.freed.notified().await
    }

    fn add(&self, pieces: i64, bytes: i64) {
        apply(&self.pieces, pieces);
        apply(&self.bytes, bytes);
    }

    fn reserve(&self, bytes: i64) {
        apply(&self.reserved, bytes);
    }
}

/// An assembled piece on its way to the disk, counted in the budget until the
/// write returns, whichever way it returns.
#[derive(Debug)]
pub struct WriteHold {
    mem: Arc<PieceMem>,
    len: u64,
}

impl Drop for WriteHold {
    fn drop(&mut self) {
        self.mem.writing.fetch_sub(self.len, Ordering::Relaxed);
        self.mem.freed.notify_waiters();
    }
}

/// Default budget when the config leaves it at 0: an eighth of the memory this
/// process may use (the cgroup limit when there is one, else the machine's),
/// and never under 256 MiB. Per engine.
pub fn default_budget() -> u64 {
    const FLOOR: u64 = 256 << 20;
    memory_ceiling().map_or(0, |m| (m / 8).max(FLOOR))
}

fn memory_ceiling() -> Option<u64> {
    memory_ceiling_at(std::path::Path::new("/"))
}

/// `memory_ceiling` read under `root` instead of `/`, so a test can lay out
/// its own /proc and /sys.
fn memory_ceiling_at(root: &std::path::Path) -> Option<u64> {
    let total = std::fs::read_to_string(root.join("proc/meminfo"))
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("MemTotal:"))
                .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
                .map(|kb| kb * 1024)
        });
    let cgroup = cgroup_v2_limit(root).or_else(|| {
        [
            "sys/fs/cgroup/memory.max",
            "sys/fs/cgroup/memory/memory.limit_in_bytes",
        ]
        .iter()
        .find_map(|p| std::fs::read_to_string(root.join(p)).ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
    });
    match (total, cgroup) {
        (Some(t), Some(c)) => Some(t.min(c)),
        (t, c) => t.or(c),
    }
}

/// The tightest cgroup v2 `memory.max` from this process's own cgroup up to
/// the root of the hierarchy. A systemd `MemoryMax=` sits on the service's
/// cgroup, not on /sys/fs/cgroup itself; "max" means no limit at that level.
fn cgroup_v2_limit(root: &std::path::Path) -> Option<u64> {
    let own = std::fs::read_to_string(root.join("proc/self/cgroup")).ok()?;
    let rel = own
        .lines()
        .find_map(|l| l.strip_prefix("0::"))?
        .trim()
        .trim_start_matches('/');
    // A cgroup outside our namespace shows as "/../..": not under our mount.
    if rel.split('/').any(|c| c == "..") {
        return None;
    }
    let base = root.join("sys/fs/cgroup");
    let mut dir = base.join(rel);
    let mut tightest: Option<u64> = None;
    loop {
        if let Some(v) = std::fs::read_to_string(dir.join("memory.max"))
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
        {
            tightest = Some(tightest.map_or(v, |t| t.min(v)));
        }
        if dir == base || !dir.pop() || !dir.starts_with(&base) {
            break;
        }
    }
    tightest
}

fn apply(c: &AtomicU64, d: i64) {
    if d >= 0 {
        c.fetch_add(d as u64, Ordering::Relaxed);
    } else {
        // Release: who reads `reserved` without a piece sees it in `writing`.
        c.fetch_sub(d.unsigned_abs(), Ordering::Release);
    }
}

/// What became of a block handed to `receive_block`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Block {
    /// Not stored: no such piece in flight, or not the block it claims to be.
    Refused,
    /// That block was already there (endgame, or a peer answering a request
    /// it had been asked twice).
    Duplicate,
    /// Stored; the piece still lacks blocks.
    Stored,
    /// Stored, and it was the last one: `take_piece_data` hands the piece over.
    Complete,
}

/// Addresses remembered as bans, and as strikes, at most.
const MAX_BAN_ADDRS: usize = 4096;
/// How long a ban, or a strike, is held against an address.
const BAN_TTL: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// Whom a strike or a ban on `ip` is held against: an IPv4 address (however it
/// is spelled), or the IPv6 /64 one host moves about in freely. A local
/// address is one host by itself; so is each I2P destination, which is given
/// an address of that range.
fn charged_source(ip: std::net::IpAddr) -> std::net::IpAddr {
    let std::net::IpAddr::V6(v6) = ip.to_canonical() else {
        return ip.to_canonical();
    };
    let s = v6.segments();
    if v6.is_loopback() || (s[0] & 0xfe00) == 0xfc00 || (s[0] & 0xffc0) == 0xfe80 {
        return v6.into();
    }
    std::net::Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0).into()
}

/// The pieces lost since they were offered, each with the number of its loss:
/// a session remembers the last number it has seen and asks for what came
/// after. Bounded by the torrent's pieces: one entry each, gone once the piece
/// is held again.
#[derive(Default)]
struct LostPieces {
    seq: u64,
    at: HashMap<u32, u64>,
}

/// How many connected peers hold each piece: two bytes a piece, for as long
/// as any peer holds anything.
///
/// A torrent nobody is connected to (paused, or idle) has no peers to count,
/// and a catalogue of them held 2 B a piece for nothing. The counts exist from
/// the first increment and are let go the moment the last one returns to
/// zero, so "not held" and "all zero" are the same thing and no caller can
/// tell them apart: reading a piece gives 0, and taking one back from a
/// piece at 0 changes nothing, as with a vector. `nonzero` is what says when
/// the last count is gone; it is kept by `add` and `remove`, the only writers.
struct Availability {
    counts: Option<Box<[u16]>>,
    nonzero: u32,
    len: usize,
}

impl Availability {
    fn new(len: usize) -> Self {
        Self {
            counts: None,
            nonzero: 0,
            len,
        }
    }

    fn get(&self, i: usize) -> u16 {
        self.counts.as_ref().map_or(0, |c| c[i])
    }

    #[cfg(test)]
    fn is_held(&self) -> bool {
        self.counts.is_some()
    }

    /// One more peer holds `i`; stops at `u16::MAX`. Out of range is ignored.
    fn add(&mut self, i: usize) {
        if i >= self.len {
            return;
        }
        let len = self.len;
        let c = self
            .counts
            .get_or_insert_with(|| vec![0u16; len].into_boxed_slice());
        if c[i] == 0 {
            self.nonzero += 1;
        }
        c[i] = c[i].saturating_add(1);
    }

    /// One peer fewer holds `i`; stops at 0, and lets the counts go when none
    /// is left. Out of range is ignored.
    fn remove(&mut self, i: usize) {
        let Some(c) = self.counts.as_mut() else {
            return;
        };
        if i >= self.len || c[i] == 0 {
            return;
        }
        c[i] -= 1;
        if c[i] == 0 {
            self.nonzero -= 1;
            if self.nonzero == 0 {
                self.counts = None;
            }
        }
    }
}

/// The pieces we hold, one bit each. It was a `Vec<bool>`, a byte per piece
/// on every incomplete torrent in the catalogue, paused or not.
///
/// Indexed like the slice it replaced: out of range is a panic, `get` is the
/// one that answers false.
struct HaveBits {
    words: Vec<u64>,
    len: usize,
}

impl HaveBits {
    fn new(len: usize) -> Self {
        Self {
            words: vec![0; len.div_ceil(64)],
            len,
        }
    }

    fn len(&self) -> usize {
        self.len
    }

    fn get(&self, i: usize) -> bool {
        i < self.len && self.words[i / 64] >> (i % 64) & 1 == 1
    }

    /// Set a bit; true when it was clear (and in range).
    fn set(&mut self, i: usize) -> bool {
        if i >= self.len || self.get(i) {
            return false;
        }
        self.words[i / 64] |= 1 << (i % 64);
        true
    }

    /// Clear a bit; true when it was set.
    fn unset(&mut self, i: usize) -> bool {
        if !self.get(i) {
            return false;
        }
        self.words[i / 64] &= !(1 << (i % 64));
        true
    }

    fn clear_all(&mut self) {
        self.words.fill(0);
    }

    fn all(&self) -> bool {
        let full = self.len / 64;
        self.words[..full].iter().all(|&w| w == u64::MAX)
            && (self.len.is_multiple_of(64) || self.words[full] == (1u64 << (self.len % 64)) - 1)
    }
}

impl std::ops::Index<usize> for HaveBits {
    type Output = bool;
    fn index(&self, i: usize) -> &bool {
        assert!(i < self.len, "piece {} of {}", i, self.len);
        if self.get(i) {
            &true
        } else {
            &false
        }
    }
}

/// Rarest-first piece picker for download mode.
pub struct PiecePicker {
    num_pieces: u32,
    have: HaveBits, // pieces we have
    /// How many `have` bits are set, kept by every writer of `have`, so the
    /// endgame test and `num_have` cost nothing instead of a walk.
    have_count: u32,
    availability: Availability,          // how many peers have each piece
    pending: HashMap<u32, PendingPiece>, // piece index -> in-flight reservation and the blocks received
    /// Pieces taken complete and not yet written: neither held nor in flight,
    /// and not to be fetched again until `write_ended`.
    writing: std::collections::HashSet<u32>,
    /// Bytes of block data held across `pending`: what this picker costs.
    held_bytes: u64,
    /// Full size of the pieces in `pending`: what they will cost complete.
    reserved_bytes: u64,
    /// The engine's totals, which this picker's changes are added to. `None`
    /// for a picker built outside a manager (a unit test, a magnet).
    mem: Option<Arc<PieceMem>>,
    /// The torrent's download order, when it is not the default. Boxed so the
    /// default costs one null pointer, and checked once per pick.
    order: Option<Box<PickOrder>>,
    /// Sources (`charged_source`) cut off for sending pieces that failed their hash, with when.
    /// Kept after the torrent completes (a recheck can reopen the download),
    /// bounded by `MAX_BAN_ADDRS` and forgotten after `BAN_TTL`.
    banned: HashMap<std::net::IpAddr, std::time::Instant>,
    /// Pieces each address sent alone that failed their hash, across its
    /// connections, with when it last did; bounded and expiring like `banned`.
    strikes: HashMap<std::net::IpAddr, (u32, std::time::Instant)>,
    /// Pieces that failed their hash with several senders, so nobody could be
    /// charged. Each is on parole: no endgame sharing, one peer at a time, so
    /// the next failure has exactly one sender. Off it when the piece passes.
    parole: std::collections::HashSet<u32>,
    /// Pieces that failed with several senders, by what each block was: kept
    /// until the piece passes, when the blocks that differ name their senders.
    failed: HashMap<u32, Vec<Vec<FailedBlock>>>,
    /// The sessions that have sent a block, and where each connects from, so
    /// a verdict can ban an address after the session that earned it has gone
    /// and is only recorded against a session still there to hear it.
    sessions: HashMap<Owner, Option<std::net::IpAddr>>,
    /// Blocks a second each session was last measured at, whatever the piece.
    rates: HashMap<Owner, u32>,
    /// Sessions proven to have sent a bad block. They end themselves.
    convicted: std::collections::HashSet<Owner>,
    /// Pieces we told peers we hold and no longer do, until they are held again
    /// (BEP 54, see `note_lost`). `None`, one pointer, until a first loss.
    lost: Option<Box<LostPieces>>,
    /// Bumped by every change that can alter what `pick_piece` answers for a
    /// given peer: pieces held, in flight or on parole, and the download
    /// order. Not by availability, which only orders the candidates. A
    /// session that has just been told there was nothing to ask can then tell
    /// whether asking again could differ without walking the pieces.
    epoch: u64,
    /// Walks of the piece set made by `pick_piece`, for the tests that bound them.
    #[cfg(test)]
    pub(crate) scans: AtomicU64,
}

/// A piece handed over complete: its bytes and who sent which block.
pub struct TakenPiece {
    pub data: PieceBytes,
    /// Everyone who sent a block of it.
    pub senders: Vec<Owner>,
    pub block_size: u32,
    pub block_src: Vec<Option<Owner>>,
    /// Where each sender connected from when the piece was taken: one may be gone
    /// by the time the piece is found bad.
    pub addrs: Vec<(Owner, std::net::IpAddr)>,
    /// Its place in the engine's download memory budget, to keep until the
    /// write is over.
    pub hold: Option<WriteHold>,
}

/// One block of a failed piece: which slot, who sent it, its hash.
struct FailedBlock {
    index: usize,
    owner: Owner,
    ip: Option<std::net::IpAddr>,
    hash: [u8; 20],
}

/// Failed pieces remembered at once, and attempts remembered per piece.
const MAX_FAILED_PIECES: usize = 64;
const MAX_FAILED_ATTEMPTS: usize = 4;

/// A piece somebody is fetching.
///
/// It costs the blocks that have ARRIVED and nothing else. It used to be a
/// `vec![0u8; piece_size]` made the moment a peer was asked for the piece:
/// 4 to 16 MiB reserved on a promise, kept for as long as that peer stayed
/// connected whether it sent anything or not, and made resident by the zero
/// fill on recycled allocator extents. On a production hoard (1.1 M torrents,
/// ~400 incomplete) that came to 17.3 GB under `start_piece`, growing by
/// ~0.5 GB/h.
struct PendingPiece {
    /// One slot per block, filled as the block arrives, at its exact length.
    blocks: Vec<Option<Box<[u8]>>>,
    received: u32,
    bytes: u64,
    block_size: u32,
    piece_size: u32,
    /// Everyone fetching it. Usually one; several in endgame, where the same
    /// piece is asked of several peers on purpose. The piece and its blocks go
    /// when the last of them lets go.
    owners: Vec<Fetcher>,
    /// Times it was taken from a fetcher that crawled, on parole.
    takeovers: u32,
    /// Who delivered its blocks. One name means a failed hash is that peer's
    /// doing; several (endgame) leave it open which of them sent the bad
    /// bytes, so the piece goes on parole (see `put_on_parole`).
    sources: Vec<Owner>,
    /// Who sent each block, by slot; `None` for a block nobody here sent (a
    /// webseed's) or not yet in. What a failed piece is remembered by.
    block_src: Vec<Option<Owner>>,
    /// The source its size is charged to in `PieceMem`: who it was started for.
    charged: Option<std::net::IpAddr>,
    /// When it was started, or last given a block, or last changed hands.
    last_progress: std::time::Instant,
}

/// How long the sole fetcher of a piece on parole may hold it without having
/// delivered a block before another session may take it over. Parole allows
/// one fetcher so that a failure has one culprit; a fetcher that delivers
/// nothing would otherwise keep the piece from everyone, for as long as it
/// went on starting it again as soon as it was freed.
pub const PAROLE_IDLE: std::time::Duration = std::time::Duration::from_secs(30);

/// How long a fetcher may take to show its rate on a piece, and the average
/// rate, bytes per second of that piece, below which it is crawling: it then
/// no longer keeps the piece from others. It is not made to stop. Counted from
/// the start of the piece, so what was still queued before it counts too.
const CRAWL_GRACE: std::time::Duration = std::time::Duration::from_secs(120);
const CRAWL_RATE: u64 = 4096;

/// One of those fetching a piece.
struct Fetcher {
    owner: Owner,
    since: std::time::Instant,
    /// Bytes of the piece it has delivered.
    bytes: u64,
}

impl Fetcher {
    fn new(owner: Owner) -> Self {
        Self {
            owner,
            since: std::time::Instant::now(),
            bytes: 0,
        }
    }

    fn crawls(&self, now: std::time::Instant, grace: std::time::Duration) -> bool {
        let held = now.saturating_duration_since(self.since);
        held >= grace && self.bytes < held.as_secs() * CRAWL_RATE
    }
}

impl PendingPiece {
    fn has_owner(&self, owner: Owner) -> bool {
        self.owners.iter().any(|f| f.owner == owner)
    }

    /// Are as many fetching it as may, for a peer that delivers `rate` blocks a
    /// second? Those that crawl do not count, and slow ones do not keep out a
    /// peer as fast as all of them together: a few would otherwise hold the end
    /// of a download for as long as a large piece takes them. Each peer let in
    /// that way at least doubles the total, so very few ever are. One whose
    /// rate is not known yet keeps its place.
    fn is_crowded(
        &self,
        now: std::time::Instant,
        rate: Option<u32>,
        rates: &HashMap<Owner, u32>,
    ) -> bool {
        if self.owners.len() < MAX_PIECE_OWNERS {
            return false;
        }
        let (mut count, mut together) = (0, Some(0u64));
        for f in self.owners.iter().filter(|f| !f.crawls(now, CRAWL_GRACE)) {
            count += 1;
            together = together
                .zip(rates.get(&f.owner))
                .map(|(sum, &r)| sum + u64::from(r));
        }
        count >= MAX_PIECE_OWNERS
            && !rate
                .zip(together)
                .is_some_and(|(r, sum)| r > 0 && u64::from(r) >= sum)
    }

    /// On parole: does its one fetcher crawl? The time it is given doubles each
    /// time the piece has changed hands for that, so that where every peer is
    /// slow one of them still gets to finish it.
    fn crawled_on_parole(&self) -> bool {
        let grace = CRAWL_GRACE * (1u32 << self.takeovers.min(10));
        let now = std::time::Instant::now();
        self.owners.iter().all(|f| f.crawls(now, grace))
    }

    /// Forget the blocks received, and who sent them. Returns the bytes freed.
    fn discard_blocks(&mut self) -> u64 {
        self.blocks.fill(None);
        self.block_src.fill(None);
        self.sources.clear();
        self.received = 0;
        std::mem::take(&mut self.bytes)
    }

    /// Has nothing been delivered, and nothing happened, for `PAROLE_IDLE`?
    fn idle(&self) -> bool {
        self.received == 0 && self.last_progress.elapsed() >= PAROLE_IDLE
    }

    fn block_len(&self, i: usize) -> u32 {
        let offset = i as u32 * self.block_size;
        std::cmp::min(self.block_size, self.piece_size.saturating_sub(offset))
    }

    /// The requests still owed for this piece: every block not yet received.
    fn missing(&self, piece: u32) -> Vec<(u32, u32, u32)> {
        (0..self.blocks.len())
            .filter(|&i| self.blocks[i].is_none())
            .map(|i| (piece, i as u32 * self.block_size, self.block_len(i)))
            .collect()
    }
}

impl Drop for PiecePicker {
    /// A torrent that goes takes its pieces in flight out of the engine's
    /// totals with it.
    fn drop(&mut self) {
        if let Some(m) = &self.mem {
            m.add(-(self.pending.len() as i64), -(self.held_bytes as i64));
            m.reserve(-(self.reserved_bytes as i64));
            for p in self.pending.values() {
                m.uncharge(p.charged, p.piece_size as u64);
            }
        }
    }
}

impl PiecePicker {
    pub fn new(num_pieces: u32) -> Self {
        Self {
            num_pieces,
            have: HaveBits::new(num_pieces as usize),
            have_count: 0,
            availability: Availability::new(num_pieces as usize),
            pending: HashMap::new(),
            writing: std::collections::HashSet::new(),
            held_bytes: 0,
            reserved_bytes: 0,
            mem: None,
            order: None,
            banned: HashMap::new(),
            strikes: HashMap::new(),
            parole: std::collections::HashSet::new(),
            failed: HashMap::new(),
            sessions: HashMap::new(),
            rates: HashMap::new(),
            convicted: std::collections::HashSet::new(),
            lost: None,
            epoch: 0,
            #[cfg(test)]
            scans: AtomicU64::new(0),
        }
    }

    /// The engine-wide download memory budget this picker counts against
    /// (0 = unlimited), `None` when it is not attached to an engine.
    pub fn mem_budget(&self) -> Option<u64> {
        self.mem.as_ref().map(|m| m.budget())
    }

    /// Count this picker in an engine's totals. Whatever it already holds
    /// moves with it, so attaching twice, or to another engine, stays exact.
    pub fn attach_mem(&mut self, mem: Arc<PieceMem>) {
        if self.mem.as_ref().is_some_and(|m| Arc::ptr_eq(m, &mem)) {
            return;
        }
        let (n, b) = (self.pending.len() as i64, self.held_bytes as i64);
        let r = self.reserved_bytes as i64;
        if let Some(old) = self.mem.take() {
            old.add(-n, -b);
            old.reserve(-r);
            for p in self.pending.values() {
                old.uncharge(p.charged, p.piece_size as u64);
            }
        }
        for p in self.pending.values() {
            mem.charge(p.charged, p.piece_size as u64);
        }
        mem.add(n, b);
        mem.reserve(r);
        self.mem = Some(mem);
    }

    /// The engine's totals this picker counts in, for a write to be held
    /// against them.
    pub fn mem(&self) -> Option<&Arc<PieceMem>> {
        self.mem.as_ref()
    }

    /// May a new piece of `size` bytes be started under the engine's budget?
    /// Always for a picker outside an engine.
    pub fn may_start(&self, size: u32) -> bool {
        self.may_start_from(size, None)
    }

    /// `may_start`, for a piece asked of a peer at `source`.
    pub fn may_start_from(&self, size: u32, source: Option<std::net::IpAddr>) -> bool {
        self.mem
            .as_ref()
            .is_none_or(|m| m.admits_from(size as u64, source))
    }

    /// Pieces in flight and the block bytes they hold, for this torrent.
    pub fn in_flight(&self) -> (usize, u64) {
        (self.pending.len(), self.held_bytes)
    }

    fn account(&mut self, pieces: i64, bytes: i64) {
        self.held_bytes = (self.held_bytes as i64 + bytes).max(0) as u64;
        if let Some(m) = &self.mem {
            m.add(pieces, bytes);
        }
    }

    /// Forget a piece in flight and free its blocks.
    fn drop_pending(&mut self, piece: u32) -> Option<PendingPiece> {
        let p = self.pending.remove(&piece)?;
        self.epoch += 1;
        self.account(-1, -(p.bytes as i64));
        self.reserved_bytes = self.reserved_bytes.saturating_sub(p.piece_size as u64);
        if let Some(m) = &self.mem {
            m.reserve(-(p.piece_size as i64));
            m.uncharge(p.charged, p.piece_size as u64);
        }
        Some(p)
    }

    /// Install (or, with `None`, drop) the torrent's download order.
    pub fn set_order(&mut self, order: Option<Box<PickOrder>>) {
        self.epoch += 1;
        self.order = order;
    }

    /// Is a non-default order installed?
    pub fn has_order(&self) -> bool {
        self.order.is_some()
    }

    /// Clear all have bits. Used before a recheck re-derives ownership
    /// from disk: without it set_have could only add pieces, never detect
    /// a piece that has since become corrupt/missing.
    pub fn reset_have(&mut self) {
        self.epoch += 1;
        self.have.clear_all();
        self.have_count = 0;
    }

    /// Mark a piece as completed. True when it was on the list of lost pieces
    /// (`note_lost`): peers told it was gone are owed a Have.
    pub fn set_have(&mut self, index: u32) -> bool {
        self.epoch += 1;
        if (index as usize) < self.have.len() {
            if self.have.set(index as usize) {
                self.have_count += 1;
            }
            self.drop_pending(index);
            self.writing.remove(&index);
        }
        self.lost
            .as_mut()
            .is_some_and(|l| l.at.remove(&index).is_some())
    }

    /// Put `pieces` on the list of lost ones: peers may have been told we hold
    /// them. One held again meanwhile is left out. Returns whether any went on.
    pub fn note_lost(&mut self, pieces: &[u32]) -> bool {
        let gone: Vec<u32> = pieces
            .iter()
            .copied()
            .filter(|&i| i < self.num_pieces && !self.has_piece(i))
            .collect();
        if gone.is_empty() {
            return false;
        }
        let lost = self.lost.get_or_insert_with(Box::default);
        lost.seq += 1;
        lost.at.extend(gone.into_iter().map(|i| (i, lost.seq)));
        true
    }

    /// The number of the last loss: what a session about to say what we hold
    /// remembers, to hear only of later ones.
    pub fn lost_seq(&self) -> u64 {
        self.lost.as_ref().map_or(0, |l| l.seq)
    }

    /// The pieces lost after loss `seen` and still not held, in index order.
    pub fn lost_since(&self, seen: u64) -> Vec<u32> {
        let Some(l) = self.lost.as_ref().filter(|l| l.seq > seen) else {
            return Vec::new();
        };
        let mut out: Vec<u32> =
            l.at.iter()
                .filter(|(_, &seq)| seq > seen)
                .map(|(&i, _)| i)
                .collect();
        out.sort_unstable();
        out
    }

    /// Which pieces are held, one flag each.
    pub fn held(&self) -> Vec<bool> {
        (0..self.have.len()).map(|i| self.have[i]).collect()
    }

    /// Stop counting a piece as held: its bytes are not known to be on disk.
    pub fn clear_have(&mut self, index: u32) {
        self.epoch += 1;
        if self.have.unset(index as usize) {
            self.have_count -= 1;
        }
    }

    /// Update availability from a peer's bitfield.
    pub fn add_bitfield(&mut self, bitfield: &[u8]) {
        for piece in 0..self.num_pieces {
            let byte_idx = piece as usize / 8;
            let bit_idx = 7 - (piece % 8);
            if byte_idx < bitfield.len() && (bitfield[byte_idx] >> bit_idx) & 1 == 1 {
                self.availability.add(piece as usize);
            }
        }
    }

    /// Update availability for a single HAVE message.
    pub fn add_have(&mut self, piece: u32) {
        self.availability.add(piece as usize);
    }

    /// A peer no longer has this piece (BEP 54).
    pub fn remove_have(&mut self, piece: u32) {
        self.availability.remove(piece as usize);
    }

    /// Remove peer's contribution to availability.
    pub fn remove_bitfield(&mut self, bitfield: &[u8]) {
        for piece in 0..self.num_pieces {
            let byte_idx = piece as usize / 8;
            let bit_idx = 7 - (piece % 8);
            if byte_idx < bitfield.len() && (bitfield[byte_idx] >> bit_idx) & 1 == 1 {
                self.availability.remove(piece as usize);
            }
        }
    }

    /// What `pick_piece` depends on, apart from the peer asking and
    /// availability: it changes whenever the answer for a peer could.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Is this piece in flight and not free for `owner` to take? The free
    /// pass only: sharing a piece in flight is the endgame pass's
    /// (`pick_shared`). A piece on parole has a single fetcher -- unless that
    /// one has delivered nothing for `PAROLE_IDLE`, or crawls: it is then free
    /// to take over, by anyone but that same fetcher.
    fn held_back_from_pick(&self, piece: u32, owner: Option<Owner>) -> bool {
        match self.pending.get(&piece) {
            None => self.writing.contains(&piece),
            Some(p) if self.parole.contains(&piece) => {
                !(p.idle() || p.crawled_on_parole()) || owner.is_some_and(|o| p.has_owner(o))
            }
            Some(_) => true,
        }
    }

    /// Pick the next piece to request (rarest first), for a requester with no
    /// identity: it owns nothing yet. See `pick_piece_for`.
    pub fn pick_piece(&self, peer_has: &[u8]) -> Option<u32> {
        self.pick_piece_for(peer_has, None)
    }

    /// Pick the next piece `owner` should request from a peer holding
    /// `peer_has`. Returns None when there is nothing for this peer.
    ///
    /// Two passes. First a FREE piece: one nobody has reserved, chosen rarest
    /// first (or by the download order, see `PickOrder`). If the peer offers
    /// none, the endgame pass: a piece already reserved by others, so that
    /// several peers race for it. The endgame starts as soon as the TORRENT has
    /// no free piece left (every piece we lack is reserved), whatever the count
    /// -- not when a fixed number of pieces remain, and not merely when this
    /// peer has none: a partial peer whose few pieces are all reserved gets
    /// nothing while others are still free. With 16 MiB pieces and slow owners trickling the last
    /// 31 pieces, a count threshold never fired and complete peers were never
    /// even asked: stragglers must not be able to hold the end of a download.
    ///
    /// The endgame prefers the piece with the fewest owners and stops at
    /// `MAX_PIECE_OWNERS`, not counting owners that crawl, unless `owner` is as
    /// fast as all of them together; a piece `owner` already holds, and a piece on
    /// parole, are never handed out (an idle one is taken over by the free
    /// pass, see `held_back_from_pick`).
    pub fn pick_piece_for(&self, peer_has: &[u8], owner: Option<Owner>) -> Option<u32> {
        #[cfg(test)]
        self.scans.fetch_add(1, Ordering::Relaxed);
        // The one test the default pays. Everything else is the picker as it
        // was before download orders existed.
        let order = self.order.as_deref();
        self.pick_free(peer_has, order, owner).or_else(|| {
            // None for THIS peer is not the endgame: a partial peer whose few
            // pieces are all reserved would duplicate fetches mid-download.
            // Only when the whole torrent has no free piece.
            if self.has_free_piece() {
                None
            } else {
                self.pick_shared(peer_has, order, owner)
            }
        })
    }

    /// Is any piece neither held nor reserved? Every piece we lack is wanted
    /// (Hydranos has no "do not download": priorities only reorder), so this
    /// is the torrent-wide "not in the endgame yet".
    ///
    /// O(1) while pieces remain that are neither held nor in flight: the
    /// pieces we lack outnumber ALL the reservations. Only at the very end,
    /// when they are about equal, does it walk `pending` (bounded by the
    /// memory budget) to leave out reservations on pieces held anyway. Paid
    /// only after `pick_free` found nothing for the peer, never on the hot
    /// path of a download with plenty to fetch.
    pub fn has_free_piece(&self) -> bool {
        let lacking = (self.num_pieces - self.have_count) as usize;
        if lacking > self.pending.len() + self.writing.len() {
            return true;
        }
        let reserved_lacking = self
            .pending
            .keys()
            .chain(&self.writing)
            .filter(|&&p| !self.have[p as usize])
            .count();
        lacking > reserved_lacking
    }

    /// The first pass of `pick_piece_for`: pieces nobody has reserved, and
    /// a piece on parole whose fetcher has gone idle (`held_back_from_pick`).
    ///
    /// Rarest-first with reservoir sampling on ties: when multiple pieces
    /// share the minimum availability, pick one uniformly at random. Without
    /// this, peers converge on identical piece indices early (all
    /// availability=1 at swarm start) -> poor diversity -> swarm can't trade
    /// -> our upload starves. Under a non-default order: the highest rank
    /// first; within a rank, the lowest index when sequential, else rarest
    /// first with the same random tie-break. Sequential still keeps several
    /// pieces in flight: reserved pieces are skipped, so a peer filling its
    /// pipeline takes the next ones in order, and so does the next peer.
    fn pick_free(
        &self,
        peer_has: &[u8],
        order: Option<&PickOrder>,
        owner: Option<Owner>,
    ) -> Option<u32> {
        use rand::Rng;
        let sequential = order.is_some_and(|o| o.sequential);
        let mut best_rank: i32 = -1;
        let mut best_avail = u32::MAX;
        let mut best_count = 0u32;
        let mut best_pick: Option<u32> = None;
        let mut rng = rand::thread_rng();

        for piece in 0..self.num_pieces {
            if self.have[piece as usize] || self.held_back_from_pick(piece, owner) {
                continue;
            }
            if !peer_has_piece(peer_has, piece) {
                continue;
            }
            let rank = order
                .and_then(|o| o.rank.as_ref())
                .map_or(0, |r| r[piece as usize]) as i32;
            if rank < best_rank {
                continue;
            }
            if sequential {
                // Ascending walk: the first piece seen at a rank is the
                // lowest index of it, so only a strictly higher rank wins.
                if rank > best_rank {
                    best_rank = rank;
                    best_pick = Some(piece);
                }
                continue;
            }
            let avail = self.availability.get(piece as usize) as u32;
            if rank > best_rank || avail < best_avail {
                best_rank = rank;
                best_avail = avail;
                best_count = 1;
                best_pick = Some(piece);
            } else if avail == best_avail {
                best_count += 1;
                if rng.gen_range(0..best_count) == 0 {
                    best_pick = Some(piece);
                }
            }
        }

        best_pick
    }

    /// The endgame pass of `pick_piece_for`: a reserved piece the peer has.
    /// Walks the reservations, not the torrent: there are few of them.
    /// Highest rank first, then fewest owners, then (sequential) lowest index
    /// or (otherwise) rarest, with a random tie-break.
    fn pick_shared(
        &self,
        peer_has: &[u8],
        order: Option<&PickOrder>,
        owner: Option<Owner>,
    ) -> Option<u32> {
        use rand::Rng;
        let sequential = order.is_some_and(|o| o.sequential);
        // (rank, owners, availability) of the best so far; lower owners and
        // availability win, higher rank wins.
        let mut best: Option<(i32, usize, u32, u32)> = None;
        let mut best_count = 0u32;
        let mut rng = rand::thread_rng();
        let now = std::time::Instant::now();
        let rate = owner.and_then(|o| self.rates.get(&o).copied());

        for (&piece, pp) in &self.pending {
            if self.have[piece as usize]
                || pp.is_crowded(now, rate, &self.rates)
                || self.parole.contains(&piece)
                || owner.is_some_and(|o| pp.has_owner(o))
                || !peer_has_piece(peer_has, piece)
            {
                continue;
            }
            let rank = order
                .and_then(|o| o.rank.as_ref())
                .map_or(0, |r| r[piece as usize]) as i32;
            let avail = if sequential {
                0
            } else {
                self.availability.get(piece as usize) as u32
            };
            let better = match best {
                None => true,
                Some((br, bo, ba, bp)) => {
                    if rank != br {
                        rank > br
                    } else if pp.owners.len() != bo {
                        pp.owners.len() < bo
                    } else if sequential {
                        piece < bp
                    } else if avail != ba {
                        avail < ba
                    } else {
                        best_count += 1;
                        rng.gen_range(0..best_count) == 0
                    }
                }
            };
            if better {
                if best.is_none_or(|(br, bo, ba, _)| (rank, pp.owners.len(), avail) != (br, bo, ba))
                {
                    best_count = 1;
                }
                best = Some((rank, pp.owners.len(), avail, piece));
            }
        }

        best.map(|(_, _, _, piece)| piece)
    }

    /// `owner` lets go of a piece. The last owner out frees it -- blocks and
    /// all -- so another source can pick it again from scratch.
    ///
    /// Called on peer disconnect, on a choke, on a Reject, when a peer has sent
    /// nothing for the piece in a while, and by the webseed on its failure
    /// paths. Releasing a piece the owner does not hold is a no-op: the
    /// reservation may have been completed, or remade by somebody else, since.
    /// The `have` bit is not consulted: an entry for a piece we hold is dead
    /// weight however it got there.
    pub fn release(&mut self, piece: u32, owner: Owner) {
        self.epoch += 1;
        let last = match self.pending.get_mut(&piece) {
            Some(p) => {
                p.owners.retain(|f| f.owner != owner);
                p.owners.is_empty()
            }
            None => false,
        };
        if last {
            self.drop_pending(piece);
        }
    }

    /// Drop every piece in flight, whoever holds it. For a torrent that is
    /// being removed: its sessions may linger a moment, its memory must not.
    pub fn clear_pending(&mut self) {
        let pieces: Vec<u32> = self.pending.keys().copied().collect();
        for p in pieces {
            self.drop_pending(p);
        }
    }

    /// Export the `have` vector as a standard BT bitfield (MSB-first per byte).
    pub fn export_bitfield(&self) -> Vec<u8> {
        let num = self.num_pieces as usize;
        let byte_len = num.div_ceil(8);
        let mut bf = vec![0u8; byte_len];
        for i in 0..self.have.len() {
            if self.have[i] {
                bf[i / 8] |= 1 << (7 - (i % 8));
            }
        }
        bf
    }

    /// Import a BT bitfield into `have`. Silently clamps to num_pieces.
    pub fn import_bitfield(&mut self, bitfield: &[u8]) {
        self.epoch += 1;
        let num = self.num_pieces as usize;
        for i in 0..self.have.len().min(num) {
            let byte_idx = i / 8;
            let bit_idx = 7 - (i % 8);
            if byte_idx < bitfield.len()
                && (bitfield[byte_idx] >> bit_idx) & 1 == 1
                && self.have.set(i)
            {
                self.have_count += 1;
            }
        }
    }

    /// Reserve a piece for `owner` and return the block requests it owes:
    /// (piece_index, offset, length).
    ///
    /// Nothing is allocated for the data here: a block costs memory when it
    /// arrives. A piece already in flight is JOINED, not reset -- the endgame
    /// asks several peers for the same piece on purpose, and a second start
    /// used to overwrite the first, throwing away every block received for it.
    /// The joiner is asked only for the blocks still missing.
    pub fn start_piece(
        &mut self,
        piece: u32,
        piece_size: u32,
        block_size: u32,
        owner: Owner,
    ) -> Vec<(u32, u32, u32)> {
        self.start_piece_impl(piece, piece_size, block_size, owner, None, false)
            .unwrap_or_default()
    }

    /// `start_piece`, but a NEW piece is started only if the engine's budget
    /// admits it, the check and the reservation made together. `None`: no room.
    /// Joining a piece already in flight always succeeds.
    pub fn start_piece_within_budget(
        &mut self,
        piece: u32,
        piece_size: u32,
        block_size: u32,
        owner: Owner,
    ) -> Option<Vec<(u32, u32, u32)>> {
        self.start_piece_from(piece, piece_size, block_size, owner, None)
    }

    /// `start_piece_within_budget`, for a piece asked of a peer at `source`,
    /// which also has to leave the other sources their share of the budget.
    pub fn start_piece_from(
        &mut self,
        piece: u32,
        piece_size: u32,
        block_size: u32,
        owner: Owner,
        source: Option<std::net::IpAddr>,
    ) -> Option<Vec<(u32, u32, u32)>> {
        self.start_piece_impl(piece, piece_size, block_size, owner, source, true)
    }

    fn start_piece_impl(
        &mut self,
        piece: u32,
        piece_size: u32,
        block_size: u32,
        owner: Owner,
        source: Option<std::net::IpAddr>,
        gated: bool,
    ) -> Option<Vec<(u32, u32, u32)>> {
        if let Some(p) = self.pending.get_mut(&piece) {
            let mut freed = 0;
            if !p.has_owner(owner) {
                // A piece on parole has one fetcher: a second would make a
                // bad hash unattributable again.
                if self.parole.contains(&piece) {
                    if !p.idle() {
                        if !p.crawled_on_parole() {
                            return Some(Vec::new());
                        }
                        p.takeovers += 1;
                    }
                    // The piece changes hands whole, without what the last
                    // fetcher sent of it: it still has one, and one sender.
                    freed = p.discard_blocks();
                    p.owners.clear();
                    p.last_progress = std::time::Instant::now();
                    self.epoch += 1;
                }
                p.owners.push(Fetcher::new(owner));
            }
            let requests = p.missing(piece);
            self.account(0, -(freed as i64));
            return Some(requests);
        }
        if block_size == 0 {
            return Some(Vec::new());
        }
        let mut reserved = false;
        if gated {
            if let Some(m) = &self.mem {
                if !m.try_reserve_from(piece_size as u64, source) {
                    return None;
                }
                reserved = true;
            }
        }
        let num_blocks = piece_size.div_ceil(block_size) as usize;
        let p = PendingPiece {
            blocks: vec![None; num_blocks],
            received: 0,
            bytes: 0,
            block_size,
            piece_size,
            owners: vec![Fetcher::new(owner)],
            takeovers: 0,
            sources: Vec::new(),
            block_src: vec![None; num_blocks],
            charged: source,
            last_progress: std::time::Instant::now(),
        };
        let requests = p.missing(piece);
        self.pending.insert(piece, p);
        self.epoch += 1;
        self.account(1, 0);
        self.reserved_bytes += piece_size as u64;
        if let Some(m) = self.mem.as_ref().filter(|_| !reserved) {
            m.reserve(piece_size as i64);
            m.charge(source, piece_size as u64);
        }
        Some(requests)
    }

    /// Store a block a peer sent, at its exact size.
    ///
    /// Only from a peer holding the piece: any other could fill a piece
    /// somebody else is fetching with bytes of its choosing, and the piece
    /// would fail its hash and be fetched again, as often as it pleased. The
    /// sender is remembered, so a piece that fails can be charged to it. A
    /// block for a piece no longer in flight -- released, completed -- is
    /// refused and costs nothing.
    pub fn receive_block_from(
        &mut self,
        piece: u32,
        offset: u32,
        data: Box<[u8]>,
        from: Owner,
    ) -> Block {
        if !self.holds(piece, from) {
            return Block::Refused;
        }
        let len = data.len() as u64;
        let b = self.store_block(piece, offset, data);
        if matches!(b, Block::Stored | Block::Complete) {
            if let Some(p) = self.pending.get_mut(&piece) {
                if let Some(f) = p.owners.iter_mut().find(|f| f.owner == from) {
                    f.bytes += len;
                }
                if !p.sources.contains(&from) {
                    p.sources.push(from);
                }
                if let Some(i) = offset.checked_div(p.block_size) {
                    if let Some(slot) = p.block_src.get_mut(i as usize) {
                        *slot = Some(from);
                    }
                }
            }
        }
        b
    }

    /// `store_block`, of a copy of `data`.
    pub fn receive_block(&mut self, piece: u32, offset: u32, data: &[u8]) -> Block {
        self.store_block(piece, offset, data.into())
    }

    /// Store a block fetched by the caller itself (a webseed run), whose
    /// origin needs no checking.
    ///
    /// Taken by value: copied here, it would be under the picker's lock, which
    /// every session of the torrent waits for at each block, and the copy goes
    /// to memory the kernel often has to find first.
    pub fn store_block(&mut self, piece: u32, offset: u32, data: Box<[u8]>) -> Block {
        let Some(pending) = self.pending.get_mut(&piece) else {
            return Block::Refused;
        };
        // A block counts as received only once its bytes are actually
        // stored, and only if it is the block it claims to be.
        //
        // Marking the slot before the bounds check let a short, overlong or
        // unaligned block complete a piece with a hole of zeros in it. The
        // assembled buffer then failed SHA1 in write_piece, the piece was
        // re-requested, and with a large peer set that became a permanent
        // re-download loop: ~24% of completed pieces were being discarded.
        if pending.block_size == 0 || !offset.is_multiple_of(pending.block_size) {
            return Block::Refused;
        }
        let block_idx = (offset / pending.block_size) as usize;
        if block_idx >= pending.blocks.len() {
            return Block::Refused;
        }
        if data.len() != pending.block_len(block_idx) as usize {
            return Block::Refused;
        }
        if pending.blocks[block_idx].is_some() {
            return Block::Duplicate;
        }
        let len = data.len();
        pending.blocks[block_idx] = Some(data);
        pending.last_progress = std::time::Instant::now();
        pending.received += 1;
        pending.bytes += len as u64;
        let complete = pending.received as usize == pending.blocks.len();
        self.account(0, len as i64);
        if complete {
            Block::Complete
        } else {
            Block::Stored
        }
    }

    /// The assembled piece, once every block is in; `None` before that, so a
    /// piece with a hole in it can never be handed to the disk.
    ///
    /// Joined in one buffer, for the tests: a download writes a piece from its
    /// blocks (`take_piece`).
    pub fn take_piece_data(&mut self, piece: u32) -> Option<Vec<u8>> {
        self.take_piece(piece).map(|t| t.data.to_vec())
    }

    /// `take_piece_data`, with everyone who sent a block of it.
    pub fn take_piece(&mut self, piece: u32) -> Option<TakenPiece> {
        let ready = self
            .pending
            .get(&piece)
            .is_some_and(|p| p.received as usize == p.blocks.len());
        if !ready {
            return None;
        }
        // Counted as being written before it stops counting as in flight: other
        // torrents start pieces without this lock, and would take its place.
        let size = self.pending.get(&piece)?.piece_size as u64;
        let hold = self.mem.as_ref().map(|m| m.hold_write(size));
        let p = self.drop_pending(piece)?;
        self.writing.insert(piece);
        let addrs = p
            .sources
            .iter()
            .filter_map(|o| Some((*o, self.sessions.get(o).copied().flatten()?)))
            .collect();
        Some(TakenPiece {
            data: PieceBytes::new(p.blocks.into_iter().flatten().collect()),
            senders: p.sources,
            block_size: p.block_size,
            block_src: p.block_src,
            addrs,
            hold,
        })
    }

    /// The write of a taken piece is over, however it went: unless `set_have`
    /// was called, it is a missing piece like any other again.
    pub fn write_ended(&mut self, piece: u32) {
        if self.writing.remove(&piece) {
            self.epoch += 1;
        }
    }

    /// A piece failed its hash and several peers had sent blocks of it: from
    /// now on it is fetched by one peer at a time (see `parole`).
    pub fn put_on_parole(&mut self, piece: u32) {
        self.epoch += 1;
        self.parole.insert(piece);
    }

    /// A piece the webseed completed failed its hash. Peers may have stored
    /// blocks of it while the run was in flight (a piece nobody else is
    /// fetching is shared); the mirror's own copies of those blocks were
    /// dropped as duplicates, so the bad bytes may be theirs. Returns true
    /// when peers sent some of it: the piece goes on parole and is remembered
    /// block by block, so a good copy convicts whoever sent a different block,
    /// and the failure is not the mirror's. False: every block was the
    /// mirror's, and so is the failure.
    pub fn webseed_failed(&mut self, piece: u32, t: &TakenPiece) -> bool {
        if t.senders.is_empty() {
            return false;
        }
        self.put_on_parole(piece);
        self.record_failed(piece, t);
        true
    }

    /// Remember a piece that failed its hash, block by block (see `convict`).
    /// Bounded: a hostile swarm cannot make this grow without limit.
    pub fn record_failed(&mut self, piece: u32, t: &TakenPiece) {
        if t.block_size == 0 {
            return;
        }
        let bs = t.block_size as usize;
        let blocks: Vec<FailedBlock> =
            t.block_src
                .iter()
                .enumerate()
                .filter_map(|(i, src)| {
                    let owner = (*src)?;
                    let at = (i * bs < t.data.len()).then_some(i * bs)?;
                    Some(FailedBlock {
                        index: i,
                        owner,
                        ip: self.sessions.get(&owner).copied().flatten().or_else(|| {
                            t.addrs.iter().find(|(o, _)| *o == owner).map(|(_, ip)| *ip)
                        }),
                        hash: t.data.sha1(at..at + bs),
                    })
                })
                .collect();
        if blocks.is_empty() {
            return;
        }
        if self.failed.len() >= MAX_FAILED_PIECES && !self.failed.contains_key(&piece) {
            if let Some(&k) = self.failed.keys().next() {
                self.failed.remove(&k);
            }
        }
        let attempts = self.failed.entry(piece).or_default();
        if attempts.len() >= MAX_FAILED_ATTEMPTS {
            attempts.remove(0);
        }
        attempts.push(blocks);
    }

    /// The piece passed: a block that failed attempts sent and that differs
    /// from the good one was bad, and its sender sent it. Those senders are
    /// convicted and their addresses banned. Returns them.
    pub fn convict(&mut self, piece: u32, good: &PieceBytes, block_size: u32) -> Vec<Owner> {
        let Some(attempts) = self.failed.remove(&piece) else {
            return Vec::new();
        };
        let bs = block_size as usize;
        if bs == 0 {
            return Vec::new();
        }
        let mut culprits = Vec::new();
        for b in attempts.iter().flatten() {
            let at = b.index * bs;
            if at < good.len() && good.sha1(at..at + bs) != b.hash {
                if let Some(ip) =
                    b.ip.or_else(|| self.sessions.get(&b.owner).copied().flatten())
                {
                    self.ban(ip);
                }
                if self.sessions.contains_key(&b.owner) {
                    self.convicted.insert(b.owner);
                }
                if !culprits.contains(&b.owner) {
                    culprits.push(b.owner);
                }
            }
        }
        culprits
    }

    /// Is a failed attempt at this piece remembered, to be judged by a good copy?
    pub fn has_failed_record(&self, piece: u32) -> bool {
        self.failed.contains_key(&piece)
    }

    /// A session sent its first block: note it, and where it connects from.
    pub fn register_owner(&mut self, owner: Owner, ip: Option<std::net::IpAddr>) {
        self.sessions.insert(owner, ip);
    }

    /// Did a good copy of a piece show this session sent a bad block?
    pub fn is_convicted(&self, owner: Owner) -> bool {
        self.convicted.contains(&owner)
    }

    /// How many blocks a second this session delivers.
    pub fn set_rate(&mut self, owner: Owner, blocks_a_second: u32) {
        self.rates.insert(owner, blocks_a_second);
    }

    /// The session is over: its address and verdict go with it.
    pub fn forget_owner(&mut self, owner: Owner) {
        self.sessions.remove(&owner);
        self.rates.remove(&owner);
        self.convicted.remove(&owner);
    }

    /// Has a piece on parole that this peer holds come free for `owner` to take
    /// over? It does so with the clock (`PAROLE_IDLE`, a fetcher that crawls),
    /// which moves no `epoch`.
    /// Walks the pieces on parole, not the torrent.
    pub fn parole_takeover_for(&self, peer_has: &[u8], owner: Owner) -> bool {
        self.parole.iter().any(|&piece| {
            self.pending.contains_key(&piece)
                && peer_has_piece(peer_has, piece)
                && !self.held_back_from_pick(piece, Some(owner))
        })
    }

    /// Test hook: make the fetcher of `piece` look idle for longer than
    /// `PAROLE_IDLE`, without sleeping.
    #[cfg(test)]
    pub(crate) fn age_pending(&mut self, piece: u32) {
        if let Some(p) = self.pending.get_mut(&piece) {
            p.last_progress =
                std::time::Instant::now() - PAROLE_IDLE - std::time::Duration::from_secs(1);
        }
    }

    /// Test hook: let `by` go by for everything that is timed on `piece`.
    #[cfg(test)]
    pub(crate) fn age_fetch(&mut self, piece: u32, by: std::time::Duration) {
        if let Some(p) = self.pending.get_mut(&piece) {
            p.last_progress = p.last_progress.checked_sub(by).unwrap();
            for f in &mut p.owners {
                f.since = f.since.checked_sub(by).unwrap();
            }
        }
    }

    /// Our own download cap holds back what `owner` would be asked of `piece`:
    /// measure its rate afresh. Otherwise a low cap makes every fetcher crawl,
    /// and ever more peers are asked for the same blocks out of that same cap.
    pub fn excuse_fetch(&mut self, piece: u32, owner: Owner) {
        if let Some(p) = self.pending.get_mut(&piece) {
            if let Some(f) = p.owners.iter_mut().find(|f| f.owner == owner) {
                *f = Fetcher::new(owner);
            }
        }
    }

    /// Is this piece limited to one fetcher after failing with several?
    pub fn is_on_parole(&self, piece: u32) -> bool {
        self.parole.contains(&piece)
    }

    /// The piece passed its hash: it is out of parole.
    pub fn end_parole(&mut self, piece: u32) {
        self.epoch += 1;
        self.parole.remove(&piece);
    }

    /// Refuse this address for `BAN_TTL`. Bounded: past `MAX_BAN_ADDRS`, the
    /// expired go first, then the oldest ban.
    pub fn ban(&mut self, ip: std::net::IpAddr) {
        let ip = charged_source(ip);
        let now = std::time::Instant::now();
        if self.banned.len() >= MAX_BAN_ADDRS && !self.banned.contains_key(&ip) {
            self.banned
                .retain(|_, at| now.duration_since(*at) < BAN_TTL);
            if self.banned.len() >= MAX_BAN_ADDRS {
                if let Some(oldest) = self
                    .banned
                    .iter()
                    .min_by_key(|(_, at)| **at)
                    .map(|(k, _)| *k)
                {
                    self.banned.remove(&oldest);
                }
            }
        }
        self.banned.insert(ip, now);
    }

    /// One more piece this address sent alone that failed its hash. Answers
    /// how many it has sent within `BAN_TTL`. Addresses counted are bounded:
    /// expired counts go first, and a new address that still finds no room
    /// counts for 1 and is not remembered.
    pub fn strike(&mut self, ip: std::net::IpAddr) -> u32 {
        let ip = charged_source(ip);
        let now = std::time::Instant::now();
        if self.strikes.len() >= MAX_BAN_ADDRS && !self.strikes.contains_key(&ip) {
            self.strikes
                .retain(|_, (_, at)| now.duration_since(*at) < BAN_TTL);
            if self.strikes.len() >= MAX_BAN_ADDRS {
                return 1;
            }
        }
        let e = self.strikes.entry(ip).or_insert((0, now));
        if now.duration_since(e.1) >= BAN_TTL {
            e.0 = 0;
        }
        e.0 += 1;
        e.1 = now;
        e.0
    }

    pub fn is_banned(&self, ip: std::net::IpAddr) -> bool {
        self.banned
            .get(&charged_source(ip))
            .is_some_and(|at| at.elapsed() < BAN_TTL)
    }

    /// Test hook: make every ban and strike look `by` older.
    #[cfg(test)]
    pub(crate) fn age_bans(&mut self, by: std::time::Duration) {
        for at in self.banned.values_mut() {
            *at = at.checked_sub(by).unwrap();
        }
        for (_, at) in self.strikes.values_mut() {
            *at = at.checked_sub(by).unwrap();
        }
    }

    /// Should `owner` still ask for this block? Not when the piece left its
    /// hands, and not when the block is already in -- from another peer in
    /// endgame, or from this one after a choke voided the request.
    pub fn wants_block(&self, piece: u32, offset: u32, owner: Owner) -> bool {
        match self.pending.get(&piece) {
            Some(p) if p.has_owner(owner) && p.block_size > 0 => {
                let i = (offset / p.block_size) as usize;
                i < p.blocks.len() && p.blocks[i].is_none()
            }
            _ => false,
        }
    }

    /// Does `owner` hold a reservation on this piece?
    pub fn holds(&self, piece: u32, owner: Owner) -> bool {
        self.pending.get(&piece).is_some_and(|p| p.has_owner(owner))
    }

    #[cfg(test)]
    pub fn begin_piece_for_test(&mut self, piece: u32, piece_size: u32, block_size: u32) {
        self.start_piece(piece, piece_size, block_size, 0);
    }

    /// How many pieces do we have?
    /// Swarm availability folded into (min, max, sum): how many copies of each
    /// piece are reachable right now. The minimum is the number qBittorrent
    /// shows — under 1.0 some piece is held by nobody we are connected to and
    /// the torrent cannot be completed until a seeder shows up. Pieces we
    /// already hold count as one copy: we are one of the holders.
    pub fn availability_stats(&self) -> (u32, u32, u64) {
        if self.num_pieces == 0 {
            return (0, 0, 0);
        }
        let mut min = u32::MAX;
        let mut max = 0u32;
        let mut sum = 0u64;
        for i in 0..self.num_pieces as usize {
            let peers = self.availability.get(i) as u32;
            let a = peers + if self.have[i] { 1 } else { 0 };
            min = min.min(a);
            max = max.max(a);
            sum += a as u64;
        }
        (min, max, sum)
    }

    pub fn num_have(&self) -> u32 {
        self.have_count
    }

    /// Are we complete?
    pub fn is_complete(&self) -> bool {
        self.have.all()
    }

    /// Lowest-indexed piece we neither hold nor have reserved.
    ///
    /// For a source that has everything, rarest-first is meaningless: every
    /// piece has availability 0, so `pick_piece` picks at random among all of
    /// them. That is right for a swarm and wrong for an HTTP mirror, where a
    /// batch of pieces is only worth batching if it is CONTIGUOUS -- a run can
    /// only be extended forwards, so starting in the middle truncates it.
    /// Walking from the front keeps every run as long as the torrent allows.
    pub fn first_missing(&self) -> Option<u32> {
        (0..self.num_pieces).find(|&i| !self.have[i as usize] && !self.is_pending(i))
    }

    /// Is this piece already reserved by someone?
    ///
    /// The webseed pool walks forward from a picked piece to batch a run of
    /// contiguous ones into a single HTTP request, and must stop at anything
    /// another source already holds: a run is one HTTP range, and a piece in it
    /// that a peer is already filling would be fetched twice.
    pub fn is_pending(&self, index: u32) -> bool {
        self.pending.contains_key(&index) || self.writing.contains(&index)
    }

    /// Do we have this specific piece?
    pub fn has_piece(&self, index: u32) -> bool {
        self.have.get(index as usize)
    }
}

#[cfg(test)]
mod receive_block_tests {
    use super::{Block, PieceMem, PiecePicker, BAN_TTL, MAX_BAN_ADDRS, PAROLE_IDLE};
    use std::sync::Arc;

    fn picker_with_one_pending(piece_size: u32, block_size: u32) -> PiecePicker {
        let mut p = PiecePicker::new(1);
        p.begin_piece_for_test(0, piece_size, block_size);
        p
    }

    /// Fail `piece` (two 16-byte blocks) with `bad` sending a block-0 of 0xFF
    /// and `good` the correct block 1, and remember it as the download does.
    fn fail_piece(p: &mut PiecePicker, piece: u32, bad: super::Owner, good: super::Owner) {
        p.start_piece(piece, 32, 16, bad);
        p.start_piece(piece, 32, 16, good);
        assert_eq!(
            p.receive_block_from(piece, 0, Box::new([0xFF; 16]), bad),
            Block::Stored
        );
        assert_eq!(
            p.receive_block_from(piece, 16, Box::new([2u8; 16]), good),
            Block::Complete
        );
        let taken = p.take_piece(piece).unwrap();
        p.record_failed(piece, &taken);
    }

    fn good_piece() -> Vec<u8> {
        let mut v = vec![1u8; 16];
        v.extend_from_slice(&[2u8; 16]);
        v
    }

    /// A hostile swarm cannot make the picker remember failed pieces without
    /// limit: of 100 failed pieces only 64 can still convict anyone.
    #[test]
    fn only_a_bounded_number_of_failed_pieces_are_remembered() {
        let mut p = PiecePicker::new(100);
        for piece in 0..100u32 {
            let (bad, good) = (super::new_owner(), super::new_owner());
            p.register_owner(bad, None);
            p.register_owner(good, None);
            fail_piece(&mut p, piece, bad, good);
        }
        let convicting = (0..100u32)
            .filter(|&piece| !p.convict(piece, &good_piece().into(), 16).is_empty())
            .count();
        assert_eq!(convicting, 64);
    }

    /// The same piece failing again and again by different senders remembers
    /// only the latest attempts: of six bad senders the last four are
    /// convicted by a good copy, the first two escape.
    #[test]
    fn only_the_latest_failed_attempts_of_a_piece_are_remembered() {
        let mut p = PiecePicker::new(1);
        let honest = super::new_owner();
        p.register_owner(honest, None);
        let bad: Vec<super::Owner> = (0..6).map(|_| super::new_owner()).collect();
        for &b in &bad {
            p.register_owner(b, None);
            fail_piece(&mut p, 0, b, honest);
        }
        let culprits = p.convict(0, &good_piece().into(), 16);
        assert_eq!(culprits.len(), 4);
        assert!(bad[2..].iter().all(|b| culprits.contains(b)));
        assert!(!culprits.contains(&bad[0]) && !culprits.contains(&bad[1]));
        assert!(!culprits.contains(&honest));
    }

    /// Bytes a webseed supplied are nobody's to blame: a bad block from it
    /// convicts no peer, not even the one that sent the other, good block.
    #[test]
    fn a_bad_block_from_a_webseed_convicts_no_peer() {
        let mut p = PiecePicker::new(1);
        let peer = super::new_owner();
        p.register_owner(peer, None);
        p.start_piece(0, 32, 16, peer);
        assert_eq!(p.receive_block(0, 0, &[0xFF; 16]), Block::Stored);
        assert_eq!(
            p.receive_block_from(0, 16, Box::new([2u8; 16]), peer),
            Block::Complete
        );
        let taken = p.take_piece(0).unwrap();
        p.record_failed(0, &taken);
        assert!(p.convict(0, &good_piece().into(), 16).is_empty());
        assert!(!p.is_convicted(peer));
    }

    /// ⭐ A peer that joins a piece the webseed has reserved and stores a bad
    /// block in it is the one to answer for the failed hash: the piece goes on
    /// parole and a good copy convicts the peer, and the mirror is not charged.
    #[test]
    fn a_peer_poisoning_a_webseed_piece_is_charged_not_the_mirror() {
        let mut p = PiecePicker::new(1);
        let (web, peer) = (super::new_owner(), super::new_owner());
        p.register_owner(peer, None);
        p.start_piece(0, 32, 16, web);
        p.start_piece(0, 32, 16, peer);
        assert_eq!(
            p.receive_block_from(0, 0, Box::new([0xFF; 16]), peer),
            Block::Stored
        );
        // The mirror's own copy of that block is dropped as a duplicate.
        assert_eq!(p.receive_block(0, 0, &[1u8; 16]), Block::Duplicate);
        assert_eq!(p.receive_block(0, 16, &[2u8; 16]), Block::Complete);
        let taken = p.take_piece(0).unwrap();
        assert_eq!(taken.senders, vec![peer]);
        assert!(
            p.webseed_failed(0, &taken),
            "peers sent part of it: not the mirror's failure"
        );
        assert!(p.is_on_parole(0));
        assert!(p.has_failed_record(0));
        assert_eq!(p.convict(0, &good_piece().into(), 16), vec![peer]);
        assert!(p.is_convicted(peer));
    }

    /// A piece every block of which was the mirror's is the mirror's failure.
    #[test]
    fn a_piece_only_the_mirror_supplied_is_the_mirrors_failure() {
        let mut p = PiecePicker::new(1);
        let web = super::new_owner();
        p.start_piece(0, 32, 16, web);
        p.receive_block(0, 0, &[0xFF; 16]);
        assert_eq!(p.receive_block(0, 16, &[2u8; 16]), Block::Complete);
        let taken = p.take_piece(0).unwrap();
        assert!(!p.webseed_failed(0, &taken));
        assert!(!p.is_on_parole(0));
    }

    /// ⭐ A piece on parole has one fetcher, so that a failure has one culprit;
    /// a fetcher that delivers nothing does not keep it from everyone else.
    #[test]
    fn a_parole_fetcher_that_delivers_nothing_is_replaced() {
        let mut p = PiecePicker::new(1);
        let (idle, other) = (super::new_owner(), super::new_owner());
        let all = [0x80u8];
        p.start_piece(0, 32, 16, idle);
        p.put_on_parole(0);
        assert_eq!(
            p.pick_piece(&all),
            None,
            "the fetcher has the piece to itself"
        );
        assert!(
            p.start_piece(0, 32, 16, other).is_empty(),
            "no second fetcher"
        );

        p.pending.get_mut(&0).unwrap().last_progress =
            std::time::Instant::now() - PAROLE_IDLE - std::time::Duration::from_secs(1);
        assert_eq!(
            p.pick_piece(&all),
            Some(0),
            "it has delivered nothing: open again"
        );
        assert_eq!(p.start_piece(0, 32, 16, other).len(), 2);
        assert!(
            p.holds(0, other) && !p.holds(0, idle),
            "one fetcher, the new one"
        );
    }

    /// BEP 54: a session hears of the losses after the last it saw, and of none
    /// that has been made good since.
    #[test]
    fn lost_pieces_are_told_once_and_forgotten_when_held_again() {
        let mut p = PiecePicker::new(4);
        assert!(!p.set_have(0), "never lost: nobody is owed anything");
        p.set_have(1);
        p.set_have(2);
        assert_eq!(p.lost_seq(), 0);

        p.clear_have(1);
        p.clear_have(2);
        assert!(p.note_lost(&[2, 1]));
        assert_eq!(p.lost_since(0), [1, 2]);
        let seen = p.lost_seq();
        assert!(p.lost_since(seen).is_empty(), "told already");

        assert!(!p.note_lost(&[0, 9]), "held, and not a piece");
        p.clear_have(0);
        assert!(p.note_lost(&[0]));
        assert_eq!(p.lost_since(seen), [0], "only the later loss");

        assert!(p.set_have(1), "peers were told it was gone");
        assert_eq!(p.lost_since(0), [0, 2]);
    }

    /// A fetcher that has delivered a block keeps its parole piece.
    #[test]
    fn a_parole_fetcher_that_delivers_keeps_its_piece() {
        let mut p = PiecePicker::new(1);
        let (a, b) = (super::new_owner(), super::new_owner());
        p.start_piece(0, 32, 16, a);
        p.put_on_parole(0);
        assert_eq!(
            p.receive_block_from(0, 0, Box::new([1u8; 16]), a),
            Block::Stored
        );
        p.pending.get_mut(&0).unwrap().last_progress =
            std::time::Instant::now() - PAROLE_IDLE - std::time::Duration::from_secs(1);
        assert_eq!(p.pick_piece(&[0x80]), None);
        assert!(p.start_piece(0, 32, 16, b).is_empty());
        assert!(p.holds(0, a));
    }

    /// A verdict is only kept for a session still there to hear it: one that
    /// has gone leaves nothing behind, though its address is still banned.
    #[test]
    fn a_verdict_on_a_session_that_has_gone_is_not_kept() {
        let ip: std::net::IpAddr = "192.0.2.9".parse().unwrap();
        let mut p = PiecePicker::new(1);
        let (bad, good) = (super::new_owner(), super::new_owner());
        p.register_owner(bad, Some(ip));
        p.register_owner(good, None);
        fail_piece(&mut p, 0, bad, good);
        p.forget_owner(bad);
        assert_eq!(p.convict(0, &good_piece().into(), 16), vec![bad]);
        assert!(p.is_banned(ip));
        assert!(!p.is_convicted(bad));
    }

    /// A ban outlives the torrent's completion (a recheck can reopen the
    /// download), but not `BAN_TTL`.
    #[test]
    fn a_ban_survives_completion_and_expires() {
        let ip: std::net::IpAddr = "192.0.2.7".parse().unwrap();
        let mut p = PiecePicker::new(2);
        p.ban(ip);
        assert_eq!(p.strike(ip), 1);
        p.set_have(0);
        p.set_have(1);
        assert!(p.is_complete());
        assert!(p.is_banned(ip), "complete, the ban stays");
        assert_eq!(p.strike(ip), 2, "and so does the count");
        p.age_bans(BAN_TTL + std::time::Duration::from_secs(1));
        assert!(!p.is_banned(ip), "a day later it is over");
        assert_eq!(p.strike(ip), 1, "and the count starts again");
    }

    /// One host moves freely inside its IPv6 /64: what it is charged with
    /// follows it there, and stops at the next one. Local addresses (the
    /// stand-ins of I2P destinations among them) are each their own.
    #[test]
    fn a_strike_and_a_ban_cover_an_ipv6_allocation() {
        let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();
        let mut p = PiecePicker::new(1);
        assert_eq!(p.strike(ip("2001:db8:0:1::a")), 1);
        assert_eq!(p.strike(ip("2001:db8:0:1::b")), 2, "one count for the /64");
        assert_eq!(p.strike(ip("2001:db8:0:2::a")), 1, "another allocation");
        p.ban(ip("2001:db8:0:1::a"));
        assert!(p.is_banned(ip("2001:db8:0:1:ffff::1")));
        assert!(!p.is_banned(ip("2001:db8:0:2::a")));

        p.ban(ip("::ffff:192.0.2.1"));
        assert!(p.is_banned(ip("192.0.2.1")), "one host, two spellings");
        assert!(!p.is_banned(ip("192.0.2.2")));

        p.ban(ip("fd00:0:0:1::a"));
        assert!(p.is_banned(ip("fd00:0:0:1::a")));
        assert!(
            !p.is_banned(ip("fd00:0:0:1::b")),
            "a local address is one host"
        );
    }

    /// Bans and strikes are bounded; the newest ban is always kept.
    #[test]
    fn bans_and_strikes_are_bounded() {
        let mut p = PiecePicker::new(1);
        for i in 0..(MAX_BAN_ADDRS as u32 + 10) {
            let ip = std::net::IpAddr::from(std::net::Ipv4Addr::from(0xC000_0200u32 + i));
            p.ban(ip);
            p.strike(ip);
        }
        assert_eq!(p.banned.len(), MAX_BAN_ADDRS);
        assert!(p.strikes.len() <= MAX_BAN_ADDRS);
        let last = std::net::IpAddr::from(std::net::Ipv4Addr::from(
            0xC000_0200u32 + MAX_BAN_ADDRS as u32 + 9,
        ));
        assert!(p.is_banned(last));
    }

    /// A block whose bytes do not fit must not be counted: counting it used to
    /// complete the piece with a hole and burn the whole piece on a SHA1 fail.
    #[test]
    fn short_block_does_not_complete_piece() {
        let mut p = picker_with_one_pending(32, 16);
        assert_eq!(p.receive_block(0, 0, &[1u8; 16]), Block::Stored);
        // second block arrives truncated -> refused, piece stays incomplete
        assert_eq!(p.receive_block(0, 16, &[2u8; 4]), Block::Refused);
        // the same block at its real length completes the piece
        assert_eq!(p.receive_block(0, 16, &[2u8; 16]), Block::Complete);
    }

    /// An unaligned offset addresses no block slot and must be refused.
    #[test]
    fn unaligned_offset_is_refused() {
        let mut p = picker_with_one_pending(32, 16);
        assert_eq!(p.receive_block(0, 5, &[1u8; 16]), Block::Refused);
        assert_eq!(p.receive_block(0, 0, &[1u8; 16]), Block::Stored);
        assert_eq!(p.receive_block(0, 16, &[2u8; 16]), Block::Complete);
    }

    /// The front-walking pick skips what we hold and what is reserved, and
    /// returns None only when there is nothing left to ask for.
    #[test]
    fn first_missing_walks_from_the_front() {
        let mut p = PiecePicker::new(4);
        assert_eq!(p.first_missing(), Some(0));
        p.set_have(0);
        assert_eq!(p.first_missing(), Some(1));
        p.begin_piece_for_test(1, 32, 16);
        assert_eq!(p.first_missing(), Some(2), "a reserved piece is skipped");
        p.set_have(2);
        p.set_have(3);
        assert_eq!(p.first_missing(), None, "1 is reserved, nothing else left");
    }

    /// A reserved piece must report as pending, so the webseed batcher stops
    /// its run there instead of resetting a piece a peer is mid-way through.
    #[test]
    fn reserved_piece_reports_pending() {
        let mut p = PiecePicker::new(4);
        assert!(!p.is_pending(2));
        p.begin_piece_for_test(2, 32, 16);
        assert!(p.is_pending(2));
        assert!(!p.is_pending(3));
        p.set_have(2);
        assert!(!p.is_pending(2), "set_have clears the reservation");
    }

    /// ⭐ A complete piece stays reserved while it is hashed and written, from
    /// the peers and from the webseed, or the last pieces are fetched twice.
    #[test]
    fn a_piece_being_written_is_not_offered_again() {
        let mut p = PiecePicker::new(1);
        p.begin_piece_for_test(0, 16, 16);
        assert_eq!(p.receive_block(0, 0, &[1u8; 16]), Block::Complete);
        assert!(p.take_piece(0).is_some());
        assert_eq!(p.pick_piece(&[0x80]), None, "offered to a peer");
        assert_eq!(p.first_missing(), None, "offered to the webseed");
        assert!(p.is_pending(0));

        // The write failed: it is missing again.
        let before = p.epoch();
        p.write_ended(0);
        assert_eq!(p.pick_piece(&[0x80]), Some(0));
        assert_ne!(p.epoch(), before, "idle sessions would not ask again");
    }

    /// The tail block is shorter than block_size and must still be accepted.
    #[test]
    fn short_tail_block_is_accepted() {
        let mut p = picker_with_one_pending(20, 16);
        assert_eq!(p.receive_block(0, 0, &[1u8; 16]), Block::Stored);
        assert_eq!(p.receive_block(0, 16, &[2u8; 4]), Block::Complete);
    }

    /// ⭐ A piece in flight costs the blocks received, not the piece: starting
    /// a 4 MiB piece allocates no data at all, and each block adds exactly its
    /// length to the picker's and the engine's counters.
    #[test]
    fn a_piece_in_flight_holds_only_the_blocks_received() {
        let mem = Arc::new(PieceMem::default());
        let mut p = PiecePicker::new(4);
        p.attach_mem(mem.clone());
        let reqs = p.start_piece(1, 4 << 20, 16384, 7);
        assert_eq!(reqs.len(), 256);
        assert_eq!(p.in_flight(), (1, 0), "reserved, nothing held");
        assert_eq!((mem.pieces(), mem.bytes()), (1, 0));
        assert_eq!(p.receive_block(1, 0, &[1u8; 16384]), Block::Stored);
        assert_eq!(p.receive_block(1, 16384 * 9, &[2u8; 16384]), Block::Stored);
        assert_eq!(p.in_flight(), (1, 2 * 16384));
        assert_eq!(mem.bytes(), 2 * 16384);
        // A refused block costs nothing.
        assert_eq!(p.receive_block(1, 3, &[0u8; 16384]), Block::Refused);
        assert_eq!(p.receive_block(1, 16384, &[0u8; 100]), Block::Refused);
        assert_eq!(mem.bytes(), 2 * 16384);
        p.release(1, 7);
        assert_eq!(p.in_flight(), (0, 0));
        assert_eq!((mem.pieces(), mem.bytes()), (0, 0), "released, all of it");
    }

    /// Blocks arriving in any order make the same piece, byte for byte; and
    /// the piece is handed over only once it has no hole left.
    #[test]
    fn blocks_out_of_order_assemble_the_same_piece() {
        let piece: Vec<u8> = (0..40_000u32).map(|i| (i * 7 + 3) as u8).collect();
        let mut p = PiecePicker::new(1);
        let reqs = p.start_piece(0, piece.len() as u32, 16384, 1);
        assert_eq!(
            reqs,
            vec![(0, 0, 16384), (0, 16384, 16384), (0, 32768, 40_000 - 32768)]
        );
        assert!(p.take_piece_data(0).is_none(), "nothing to hand over yet");
        assert_eq!(p.receive_block(0, 32768, &piece[32768..]), Block::Stored);
        assert_eq!(p.receive_block(0, 0, &piece[..16384]), Block::Stored);
        assert!(
            p.take_piece_data(0).is_none(),
            "a hole is never handed to the disk"
        );
        assert_eq!(p.receive_block(0, 0, &piece[..16384]), Block::Duplicate);
        assert_eq!(
            p.receive_block(0, 16384, &piece[16384..32768]),
            Block::Complete
        );
        assert_eq!(p.take_piece_data(0).as_deref(), Some(&piece[..]));
        assert_eq!(p.in_flight(), (0, 0));
        assert_eq!(
            p.receive_block(0, 0, &piece[..16384]),
            Block::Refused,
            "gone once taken"
        );
    }

    /// ⭐ Endgame: a second peer joins the piece instead of resetting it, is
    /// asked only for what is missing, and the piece completes once.
    #[test]
    fn endgame_joins_a_piece_and_completes_it_once() {
        let mut p = PiecePicker::new(1);
        assert_eq!(p.start_piece(0, 32768, 16384, 1).len(), 2);
        assert_eq!(p.receive_block(0, 0, &[1u8; 16384]), Block::Stored);
        let second = p.start_piece(0, 32768, 16384, 2);
        assert_eq!(second, vec![(0, 16384, 16384)], "only the missing block");
        assert_eq!(
            p.in_flight(),
            (1, 16384),
            "the first block survived the join"
        );
        assert!(!p.wants_block(0, 0, 2), "already in");
        assert!(p.wants_block(0, 16384, 2));
        assert_eq!(p.receive_block(0, 16384, &[2u8; 16384]), Block::Complete);
        assert_eq!(
            p.receive_block(0, 16384, &[2u8; 16384]),
            Block::Duplicate,
            "the other peer's copy"
        );
        assert!(p.take_piece_data(0).is_some());
        assert!(p.take_piece_data(0).is_none(), "one piece, one hand-over");
        p.release(0, 1);
        p.release(0, 2);
        assert_eq!(p.in_flight(), (0, 0));
    }

    /// The piece stays while one owner still holds it, and goes with the last.
    /// A release that comes late cannot touch a reservation made since.
    #[test]
    fn the_last_owner_out_frees_the_piece() {
        let mut p = PiecePicker::new(2);
        p.start_piece(0, 32768, 16384, 1);
        p.start_piece(0, 32768, 16384, 2);
        p.receive_block(0, 0, &[1u8; 16384]);
        p.release(0, 1);
        assert_eq!(p.in_flight(), (1, 16384), "owner 2 is still on it");
        p.release(0, 2);
        assert_eq!(p.in_flight(), (0, 0));
        p.start_piece(0, 32768, 16384, 3);
        p.release(0, 1);
        assert!(
            p.holds(0, 3),
            "owner 1 let go long ago; 3's reservation stands"
        );
    }

    /// A torrent dropped with pieces in flight takes them out of the engine's
    /// totals; so does a removal, before the last session is gone.
    #[test]
    fn a_dropped_or_cleared_picker_gives_its_bytes_back() {
        let mem = Arc::new(PieceMem::default());
        let mut p = PiecePicker::new(4);
        p.attach_mem(mem.clone());
        p.start_piece(0, 32768, 16384, 1);
        p.receive_block(0, 0, &[1u8; 16384]);
        p.start_piece(1, 32768, 16384, 2);
        assert_eq!((mem.pieces(), mem.bytes()), (2, 16384));
        p.clear_pending();
        assert_eq!((mem.pieces(), mem.bytes()), (0, 0));
        p.start_piece(2, 32768, 16384, 1);
        p.receive_block(2, 16384, &[1u8; 16384]);
        // Attaching again, or elsewhere, moves the totals rather than doubling them.
        p.attach_mem(mem.clone());
        assert_eq!((mem.pieces(), mem.bytes()), (1, 16384));
        let other = Arc::new(PieceMem::default());
        p.attach_mem(other.clone());
        assert_eq!((mem.pieces(), mem.bytes()), (0, 0));
        assert_eq!((other.pieces(), other.bytes()), (1, 16384));
        drop(p);
        assert_eq!((other.pieces(), other.bytes()), (0, 0));
    }

    /// `set_have` frees a piece in flight, whoever holds it.
    #[test]
    fn having_a_piece_frees_its_reservation() {
        let mem = Arc::new(PieceMem::default());
        let mut p = PiecePicker::new(2);
        p.attach_mem(mem.clone());
        p.start_piece(1, 32768, 16384, 1);
        p.receive_block(1, 0, &[1u8; 16384]);
        p.set_have(1);
        assert_eq!((mem.pieces(), mem.bytes()), (0, 0));
        assert_eq!(mem.committed(), 0, "and its place in the budget");
    }

    #[test]
    fn a_piece_counts_in_the_budget_from_its_start_to_the_end_of_its_write() {
        let mem = Arc::new(PieceMem::default());
        mem.set_budget(2 * 32768);
        let mut p = PiecePicker::new(4);
        p.attach_mem(mem.clone());
        p.start_piece(0, 32768, 16384, 1);
        assert_eq!(
            mem.committed(),
            32768,
            "its full size, before a byte arrived"
        );
        assert!(p.may_start(32768), "a second one fits");
        p.start_piece(1, 32768, 16384, 2);
        assert!(!p.may_start(32768), "a third one does not");

        p.receive_block(0, 0, &[1u8; 16384]);
        p.receive_block(0, 16384, &[1u8; 16384]);
        let taken = p.take_piece(0).unwrap();
        assert_eq!(
            mem.committed(),
            2 * 32768,
            "taken for its write, still counted"
        );
        assert!(!p.may_start(32768), "a slow disk keeps the budget spent");
        drop(taken);
        assert_eq!(mem.committed(), 32768);
        assert!(p.may_start(32768), "the write returned: room again");

        p.release(1, 2);
        assert_eq!(mem.committed(), 0, "a released piece gives its place back");
    }

    #[test]
    fn a_piece_larger_than_the_budget_still_downloads_alone() {
        let mem = Arc::new(PieceMem::default());
        mem.set_budget(16384);
        let mut p = PiecePicker::new(2);
        p.attach_mem(mem.clone());
        assert!(p.may_start(32768), "nothing committed: never wedged");
        p.start_piece(0, 32768, 16384, 1);
        assert!(!p.may_start(32768));
        mem.set_budget(0);
        assert!(p.may_start(32768), "0 is no limit");
    }

    #[test]
    fn a_dropped_or_moved_picker_takes_its_reservations_with_it() {
        let mem = Arc::new(PieceMem::default());
        let other = Arc::new(PieceMem::default());
        let mut p = PiecePicker::new(2);
        p.attach_mem(mem.clone());
        p.start_piece(0, 32768, 16384, 1);
        p.attach_mem(other.clone());
        assert_eq!((mem.committed(), other.committed()), (0, 32768));
        drop(p);
        assert_eq!(other.committed(), 0);
    }
}

#[cfg(test)]
mod order_tests {
    use super::*;
    use std::path::PathBuf;

    fn file(offset: u64, length: u64) -> FileEntry {
        FileEntry {
            path: PathBuf::from(format!("f{offset}")),
            offset,
            length,
        }
    }

    /// A peer that has every piece.
    fn all(n: u32) -> Vec<u8> {
        vec![0xff; (n as usize).div_ceil(8)]
    }

    /// Availability per piece, as HAVE messages would build it.
    fn picker_with_avail(avail: &[u16]) -> PiecePicker {
        let mut p = PiecePicker::new(avail.len() as u32);
        for (i, &a) in avail.iter().enumerate() {
            for _ in 0..a {
                p.add_have(i as u32);
            }
        }
        p
    }

    fn ordered(p: &mut PiecePicker, o: &DownloadOrder, files: &[FileEntry], pl: u32) {
        let n = p.num_pieces;
        p.set_order(PickOrder::build(o, files, pl, n));
    }

    /// ⭐ The default order is not an order: building it allocates nothing,
    /// and the picker picks what it picked before these settings existed --
    /// on a fixed scenario with one rarest piece, that piece, every time.
    #[test]
    fn default_order_picks_exactly_as_before() {
        let files = [file(0, 8 * 16)];
        assert!(PickOrder::build(&DownloadOrder::default(), &files, 16, 8).is_none());
        let explicit_normal = DownloadOrder {
            file_prio: vec![PRIO_NORMAL],
            ..Default::default()
        };
        assert!(explicit_normal.is_default());
        assert!(PickOrder::build(&explicit_normal, &files, 16, 8).is_none());

        // Forty pieces, so the endgame (last sixteen) stays out of it.
        let mut avail = vec![5u16; 40];
        avail[4] = 1;
        avail[11] = 2;
        avail[27] = 3;
        let mut p = picker_with_avail(&avail);
        p.set_have(4);
        p.begin_piece_for_test(11, 16, 16);
        ordered(&mut p, &DownloadOrder::default(), &[file(0, 40 * 16)], 16);
        assert!(p.order.is_none());
        for _ in 0..50 {
            // 4 is held, 11 reserved: the rarest left is 27.
            assert_eq!(p.pick_piece(&all(40)), Some(27));
        }
    }

    #[test]
    fn sequential_takes_pieces_in_order_with_several_in_flight() {
        let files = [file(0, 40 * 16)];
        let mut p = picker_with_avail(&[5; 40]);
        p.add_have(30); // rarest-first would pick anything but 30
        let o = DownloadOrder {
            sequential: true,
            ..Default::default()
        };
        ordered(&mut p, &o, &files, 16);
        assert_eq!(p.pick_piece(&all(40)), Some(0));
        p.begin_piece_for_test(0, 16, 16);
        assert_eq!(
            p.pick_piece(&all(40)),
            Some(1),
            "the next one, while 0 is in flight"
        );
        p.begin_piece_for_test(1, 16, 16);
        p.set_have(2);
        assert_eq!(p.pick_piece(&all(40)), Some(3));
        // A peer that lacks 3 is asked for the next piece it does have.
        let mut has = all(40);
        has[0] &= !(1 << 4);
        assert_eq!(p.pick_piece(&has), Some(4));
    }

    #[test]
    fn sequential_keeps_the_endgame() {
        let files = [file(0, 20 * 16)];
        let mut p = PiecePicker::new(20);
        for i in 0..18 {
            p.set_have(i);
        }
        ordered(
            &mut p,
            &DownloadOrder {
                sequential: true,
                ..Default::default()
            },
            &files,
            16,
        );
        p.begin_piece_for_test(18, 16, 16);
        p.begin_piece_for_test(19, 16, 16);
        // Two left, both reserved: endgame lets another peer race for them.
        assert_eq!(p.pick_piece(&all(20)), Some(18));
    }

    /// A hundred pieces, `pending` of the last ones reserved by a different
    /// slow owner each (ids 100..), the rest held.
    fn stalled_end(pending: u32) -> PiecePicker {
        let mut p = PiecePicker::new(100);
        for i in 0..(100 - pending) {
            p.set_have(i);
        }
        for i in (100 - pending)..100 {
            p.start_piece(i, 16, 16, 100 + i as u64);
        }
        p
    }

    /// ⭐ The stall this guards: 31 pieces left (more than the old sixteen),
    /// each reserved by a slow peer. Every other peer was told "nothing for
    /// you", so complete peers were never even asked. No piece is free: the
    /// endgame starts, whatever the count.
    #[test]
    fn endgame_starts_when_no_piece_is_free_whatever_the_count() {
        let p = stalled_end(31);
        let pick = p.pick_piece_for(&all(100), Some(1));
        assert!(matches!(pick, Some(69..=99)), "{pick:?}");
        assert!(p.pick_piece(&all(100)).is_some());
        // A free piece still comes first: the endgame is for when none is.
        let mut q = PiecePicker::new(100);
        for i in 0..60 {
            q.set_have(i);
        }
        for i in 70..100 {
            q.start_piece(i, 16, 16, 100 + i as u64);
        }
        for _ in 0..50 {
            assert!(matches!(
                q.pick_piece_for(&all(100), Some(1)),
                Some(60..=69)
            ));
        }
    }

    /// The endgame is the TORRENT's, not the peer's: eighty pieces are free,
    /// and a peer that only has pieces other peers are already fetching gets
    /// nothing, rather than a duplicate of somebody's piece.
    #[test]
    fn a_peer_whose_pieces_are_all_reserved_gets_nothing_while_others_are_free() {
        let mut p = PiecePicker::new(100);
        for i in 0..10 {
            p.set_have(i);
        }
        for i in 10..20 {
            p.start_piece(i, 16, 16, 100 + i as u64);
        }
        let mut partial = vec![0u8; 13];
        for i in 10..20usize {
            partial[i / 8] |= 1 << (7 - i % 8);
        }
        assert_eq!(p.pick_piece_for(&partial, Some(1)), None);
        assert_eq!(p.pick_piece(&partial), None);
        // A peer with a free piece still gets it.
        assert!(matches!(
            p.pick_piece_for(&all(100), Some(1)),
            Some(20..=99)
        ));
        // Reserve the rest: no piece is free, and the same peer is now sent
        // to help.
        for i in 20..100 {
            p.start_piece(i, 16, 16, 100 + i as u64);
        }
        assert!(matches!(p.pick_piece_for(&partial, Some(1)), Some(10..=19)));
    }

    /// The counter behind the global test follows every way `have` changes.
    #[test]
    fn the_have_count_follows_every_writer() {
        let mut p = PiecePicker::new(10);
        p.set_have(1);
        p.set_have(1);
        assert_eq!(p.num_have(), 1);
        p.import_bitfield(&[0b0110_0000, 0]);
        assert_eq!(p.num_have(), 2);
        p.clear_have(1);
        p.clear_have(1);
        assert_eq!(p.num_have(), 1);
        p.reset_have();
        assert_eq!(p.num_have(), 0);
        // A reservation on a piece we hold is not one on a piece we lack:
        // piece 9 is still free, so a peer with pieces 1..=8 (all reserved by
        // others) is not in the endgame.
        p.set_have(0);
        for i in 0..9 {
            p.start_piece(i, 16, 16, 7 + i as u64);
        }
        let partial = [0b0111_1111, 0b1000_0000];
        assert_eq!(p.pick_piece_for(&partial, Some(1)), None);
        p.start_piece(9, 16, 16, 99);
        assert!(p.pick_piece_for(&partial, Some(1)).is_some());
    }

    /// The same under a sequential order: lowest index among the fewest owners.
    #[test]
    fn endgame_under_sequential_order_takes_the_lowest_piece() {
        let mut p = stalled_end(31);
        ordered(
            &mut p,
            &DownloadOrder {
                sequential: true,
                ..Default::default()
            },
            &[file(0, 100 * 16)],
            16,
        );
        assert_eq!(p.pick_piece_for(&all(100), Some(1)), Some(69));
    }

    /// A piece with `MAX_PIECE_OWNERS` owners takes no more; one fewer does.
    #[test]
    fn a_piece_at_the_owner_cap_is_not_handed_to_one_more() {
        let mut p = PiecePicker::new(2);
        p.set_have(0);
        for o in 1..MAX_PIECE_OWNERS as u64 {
            p.start_piece(1, 16, 16, o);
        }
        assert_eq!(p.pick_piece_for(&all(2), Some(50)), Some(1), "room left");
        p.start_piece(1, 16, 16, MAX_PIECE_OWNERS as u64);
        assert_eq!(p.pick_piece_for(&all(2), Some(50)), None, "full");
        assert_eq!(p.pick_piece(&all(2)), None, "full, whoever asks");
    }

    /// The fewest owners first.
    #[test]
    fn endgame_prefers_the_piece_with_fewest_owners() {
        let mut p = PiecePicker::new(3);
        p.set_have(0);
        p.start_piece(1, 16, 16, 10);
        p.start_piece(1, 16, 16, 11);
        p.start_piece(2, 16, 16, 12);
        for _ in 0..30 {
            assert_eq!(p.pick_piece_for(&all(3), Some(50)), Some(2));
        }
    }

    /// A peer is never handed the piece it already owns: with A (its own) and
    /// B reserved, it gets B; with only its own left, nothing.
    #[test]
    fn a_peer_is_never_handed_its_own_piece() {
        let mut p = PiecePicker::new(3);
        p.set_have(0);
        p.start_piece(1, 16, 16, 7); // A: owner 7's own
        p.start_piece(2, 16, 16, 8); // B
        for _ in 0..30 {
            assert_eq!(p.pick_piece_for(&all(3), Some(7)), Some(2));
        }
        p.set_have(2);
        assert_eq!(p.pick_piece_for(&all(3), Some(7)), None, "only its own");
        assert_eq!(
            p.pick_piece_for(&all(3), Some(9)),
            Some(1),
            "another peer may"
        );
    }

    /// A piece on parole has one fetcher, endgame or not.
    #[test]
    fn endgame_leaves_a_parole_piece_alone() {
        let mut p = PiecePicker::new(2);
        p.set_have(0);
        p.start_piece(1, 16, 16, 7);
        p.put_on_parole(1);
        assert_eq!(p.pick_piece_for(&all(2), Some(8)), None);
    }

    #[test]
    fn high_priority_file_comes_before_normal_and_rarity_breaks_ties() {
        // Three files of four pieces each.
        let files = [file(0, 64), file(64, 64), file(128, 64)];
        // The rarest pieces are in file 0; file 2's rarest is piece 9.
        let mut p = picker_with_avail(&[1, 1, 1, 1, 4, 4, 4, 4, 3, 2, 3, 3]);
        let mut o = DownloadOrder::default();
        o.set_file_priority(2, 3, PRIO_HIGH);
        ordered(&mut p, &o, &files, 16);
        assert_eq!(p.pick_piece(&all(12)), Some(9));
        for i in 8..12 {
            p.set_have(i);
        }
        // File 2 done: back to rarest first among the normal ones.
        let pick = p.pick_piece(&all(12)).unwrap();
        assert!(pick < 4, "{pick}");
        // Maximal beats high.
        let mut q = picker_with_avail(&[1; 12]);
        o.set_file_priority(1, 3, PRIO_MAX);
        ordered(&mut q, &o, &files, 16);
        assert!((4..8).contains(&q.pick_piece(&all(12)).unwrap()));
    }

    #[test]
    fn a_piece_shared_by_two_files_takes_the_higher_priority() {
        // Piece 1 holds the end of file 0 and the start of file 1.
        let files = [file(0, 24), file(24, 40)];
        let mut p = picker_with_avail(&[1, 9, 1, 1]);
        let mut o = DownloadOrder::default();
        o.set_file_priority(0, 2, PRIO_MAX);
        ordered(&mut p, &o, &files, 16);
        // File 0 spans pieces 0 and 1: 0 is rarer, then 1 despite its 9 copies.
        assert_eq!(p.pick_piece(&all(4)), Some(0));
        p.set_have(0);
        assert_eq!(p.pick_piece(&all(4)), Some(1));
    }

    #[test]
    fn first_and_last_piece_of_each_file_come_first() {
        let files = [file(0, 10 * 16), file(160, 10 * 16)];
        // The middle pieces are the rarest.
        let mut avail = vec![1u16; 20];
        for (i, a) in avail.iter_mut().enumerate() {
            if [0, 9, 10, 19].contains(&i) {
                *a = 8;
            }
        }
        let mut p = picker_with_avail(&avail);
        let o = DownloadOrder {
            first_last: true,
            ..Default::default()
        };
        ordered(&mut p, &o, &files, 16);
        let mut got = Vec::new();
        for _ in 0..4 {
            let pick = p.pick_piece(&all(20)).unwrap();
            p.begin_piece_for_test(pick, 16, 16);
            got.push(pick);
        }
        got.sort();
        assert_eq!(got, vec![0, 9, 10, 19]);
        // With sequential, the ends first, then in order.
        let mut q = PiecePicker::new(20);
        ordered(
            &mut q,
            &DownloadOrder {
                sequential: true,
                first_last: true,
                ..Default::default()
            },
            &files,
            16,
        );
        let mut seq = Vec::new();
        for _ in 0..6 {
            let pick = q.pick_piece(&all(20)).unwrap();
            q.begin_piece_for_test(pick, 16, 16);
            seq.push(pick);
        }
        assert_eq!(seq, vec![0, 9, 10, 19, 1, 2]);
    }

    /// Priority 0 does not exist here: nothing can make a file be skipped.
    #[test]
    fn priority_zero_is_never_stored() {
        let mut o = DownloadOrder::default();
        o.set_file_priority(0, 2, 0);
        assert!(o.is_default());
        o.set_file_priority(1, 2, PRIO_HIGH);
        o.set_file_priority(1, 2, PRIO_NORMAL);
        assert!(
            o.file_prio.is_empty(),
            "back to all-normal is back to nothing stored"
        );
    }
}

#[cfg(test)]
mod ceiling_tests {
    use super::memory_ceiling_at;
    use std::path::{Path, PathBuf};

    const GIB: u64 = 1 << 30;

    /// A fake / with a 64 GiB machine and the given cgroup files.
    fn fake_root(tag: &str, self_cgroup: &str, files: &[(&str, &str)]) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("typhon-ceiling-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let put = |rel: &str, body: &str| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        };
        put(
            "proc/meminfo",
            "MemTotal:       67108864 kB\nMemFree:  1024 kB\n",
        );
        put("proc/self/cgroup", self_cgroup);
        for (rel, body) in files {
            put(rel, body);
        }
        root
    }

    fn done(root: &Path) {
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_service_limit_below_the_cgroup_root_bounds_the_budget() {
        // systemd MemoryMax=2G: the limit sits on the service's own cgroup,
        // the root of the hierarchy has no memory.max at all.
        let root = fake_root(
            "unit",
            "0::/system.slice/hydranos.service\n",
            &[
                ("sys/fs/cgroup/system.slice/memory.max", "max\n"),
                (
                    "sys/fs/cgroup/system.slice/hydranos.service/memory.max",
                    "2147483648\n",
                ),
            ],
        );
        assert_eq!(memory_ceiling_at(&root), Some(2 * GIB));
        done(&root);
    }

    #[test]
    fn the_tightest_limit_on_the_way_up_wins() {
        let root = fake_root(
            "parent",
            "0::/machine.slice/box\n",
            &[
                ("sys/fs/cgroup/machine.slice/memory.max", "1073741824\n"),
                ("sys/fs/cgroup/machine.slice/box/memory.max", "max\n"),
            ],
        );
        assert_eq!(memory_ceiling_at(&root), Some(GIB));
        done(&root);
    }

    #[test]
    fn a_container_without_a_limit_falls_back_to_the_machine() {
        // Docker with its own cgroup namespace: the container is "/", and an
        // unset limit reads "max".
        let root = fake_root(
            "nolimit",
            "0::/\n",
            &[("sys/fs/cgroup/memory.max", "max\n")],
        );
        assert_eq!(memory_ceiling_at(&root), Some(64 * GIB));
        done(&root);
    }

    #[test]
    fn a_container_limit_still_counts() {
        let root = fake_root(
            "box",
            "0::/\n",
            &[("sys/fs/cgroup/memory.max", "4294967296\n")],
        );
        assert_eq!(memory_ceiling_at(&root), Some(4 * GIB));
        done(&root);
    }

    #[test]
    fn a_cgroup_v1_limit_still_counts() {
        let root = fake_root(
            "v1",
            "4:memory:/\n",
            &[("sys/fs/cgroup/memory/memory.limit_in_bytes", "3221225472\n")],
        );
        assert_eq!(memory_ceiling_at(&root), Some(3 * GIB));
        done(&root);
    }
}

#[cfg(test)]
mod have_map_tests {
    use super::*;

    /// Lengths either side of the 64-bit word the bits are packed in.
    const LENGTHS: [u32; 7] = [1, 7, 8, 63, 64, 65, 130];

    #[test]
    fn a_piece_is_held_once_set_and_not_before() {
        for n in LENGTHS {
            let mut p = PiecePicker::new(n);
            for i in 0..n {
                assert!(!p.has_piece(i));
            }
            p.set_have(n - 1);
            assert!(p.has_piece(n - 1), "n={n}");
            assert_eq!(p.num_have(), 1);
            p.set_have(n - 1);
            assert_eq!(p.num_have(), 1, "setting twice counts once (n={n})");
            assert!(n == 1 || !p.has_piece(0));
        }
    }

    #[test]
    fn a_piece_out_of_range_is_ignored_and_not_held() {
        for n in LENGTHS {
            let mut p = PiecePicker::new(n);
            p.set_have(n);
            p.set_have(n + 63);
            p.clear_have(n);
            assert_eq!(p.num_have(), 0, "n={n}");
            assert!(!p.has_piece(n));
            assert!(!p.has_piece(u32::MAX));
        }
    }

    #[test]
    fn clearing_a_piece_takes_it_back_once() {
        for n in LENGTHS {
            let mut p = PiecePicker::new(n);
            p.set_have(0);
            p.clear_have(0);
            p.clear_have(0);
            assert_eq!(p.num_have(), 0, "n={n}");
            assert!(!p.has_piece(0));
        }
    }

    #[test]
    fn complete_means_every_piece_and_no_padding_bit_counts() {
        for n in LENGTHS {
            let mut p = PiecePicker::new(n);
            assert!(!p.is_complete(), "n={n}");
            for i in 0..n - 1 {
                p.set_have(i);
            }
            assert!(!p.is_complete(), "one short (n={n})");
            p.set_have(n - 1);
            assert!(p.is_complete(), "n={n}");
            assert_eq!(p.num_have(), n);
            p.clear_have(n / 2);
            assert!(!p.is_complete(), "a piece taken back (n={n})");
        }
    }

    #[test]
    fn a_bitfield_goes_in_and_comes_out_the_same() {
        for n in LENGTHS {
            let mut p = PiecePicker::new(n);
            let bytes = (n as usize).div_ceil(8);
            let mut bf = vec![0u8; bytes];
            for i in (0..n as usize).step_by(3) {
                bf[i / 8] |= 1 << (7 - i % 8);
            }
            p.import_bitfield(&bf);
            assert_eq!(p.export_bitfield(), bf, "n={n}");
            assert_eq!(p.num_have() as usize, (0..n as usize).step_by(3).count());
            p.import_bitfield(&bf);
            assert_eq!(
                p.num_have() as usize,
                (0..n as usize).step_by(3).count(),
                "twice"
            );
        }
    }

    #[test]
    fn a_bitfield_longer_than_the_torrent_sets_nothing_past_it() {
        let mut p = PiecePicker::new(10);
        p.import_bitfield(&[0xFF, 0xFF, 0xFF]);
        assert_eq!(p.num_have(), 10);
        assert!(p.is_complete());
        assert_eq!(p.export_bitfield(), vec![0xFF, 0b1100_0000]);
    }

    #[test]
    fn a_reset_forgets_everything() {
        for n in LENGTHS {
            let mut p = PiecePicker::new(n);
            for i in 0..n {
                p.set_have(i);
            }
            p.reset_have();
            assert_eq!(p.num_have(), 0, "n={n}");
            assert!(!p.has_piece(0));
            assert!(!p.is_complete());
        }
    }
}

#[cfg(test)]
impl PiecePicker {
    /// How many peers have this piece, as `pick_piece` sees it.
    fn availability_of(&self, i: usize) -> u16 {
        self.availability.get(i)
    }

    /// Whether the per-piece counters are held in memory right now.
    fn availability_allocated(&self) -> bool {
        self.availability.is_held()
    }
}

#[cfg(test)]
mod availability_tests {
    use super::*;

    /// A small deterministic generator: the sequences are the same on every run.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n.max(1)
        }
    }

    fn bits(rng: &mut Rng, n: u32) -> Vec<u8> {
        // Sometimes shorter or longer than the torrent: peers send both.
        let len = (n as usize).div_ceil(8);
        let len = match rng.below(4) {
            0 => len.saturating_sub(1),
            1 => len + 1,
            _ => len,
        };
        let density = rng.below(4);
        (0..len)
            .map(|_| match density {
                0 => 0,
                1 => 0xFF,
                _ => rng.next() as u8,
            })
            .collect()
    }

    /// Every piece's count and the folded stats, against a plain vector that
    /// is what the picker used to be.
    fn agree(p: &PiecePicker, model: &[u16], n: u32, step: usize) {
        for (i, &m) in model.iter().enumerate().take(n as usize) {
            assert_eq!(p.availability_of(i), m, "piece {i} at step {step}");
        }
        let (mut min, mut max, mut sum) = (u32::MAX, 0u32, 0u64);
        for (i, &m) in model.iter().enumerate().take(n as usize) {
            let a = m as u32 + p.has_piece(i as u32) as u32;
            min = min.min(a);
            max = max.max(a);
            sum += a as u64;
        }
        let want = if n == 0 { (0, 0, 0) } else { (min, max, sum) };
        assert_eq!(p.availability_stats(), want, "stats at step {step}");
    }

    #[test]
    fn counts_follow_a_plain_vector_through_any_sequence_of_operations() {
        for seed in 1..=60u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let n = [0u32, 1, 7, 8, 63, 64, 65, 130, 257][rng.below(9) as usize];
            let mut p = PiecePicker::new(n);
            let mut model = vec![0u16; n as usize];
            // The bitfields currently "connected", so removals are mostly
            // balanced, as a session's are; some are not.
            let mut live: Vec<Vec<u8>> = Vec::new();
            for step in 0..400 {
                match rng.below(10) {
                    0 | 1 => {
                        let bf = bits(&mut rng, n);
                        p.add_bitfield(&bf);
                        apply(&mut model, &bf, n, 1);
                        live.push(bf);
                    }
                    2 | 3 if !live.is_empty() => {
                        let k = rng.below(live.len() as u64) as usize;
                        let bf = live.swap_remove(k);
                        p.remove_bitfield(&bf);
                        apply(&mut model, &bf, n, -1);
                    }
                    4 => {
                        // A removal nobody added: counts stop at zero.
                        let bf = bits(&mut rng, n);
                        p.remove_bitfield(&bf);
                        apply(&mut model, &bf, n, -1);
                    }
                    5 => {
                        let piece = rng.below(n as u64 + 3) as u32;
                        p.add_have(piece);
                        if (piece as usize) < model.len() {
                            model[piece as usize] = model[piece as usize].saturating_add(1);
                        }
                    }
                    6 => {
                        p.set_have(rng.below(n as u64 + 1) as u32);
                    }
                    7 => p.clear_have(rng.below(n as u64 + 1) as u32),
                    8 => {
                        // A peer that lost a piece (BEP 54), counted or not.
                        let piece = rng.below(n as u64 + 3) as u32;
                        p.remove_have(piece);
                        if let Some(m) = model.get_mut(piece as usize) {
                            *m = m.saturating_sub(1);
                        }
                    }
                    _ => {
                        if rng.below(8) == 0 {
                            p.reset_have();
                        }
                    }
                }
                agree(&p, &model, n, step);
            }
            // Everyone leaves: nothing may be left over.
            for bf in live.drain(..) {
                p.remove_bitfield(&bf);
                apply(&mut model, &bf, n, -1);
            }
            agree(&p, &model, n, 9999);
        }
    }

    fn apply(model: &mut [u16], bf: &[u8], n: u32, by: i32) {
        for (i, m) in model.iter_mut().enumerate().take(n as usize) {
            if i / 8 < bf.len() && (bf[i / 8] >> (7 - i % 8)) & 1 == 1 {
                *m = if by > 0 {
                    m.saturating_add(1)
                } else {
                    m.saturating_sub(1)
                };
            }
        }
    }

    #[test]
    fn a_count_stops_at_the_top_and_comes_back_down_one_at_a_time() {
        let mut p = PiecePicker::new(3);
        for _ in 0..70_000 {
            p.add_have(1);
        }
        assert_eq!(p.availability_of(1), u16::MAX);
        p.remove_bitfield(&[0b0100_0000]);
        assert_eq!(p.availability_of(1), u16::MAX - 1);
    }

    #[test]
    fn a_removal_nobody_added_changes_nothing() {
        let mut p = PiecePicker::new(10);
        p.remove_bitfield(&[0xFF, 0xFF]);
        for i in 0..10 {
            assert_eq!(p.availability_of(i), 0);
        }
        p.add_have(4);
        assert_eq!(p.availability_of(4), 1);
    }

    #[test]
    fn a_peer_that_sent_have_none_then_have_is_counted_and_taken_back() {
        // No bitfield was ever added for it: its Haves are what it holds.
        let mut p = PiecePicker::new(16);
        p.add_have(3);
        p.add_have(9);
        assert_eq!(p.availability_of(3), 1);
        p.remove_bitfield(&[0b0001_0000, 0b0100_0000]);
        assert_eq!(p.availability_of(3), 0);
        assert_eq!(p.availability_of(9), 0);
        p.add_have(3);
        assert_eq!(p.availability_of(3), 1, "counts again after being emptied");
    }

    #[test]
    fn the_counters_are_held_only_while_a_peer_holds_something() {
        let mut p = PiecePicker::new(1_000);
        assert!(!p.availability_allocated(), "idle: nothing held");
        p.add_bitfield(&[0xFF; 125]);
        assert!(p.availability_allocated());
        p.remove_bitfield(&[0xFF; 125]);
        assert!(!p.availability_allocated(), "the last peer left: released");
        p.add_have(0);
        assert!(p.availability_allocated());
        p.remove_bitfield(&[0b1000_0000]);
        assert!(!p.availability_allocated());
    }

    #[test]
    fn a_second_peer_keeps_the_counters_when_the_first_leaves() {
        let mut p = PiecePicker::new(16);
        p.add_bitfield(&[0xFF, 0xFF]);
        p.add_bitfield(&[0x0F, 0x00]);
        p.remove_bitfield(&[0xFF, 0xFF]);
        assert!(p.availability_allocated());
        assert_eq!(p.availability_of(7), 1);
        assert_eq!(p.availability_of(0), 0);
    }
}
