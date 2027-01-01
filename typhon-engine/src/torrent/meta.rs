use bytes::Bytes;
use parking_lot::RwLock;
use std::path::PathBuf;
use std::sync::atomic::{
    AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering,
};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::broadcast;

use super::piece_picker::PiecePicker;
use super::rate::RateTracker;

pub type InfoHash = [u8; 20];

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TorrentStatus {
    Stopped = 0,
    Checking = 1,
    Downloading = 2,
    Seeding = 3,
    /// The data is gone: a read hit ENOENT, so we cannot honour a single
    /// request on this torrent. Set once, by the serve path, and never
    /// cleared on its own — nothing retries a torrent it refuses to serve.
    /// A recheck is what brings it back, same as qBittorrent's missing-files.
    Error = 4,
}

/// A torrent held while a job proves the files it shares with another one.
///
/// Dropping it lifts the hold, whatever way the job ended (done, failed, left
/// early, panicked, or its thread never started): a torrent can not stay held
/// for good. See `TorrentState::hold_for_proof`.
#[must_use = "the hold ends when this is dropped"]
pub struct ProofHold(Arc<TorrentState>, u64);

impl ProofHold {
    /// A stop has called this proof off since the hold was taken: the job
    /// must leave without proving, rechecking or starting anything.
    pub fn cancelled(&self) -> bool {
        self.0.check_gen.load(Ordering::SeqCst) != self.1
    }

    /// The proof waits for its turn on the disk until this is dropped.
    pub fn waiting(&self) -> CheckWait {
        self.0.wait_for_check()
    }

    /// The torrent this hold is on: after an engine move, the copy the
    /// target engine adopted (see `pathclaim::hand_over`).
    pub fn torrent(&self) -> &Arc<TorrentState> {
        &self.0
    }
}

/// A check (recheck or proof) of this torrent is waiting for its turn on the
/// disk while this lives: the torrent is shown waiting for its check, not
/// checking. Dropped the moment the check has its turn, or gives up.
#[must_use = "the wait ends when this is dropped"]
pub struct CheckWait(Arc<TorrentState>);

impl Drop for CheckWait {
    fn drop(&mut self) {
        self.0.check_waiting.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Drop for ProofHold {
    fn drop(&mut self) {
        self.0.proof_holds.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Per file of a torrent, whether a piece written into it must be compared with
/// what the disk holds instead of written: the file existed when the torrent
/// first touched it AND has another hardlink or is named by another torrent.
/// A file the torrent creates itself is never one (nothing else can name it
/// yet), so a normal download asks once per file and compares nothing.
#[derive(Debug, Default)]
pub struct WriteVerdicts {
    pub files: std::collections::HashMap<PathBuf, bool>,
    /// The files other torrents name, asked once, for the first existing file
    /// that no hardlink gives away.
    pub claimed: Option<Arc<std::collections::HashSet<PathBuf>>>,
}

/// The files of a torrent given a folder of its own (path claim) that were
/// already on the disk at the path it asked for, named by no torrent, and that
/// the proof hardlinked into that folder. Such a file is this torrent's alone
/// to give up: when a piece it fetched carries other bytes than the linked file
/// holds (an edge byte the proof could not read, the neighbour being absent),
/// `write_piece` removes the torrent's own name for it (never the original
/// one), counts its pieces as missing again and downloads it into a new file of
/// that folder, instead of refusing the piece and parking the torrent.
///
/// In memory only. After a restart the link is still there with two names, so
/// the write path compares and refuses as it does for any shared file: the
/// torrent is parked, nothing is written. Safe; only the way out is lost.
#[derive(Debug, Default)]
pub struct FreeLinks {
    /// The save path the links were made in. A torrent moved since is not
    /// undone: the name below its new save path may be another file's.
    pub at: PathBuf,
    /// Still linked (paths below the save path, as `FileOp::path`).
    pub linked: std::collections::HashSet<PathBuf>,
    /// Unlinked by `write_piece`: the file under that name is now the
    /// torrent's own download, and the guard set before is not about it.
    /// Kept for good: every write into it opens the file fresh, since a read
    /// racing the unlink may have put the old inode's handle back in the
    /// descriptor cache.
    pub undone: std::collections::HashSet<PathBuf>,
    /// The ones of `undone` whose guard is lifted and whose cached bytes are
    /// dropped: done once, after the first piece written into the new file,
    /// rather than over the whole file at every piece.
    pub settled: std::collections::HashSet<PathBuf>,
    /// How many times a given-up file was settled. Read by the tests.
    pub settlements: u32,
}

#[derive(Debug, Clone)]
pub struct FileEntry {
    pub path: PathBuf,
    pub offset: u64,
    pub length: u64,
}

#[derive(Debug, Clone, Default)]
pub struct TorrentMeta {
    pub info_hash: InfoHash,
    pub name: String,
    /// How many pieces this torrent has. The 20-byte SHA-1 of each one is
    /// NOT kept here -- see `TorrentState::piece_hash`. Every caller but the
    /// two that actually verify data wants this count and nothing more.
    pub num_pieces: u32,
    pub piece_length: u32,
    pub total_size: u64,
    pub files: Vec<FileEntry>,
    /// The tiers the .torrent lists. Moved into `TorrentState::live_trackers`
    /// when a state is built, and EMPTY on `TorrentState::meta` from then on:
    /// a second copy of every announce URL on every torrent bought nothing.
    ///
    /// Not `pub`, so nothing outside this crate can read a live torrent's
    /// (empty) copy by mistake: parsed metainfo hands its tiers over with
    /// `into_trackers` / `take_trackers`, which need the value itself, and a
    /// live torrent's `meta` sits behind an `Arc`.
    pub(crate) trackers: Vec<Vec<String>>,
    /// BEP 19 `url-list`: HTTP mirrors that serve this torrent's payload.
    /// Empty for almost every torrent (an empty Vec is 24 bytes), which is
    /// what makes carrying it on a million-torrent catalogue affordable.
    pub url_list: Vec<String>,
    pub private: bool,
    /// True when the torrent's info dict has a `files` key (even with a
    /// single entry). In that case, the on-disk path is `name/<file path>`.
    /// False for old-style single-file torrents (just the `length` key);
    /// there the on-disk path is simply `name` at save_path root.
    pub multi_file: bool,
    /// Size in bytes of the raw info dict this torrent was parsed from.
    /// Advertised as BEP 9 `metadata_size` so peers know they can fetch the
    /// dict from us. Only the length is kept: the bytes themselves are re-read
    /// from the .torrent on demand, because holding them for every torrent
    /// would cost far more RAM than serving them is worth.
    pub info_dict_len: u32,
    /// A v2-only torrent (BEP 52): pieces are checked against SHA-256 merkle
    /// hashes, and `info_hash` is the truncated SHA-256 of the info dict. A
    /// hybrid is `false` -- it is checked through its v1 hashes, which cover
    /// every byte.
    pub v2: bool,
    /// Where this torrent's files are NOW, for the ones renamed after it was
    /// added (see `disk_rel`). Empty for nearly every torrent: one word.
    pub renames: FileRenames,
}

/// The paths a stopped torrent's files were given in place of the ones its
/// .torrent names: index into `files` -> path below the SAVE PATH, folder
/// included (a file may sit under another folder than the .torrent's).
///
/// Interior-mutable because `meta` is shared; cloned by value, never shared,
/// so a copy of a meta cannot rename the original's files.
#[derive(Default)]
#[allow(clippy::box_collection)] // boxed: one word on the many torrents with no rename
pub struct FileRenames(RwLock<Option<Box<std::collections::BTreeMap<usize, PathBuf>>>>);

impl Clone for FileRenames {
    fn clone(&self) -> Self {
        Self(RwLock::new(self.0.read().clone()))
    }
}

impl std::fmt::Debug for FileRenames {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.read().fmt(f)
    }
}

/// Every torrent that had a file renamed in this process, by info hash. The
/// store indexes each torrent by the top-level entry its .torrent gives; a
/// renamed one may sit under another, so a lookup that narrows by that entry
/// adds these back. Only ever grows (a torrent whose rename is undone stays
/// listed, which costs a check, never a miss) and is small: renames are rare.
static RENAMED: OnceLock<Mutex<std::collections::HashSet<InfoHash>>> = OnceLock::new();

fn note_renamed(ih: &InfoHash) {
    let set = RENAMED.get_or_init(Default::default);
    let mut g = match set.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    g.insert(*ih);
}

/// The info hashes `note_renamed` has seen.
pub fn ever_renamed() -> Vec<InfoHash> {
    match RENAMED.get() {
        Some(set) => match set.lock() {
            Ok(g) => g.iter().copied().collect(),
            Err(e) => e.into_inner().iter().copied().collect(),
        },
        None => Vec::new(),
    }
}

impl TorrentMeta {
    /// Read tiers from freshly parsed metainfo before network admission.
    /// Live torrents keep their current tiers in `TorrentState::live_trackers`.
    pub fn tracker_tiers(&self) -> &[Vec<String>] {
        &self.trackers
    }

    /// Hand over the parsed tracker tiers.
    pub fn into_trackers(self) -> Vec<Vec<String>> {
        self.trackers
    }

    /// `into_trackers`, keeping the rest.
    pub fn take_trackers(&mut self) -> Vec<Vec<String>> {
        std::mem::take(&mut self.trackers)
    }

    /// The same metainfo listing `tiers`, for one built by hand.
    pub fn with_trackers(mut self, tiers: Vec<Vec<String>>) -> Self {
        self.trackers = tiers;
        self
    }

    /// The path file `i` has when nothing was renamed: `name/<path>` for a
    /// multi-file torrent, the file's own name for a single-file one.
    fn original_rel(&self, i: usize) -> PathBuf {
        match self.files.get(i) {
            Some(f) if self.multi_file => PathBuf::from(&self.name).join(&f.path),
            Some(f) => f.path.clone(),
            None => PathBuf::new(),
        }
    }

    /// Where file `i` is, below the save path: the path it was renamed to,
    /// else the one the .torrent gives. EVERYTHING that touches a torrent's
    /// files on disk asks here (or `disk_path`); the .torrent's own path
    /// (`files[i].path`) stays what web seeds and the exported metainfo are
    /// built from.
    pub fn disk_rel(&self, i: usize) -> PathBuf {
        if let Some(map) = self.renames.0.read().as_deref() {
            if let Some(p) = map.get(&i) {
                return p.clone();
            }
        }
        self.original_rel(i)
    }

    /// `disk_rel` of every file, in order.
    pub fn disk_rels(&self) -> Vec<PathBuf> {
        (0..self.files.len()).map(|i| self.disk_rel(i)).collect()
    }

    /// The first component every file's path starts with: the folder of a
    /// multi-file torrent, the file of a single-file one. `None` when the
    /// files no longer share one.
    pub fn common_root(&self) -> Option<std::ffi::OsString> {
        let mut root: Option<std::ffi::OsString> = None;
        for i in 0..self.files.len() {
            let first = self
                .disk_rel(i)
                .components()
                .next()?
                .as_os_str()
                .to_os_string();
            match &root {
                None => root = Some(first),
                Some(r) if *r == first => {}
                Some(_) => return None,
            }
        }
        root
    }

    /// `common_root` as the .torrent gives it, whatever was renamed since: the
    /// key the store indexes a torrent's top-level entry by. A torrent that
    /// was ever renamed is listed by `ever_renamed`, because for it this may
    /// no longer be the entry on disk.
    pub fn original_common_root(&self) -> Option<std::ffi::OsString> {
        let mut root: Option<std::ffi::OsString> = None;
        for i in 0..self.files.len() {
            let first = self
                .original_rel(i)
                .components()
                .next()?
                .as_os_str()
                .to_os_string();
            match &root {
                None => root = Some(first),
                Some(r) if *r == first => {}
                Some(_) => return None,
            }
        }
        root
    }

    /// Point file `i` at `to` (below the save path). Naming its original path
    /// again undoes it.
    pub fn set_disk_rel(&self, i: usize, to: PathBuf) {
        if i >= self.files.len() {
            return;
        }
        let original = self.original_rel(i);
        let mut slot = self.renames.0.write();
        let map = slot.get_or_insert_with(Default::default);
        if to == original {
            map.remove(&i);
        } else {
            note_renamed(&self.info_hash);
            map.insert(i, to);
        }
        if map.is_empty() {
            *slot = None;
        }
    }

    /// The renames as the resume record keeps them (`/`-joined), empty when
    /// no file was renamed.
    pub fn renamed_files(&self) -> std::collections::BTreeMap<usize, String> {
        match self.renames.0.read().as_deref() {
            Some(map) => map
                .iter()
                .map(|(i, p)| {
                    (
                        *i,
                        p.components()
                            .map(|c| c.as_os_str().to_string_lossy())
                            .collect::<Vec<_>>()
                            .join("/"),
                    )
                })
                .collect(),
            None => Default::default(),
        }
    }

    /// Put back the renames of a resume record. An index this torrent does not
    /// have is ignored: a stray value must not point a file nowhere.
    ///
    /// Each path goes through the check the routes make: one that is not a
    /// relative path of plain names (`..`, absolute, an empty segment, `C:`)
    /// is ignored and journaled, never applied -- the record may come from a
    /// file or a database someone edited.
    pub fn restore_renamed_files(&self, saved: &std::collections::BTreeMap<usize, String>) {
        for (i, p) in saved {
            if *i >= self.files.len() {
                continue;
            }
            match super::clean_relative(p) {
                Some(path) if !self.multi_file || path.components().count() >= 2 => {
                    self.set_disk_rel(*i, path)
                }
                _ => {
                    tracing::warn!(torrent = %self.name, file = *i, "a saved renamed path is not usable and was ignored")
                }
            }
        }
    }

    /// File `i` as (folder, path below it). For a multi-file torrent the folder
    /// is the .torrent's name, whole (it may hold a `/`), while the file sits
    /// under it, else the first component of where it was put; a single-file
    /// torrent has none.
    ///
    /// The folder is EMPTY for a torrent of several files with no name, held
    /// since before such an add was refused: joined onto the save path it is
    /// the save path, so nothing may be done to it as to a folder of its own.
    pub fn folder_split(&self, i: usize) -> (Option<PathBuf>, PathBuf) {
        let rel = self.disk_rel(i);
        if !self.multi_file {
            return (None, rel);
        }
        let name = std::path::Path::new(&self.name);
        if let Ok(rest) = rel.strip_prefix(name) {
            if rest.components().next().is_some() {
                return (Some(name.to_path_buf()), rest.to_path_buf());
            }
        }
        let mut comps = rel.components();
        let folder = comps.next().map(|c| PathBuf::from(c.as_os_str()));
        (folder, comps.as_path().to_path_buf())
    }

    /// Where file `i` is on disk below `save_path`.
    pub fn disk_path(&self, save_path: &std::path::Path, i: usize) -> PathBuf {
        save_path.join(self.disk_rel(i))
    }

    /// What `save_path/<this>` holds the content under: the folder every file
    /// shares (the .torrent's name until files are moved to another one), or
    /// the file's own path for a single-file torrent; the .torrent's name when
    /// the files are split between folders.
    pub fn content_name(&self) -> String {
        if !self.multi_file && self.files.len() == 1 {
            return self
                .disk_rel(0)
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
        }
        let mut shared: Option<PathBuf> = None;
        for i in 0..self.files.len() {
            let Some(folder) = self.folder_split(i).0 else {
                return self.name.clone();
            };
            match &shared {
                None => shared = Some(folder),
                Some(s) if *s == folder => {}
                Some(_) => return self.name.clone(),
            }
        }
        match shared {
            Some(f) => f
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/"),
            None => self.name.clone(),
        }
    }

    pub fn num_pieces(&self) -> u32 {
        self.num_pieces
    }

    pub fn piece_size(&self, index: u32) -> u32 {
        let start = index as u64 * self.piece_length as u64;
        let remaining = self.total_size.saturating_sub(start);
        remaining.min(self.piece_length as u64) as u32
    }

    /// The file ranges a block of a piece is made of, in order.
    ///
    /// A stretch of the stream that no file covers is alignment padding --
    /// BEP 47 pad files, or the gap after each file of a v2 torrent -- and
    /// comes back as a `pad` op: zeros on read, nothing on write, no file.
    pub fn map_block(&self, piece: u32, offset: u32, length: u32) -> Vec<FileOp> {
        let abs_offset = piece as u64 * self.piece_length as u64 + offset as u64;
        let mut remaining = length as u64;
        let mut pos = abs_offset;
        let mut ops = Vec::new();

        for (i, f) in self.files.iter().enumerate() {
            if pos >= f.offset + f.length || remaining == 0 {
                continue;
            }
            if pos < f.offset {
                let gap = (f.offset - pos).min(remaining);
                ops.push(FileOp {
                    path: PathBuf::new(),
                    file_offset: 0,
                    length: gap as u32,
                    pad: true,
                });
                pos += gap;
                remaining -= gap;
                if remaining == 0 {
                    break;
                }
            }
            let file_start = pos - f.offset;
            let available = f.length - file_start;
            let to_read = remaining.min(available);
            ops.push(FileOp {
                path: self.disk_rel(i),
                file_offset: file_start,
                length: to_read as u32,
                pad: false,
            });
            pos += to_read;
            remaining -= to_read;
            if remaining == 0 {
                break;
            }
        }
        ops
    }
}

/// A piece's expected content: a SHA-1 (v1, hybrids) or a merkle root (v2).
#[derive(Debug, Clone)]
pub enum PieceCheck {
    V1([u8; 20]),
    V2(crate::torrent::merkle::PieceCheck),
}

impl PieceCheck {
    pub fn matches(&self, piece: &[u8]) -> bool {
        match self {
            PieceCheck::V1(want) => {
                use sha1::{Digest, Sha1};
                let got: [u8; 20] = Sha1::digest(piece).into();
                got == *want
            }
            PieceCheck::V2(c) => c.matches(piece),
        }
    }

    /// `matches`, for a piece still in its blocks.
    pub fn matches_bytes(&self, piece: &crate::torrent::piece_bytes::PieceBytes) -> bool {
        match self {
            PieceCheck::V1(want) => piece.sha1(0..piece.len()) == *want,
            PieceCheck::V2(c) => c.matches_bytes(piece),
        }
    }
}

#[derive(Debug)]
pub struct FileOp {
    pub path: PathBuf,
    pub file_offset: u64,
    pub length: u32,
    /// Alignment padding: zeros, backed by no file.
    pub pad: bool,
}

/// Per-peer stats. Each peer task holds an Arc<PeerStats> directly
/// (no lookup needed) and updates atomics. get_peers iterates all stats
/// on-demand to build a snapshot.
pub struct PeerStats {
    pub addr: std::net::SocketAddr,
    pub peer_id: [u8; 20],
    pub client: String,
    pub connected_at: std::time::SystemTime,
    pub is_encrypted: bool,
    pub fast_ext: bool,
    /// We dialled this connection. `false` for one that came in, and for the
    /// many test peers that never say.
    pub outbound: bool,
    /// The peer ID we sent on this connection.
    pub local_id: [u8; 20],
    // Hot-path atomics — written by the owning peer task only
    pub total_uploaded: AtomicU64,
    pub total_downloaded: AtomicU64,
    pub num_pieces_have: AtomicU32,
    pub is_seed: AtomicBool,
    pub interested: AtomicBool,
    /// `true` = we choke this peer (am_choking). Initial BT default: true.
    /// Set by the choking engine tick; peer loop observes via `choking_gen` bumps.
    pub choked: AtomicBool,
    /// Monotonic counter bumped by the choking engine each time `choked` flips.
    /// Peer loop tracks a local copy and emits a Choke/Unchoke message whenever
    /// the engine's value overtakes its local copy.
    pub choking_gen: AtomicU32,
    /// `true` = THIS PEER chokes us (peer_choking): it will answer none of our
    /// requests. The other direction from `choked`, which is us choking it.
    /// BT default: true. Mirrored from the session's download state, written by
    /// the owning peer task only.
    pub peer_choking: AtomicBool,
    /// `true` = we want this peer's pieces (am_interested). The other direction
    /// from `interested`, which is the peer wanting ours.
    pub am_interested: AtomicBool,
    /// Block requests sent to this peer and not yet answered. A choke voids
    /// them, so a peer that choked us reads 0.
    pub requests_in_flight: AtomicU32,
    /// Bytes uploaded to this peer since the choking engine last tick.
    /// Reset to 0 by the engine every tick.
    pub uploaded_last_tick: AtomicU64,
    /// What the choker last gave this peer: `peer::choking::Turn` as a byte.
    /// Written by the choker only.
    pub choke_turn: AtomicU8,
    /// The choker round that turn began, or, for a peer waiting for one, the
    /// round it joined the queue. 0 = the choker has not seen it yet. Written
    /// by the choker only.
    pub choke_round: AtomicU64,
    /// Transfer rates for this peer. Nothing ticks these in the background:
    /// at a hundred thousand torrents a periodic sweep over every connected
    /// peer would cost O(all peers) forever to feed a panel that is almost
    /// never open. `get_peers` samples them instead, so the rate is a delta
    /// over whatever interval the caller polls at.
    pub dl_rate: RateTracker,
    pub ul_rate: RateTracker,
    /// This peer advertised `ut_holepunch` (BEP 55) in its extension
    /// handshake. Introducing two peers where one cannot read the message
    /// leaves the other waiting on a connection nobody was asked to make.
    pub supports_holepunch: AtomicBool,
    /// Set when the peer's BEP 10 handshake carries `upload_only` non-zero
    /// (BEP 21): it is a partial seed, so it will not download from us.
    /// Recorded only; nothing acts on it.
    pub upload_only: AtomicBool,
    /// The port this peer listens on, from its extension handshake (BEP 10
    /// `p`); 0 while unknown. `addr` is where the connection came from, which
    /// for a peer that dialled us is a port nobody else can reach it on, so
    /// PEX advertises this instead -- and a peer that never said is not
    /// advertised at all.
    pub listen_port: std::sync::atomic::AtomicU16,
    /// Peers this session should be told to dial, put here by ANOTHER peer's
    /// task when it asked us for an introduction.
    ///
    /// A queue and not a direct send, because the socket belongs to this
    /// session's task and nothing else may write to it.
    pub punch_outbox: std::sync::Mutex<Vec<std::net::SocketAddr>>,
    /// Wakes this session when its outbox is filled, or when pieces the peer
    /// was offered are lost or found again (`TorrentState::wake_sessions`).
    ///
    /// Needed rather than merely polite: an idle seeding session registers no
    /// timer at all, so without a wake it would drain the queue at its next
    /// scrap of traffic -- long after the hole at the other end has closed.
    pub punch_wake: tokio::sync::Notify,
    /// How many introductions this peer has been sent lately. The outbox is
    /// emptied as fast as it fills, so it bounds nothing over time.
    pub punches_sent: std::sync::Mutex<crate::peer::holepunch::ConnectBudget>,
    /// Set once this session is on its way out: asked to close to make room
    /// for a new peer at the connection ceiling (`peer::turnover`), or its
    /// guard already dropped. Whoever flips it first decides; a session is
    /// never evicted twice, and never after it ended on its own.
    pub closing: AtomicBool,
    /// Wakes the session to close, once `closing` was set by an eviction.
    /// The socket belongs to the session's task, so the task does the close.
    pub evict_wake: tokio::sync::Notify,
}

impl PeerStats {
    pub fn new(
        addr: std::net::SocketAddr,
        peer_id: [u8; 20],
        client: String,
        is_encrypted: bool,
        fast_ext: bool,
    ) -> Self {
        Self {
            addr,
            peer_id,
            client,
            connected_at: std::time::SystemTime::now(),
            is_encrypted,
            fast_ext,
            outbound: false,
            local_id: [0; 20],
            total_uploaded: AtomicU64::new(0),
            total_downloaded: AtomicU64::new(0),
            num_pieces_have: AtomicU32::new(0),
            is_seed: AtomicBool::new(false),
            interested: AtomicBool::new(false),
            choked: AtomicBool::new(true),
            choking_gen: AtomicU32::new(0),
            peer_choking: AtomicBool::new(true),
            am_interested: AtomicBool::new(false),
            requests_in_flight: AtomicU32::new(0),
            uploaded_last_tick: AtomicU64::new(0),
            choke_turn: AtomicU8::new(0),
            choke_round: AtomicU64::new(0),
            dl_rate: RateTracker::new(),
            ul_rate: RateTracker::new(),
            supports_holepunch: AtomicBool::new(false),
            upload_only: AtomicBool::new(false),
            listen_port: std::sync::atomic::AtomicU16::new(0),
            punch_outbox: std::sync::Mutex::new(Vec::new()),
            punch_wake: tokio::sync::Notify::new(),
            punches_sent: Default::default(),
            closing: AtomicBool::new(false),
            evict_wake: tokio::sync::Notify::new(),
        }
    }

    /// Say how this connection came about: whether we dialled it, and the
    /// peer ID we sent on it. Both feed `PeerRegistry::insert_unless_duplicate`.
    pub fn with_connection(mut self, outbound: bool, local_id: [u8; 20]) -> Self {
        self.outbound = outbound;
        self.local_id = local_id;
        self
    }

    /// Where another peer could reach this one, if it told us (see
    /// `listen_port`).
    pub fn listen_addr(&self) -> Option<std::net::SocketAddr> {
        match self.listen_port.load(Ordering::Relaxed) {
            0 => None,
            port => Some(std::net::SocketAddr::new(self.addr.ip(), port)),
        }
    }

    /// Ask this session to tell its peer to dial `who`, now.
    ///
    /// Called from another peer's task. Bounded on purpose: a peer that asks
    /// to be introduced to everyone is asking us to open connections on its
    /// behalf, and a queue that grows without limit is the amplifier.
    pub fn queue_punch(&self, who: std::net::SocketAddr) -> bool {
        const MAX_PENDING: usize = 16;
        if let Ok(mut q) = self.punch_outbox.lock() {
            if q.len() >= MAX_PENDING || q.contains(&who) {
                return false;
            }
            q.push(who);
        } else {
            return false;
        }
        self.punch_wake.notify_one();
        true
    }

    /// Ask this session to close, to make room for another peer. False when
    /// it was already closing, so the caller must look for another one.
    ///
    /// The session leaves `peers_connected` here, not when its task ends, so
    /// the next eviction already sees the torrent one peer down and cannot
    /// take it below its floor. Whichever of this and the guard's drop claims
    /// `closing` first is the one that counts the session out.
    #[must_use]
    pub fn evict(&self, torrent: &TorrentState) -> bool {
        if self.closing.swap(true, Ordering::AcqRel) {
            return false;
        }
        torrent.peers_connected.fetch_sub(1, Ordering::Relaxed);
        self.evict_wake.notify_one();
        true
    }
}

/// RAII guard: ensures peer is removed from registry and counter
/// decremented even on panic/early return.
pub struct PeerGuard {
    torrent: Arc<TorrentState>,
    stats: Arc<PeerStats>,
    was_interested: std::sync::atomic::AtomicBool,
}

impl PeerGuard {
    pub fn new(torrent: Arc<TorrentState>, stats: Arc<PeerStats>) -> Self {
        torrent.peers.insert(stats.addr, stats.clone());
        Self::counted(torrent, stats)
    }

    /// Like `new`, but a second connection to a peer we already hold (same
    /// IP, same peer ID) is not registered: `None`, and the caller ends the
    /// session. See `PeerRegistry::insert_unless_duplicate`.
    pub fn try_new(torrent: Arc<TorrentState>, stats: Arc<PeerStats>) -> Option<Self> {
        if !torrent.peers.insert_unless_duplicate(&torrent, &stats) {
            return None;
        }
        Some(Self::counted(torrent, stats))
    }

    /// The rest of registering, once `stats` is in `torrent.peers`.
    fn counted(torrent: Arc<TorrentState>, stats: Arc<PeerStats>) -> Self {
        // SeqCst, and before `mark_hot`: the exit step of `update_rates` reads
        // this after clearing the flag, and must not miss a peer that is
        // about to look for it.
        torrent.peers_connected.fetch_add(1, Ordering::SeqCst);
        torrent.mark_hot();
        // Process-wide live connection count backing `max_connections`.
        // Maintained here rather than at the dial site so inbound sessions are
        // counted too, and so the decrement is RAII-guaranteed below.
        torrent.limiter().connection_opened();
        // A candidate to make room for a new peer once the ceiling is hit.
        torrent
            .limiter()
            .turnover()
            .enlist(&torrent, &stats, std::time::Instant::now());
        Self {
            torrent,
            stats,
            was_interested: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub fn mark_interested(&self, interested: bool) {
        let prev = self.was_interested.swap(interested, Ordering::Relaxed);
        if interested && !prev {
            self.torrent
                .peers_interested
                .fetch_add(1, Ordering::Relaxed);
        } else if !interested && prev {
            self.torrent
                .peers_interested
                .fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Drop for PeerGuard {
    fn drop(&mut self) {
        self.torrent.peers.remove_stats(&self.stats);
        // An evicted session was counted out of `peers_connected` by
        // `PeerStats::evict`. Any other is counted out here, and marked
        // closing so no eviction picks it afterwards.
        if !self.stats.closing.swap(true, Ordering::AcqRel) {
            self.torrent.peers_connected.fetch_sub(1, Ordering::Relaxed);
        }
        // Nobody left to check a piece for.
        if self.torrent.peers_connected.load(Ordering::Relaxed) == 0 {
            super::proof::try_release_hashes(&self.torrent);
        }
        self.torrent.limiter().connection_closed();
        if self.was_interested.load(Ordering::Relaxed) {
            self.torrent
                .peers_interested
                .fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// The peers connected to one torrent, by address.
///
/// One map, allocated when the first peer connects and freed when the last
/// one leaves. Most torrents of a large catalogue have no peer at any given
/// moment, and they pay 16 bytes here and nothing on the heap.
///
/// It used to be two `DashMap`s, `peer_stats` and `connected_addrs`, always
/// holding the same keys. Even at 2 shards each, an empty one costs 256 bytes
/// of padded shards on the heap plus 40 inline, so a torrent with no peer paid
/// an estimated ~600 bytes, ~170 MB across 290,000 torrents (from the type
/// sizes, not measured). (Built with `DashMap::new()`,
/// which sizes its shards from the core count, they had cost 3.43 GB over
/// 204,893 torrents, measured on prod 2026-08-28.) Sharding bought nothing:
/// the map belongs to one torrent, and every write is one insert or remove on
/// a small map.
///
/// The closures given to `for_each` run under the read lock: they must not
/// block, and must not touch this registry.
#[derive(Default)]
#[allow(clippy::box_collection)] // boxed: one word on the many torrents with no peer
pub struct PeerRegistry(RwLock<Option<Box<PeerMap>>>);

type PeerMap = std::collections::HashMap<std::net::SocketAddr, Arc<PeerStats>>;

/// Connections dropped because the peer was already connected under another
/// port (see `PeerRegistry::insert_unless_duplicate`).
pub static DUP_DROPPED: AtomicU64 = AtomicU64::new(0);

/// Does `new` replace `existing`, two connections to the same peer?
fn new_connection_wins(existing: &PeerStats, new: &PeerStats) -> bool {
    // Connected to ourselves: no connection of the pair is worth keeping.
    if new.local_id == new.peer_id {
        return false;
    }
    let wanted = |c: &PeerStats| c.outbound == (c.local_id > c.peer_id);
    match (wanted(new), wanted(existing)) {
        (true, false) => true,
        (false, true) => false,
        // Same direction, or IDs that tie: see `insert_unless_duplicate`.
        _ => !new.outbound && !existing.outbound,
    }
}

impl PeerRegistry {
    /// Register `stats` under `addr`. Replaces (and returns) a peer already
    /// registered there.
    pub fn insert(
        &self,
        addr: std::net::SocketAddr,
        stats: Arc<PeerStats>,
    ) -> Option<Arc<PeerStats>> {
        self.0
            .write()
            .get_or_insert_with(Box::default)
            .insert(addr, stats)
    }

    /// Register `stats`, unless it is a second connection to a peer already
    /// here: same IP and same peer ID (usually on another port, as one side
    /// of a connection is an ephemeral port). Returns whether it was
    /// registered; on `false` the caller must end the session, with no ban
    /// and no dial backoff, since the peer did nothing wrong.
    ///
    /// Both ends must keep the same TCP connection, so the survivor is a
    /// function of the two peer IDs alone (BEP 40 priority is not used: it
    /// depends on addresses the two ends see differently). With `L` the ID we
    /// sent on a connection and `R` the one we got, the connection survives
    /// iff `outbound == (L > R)`. The side with the greater ID keeps the
    /// connection it opened, the other the one it accepted: the same one.
    ///
    /// Two connections in the same direction cannot be told apart by that
    /// rule. Two outbound: the existing one stays, since our dial skip lets
    /// only a racing second dial reach here. Two inbound: the new one wins,
    /// as the old one is more likely a half-dead socket the peer has already
    /// replaced.
    ///
    /// The scan and the insert share one write lock, so two sessions of the
    /// same peer cannot both miss each other. Entries already closing are not
    /// duplicates of anything. IPs must be equal: a peer ID is free to forge,
    /// and must not let one host evict a session of another.
    pub fn insert_unless_duplicate(&self, torrent: &TorrentState, stats: &Arc<PeerStats>) -> bool {
        let mut g = self.0.write();
        let map = g.get_or_insert_with(Box::default);
        let dup = map
            .values()
            .find(|e| {
                e.peer_id == stats.peer_id
                    && e.addr.ip() == stats.addr.ip()
                    && !e.closing.load(Ordering::Relaxed)
            })
            .cloned();
        if let Some(existing) = dup {
            if !new_connection_wins(&existing, stats) {
                DUP_DROPPED.fetch_add(1, Ordering::Relaxed);
                return false;
            }
            if existing.evict(torrent) {
                DUP_DROPPED.fetch_add(1, Ordering::Relaxed);
            }
            // Out of the map now, not when its session notices: the map must
            // never show one peer twice.
            map.remove(&existing.addr);
        }
        // The map holds one session per address. Another one still at this
        // address (a TCP and a uTP connection from one port, under two peer
        // IDs) is closed: left running, no choker or peer list would see it.
        if let Some(replaced) = map.insert(stats.addr, stats.clone()) {
            if replaced.evict(torrent) {
                DUP_DROPPED.fetch_add(1, Ordering::Relaxed);
            }
        }
        true
    }

    /// A peer connected under this peer ID, on any port.
    pub fn by_peer_id(&self, id: &[u8; 20]) -> Option<Arc<PeerStats>> {
        self.0
            .read()
            .as_ref()?
            .values()
            .find(|p| &p.peer_id == id && !p.closing.load(Ordering::Relaxed))
            .cloned()
    }

    /// Whether some peer here listens on `addr` (see `PeerStats::listen_addr`).
    /// A peer that dialled us sits under an ephemeral port in the map, and
    /// dialling its listen port would only make the duplicate again.
    pub fn has_listen_addr(&self, addr: &std::net::SocketAddr) -> bool {
        self.0.read().as_ref().is_some_and(|m| {
            m.values().any(|p| {
                p.listen_addr().as_ref() == Some(addr) && !p.closing.load(Ordering::Relaxed)
            })
        })
    }

    /// Unregister `stats`, if it is still the one registered under its
    /// address (a replaced duplicate's session must not remove its successor).
    pub fn remove_stats(&self, stats: &Arc<PeerStats>) {
        let mut g = self.0.write();
        let Some(map) = g.as_mut() else {
            return;
        };
        if map
            .get(&stats.addr)
            .is_some_and(|cur| Arc::ptr_eq(cur, stats))
        {
            map.remove(&stats.addr);
        }
        if map.is_empty() {
            *g = None;
        }
    }

    /// Unregister `addr`. The map is freed with its last peer.
    pub fn remove(&self, addr: &std::net::SocketAddr) -> Option<Arc<PeerStats>> {
        let mut g = self.0.write();
        let map = g.as_mut()?;
        let gone = map.remove(addr);
        if map.is_empty() {
            *g = None;
        }
        gone
    }

    pub fn get(&self, addr: &std::net::SocketAddr) -> Option<Arc<PeerStats>> {
        self.0.read().as_ref()?.get(addr).cloned()
    }

    pub fn contains_key(&self, addr: &std::net::SocketAddr) -> bool {
        self.0.read().as_ref().is_some_and(|m| m.contains_key(addr))
    }

    pub fn is_empty(&self) -> bool {
        self.0.read().is_none()
    }

    pub fn len(&self) -> usize {
        self.0.read().as_ref().map_or(0, |m| m.len())
    }

    /// Visit every peer, under the read lock. See the type's note.
    pub fn for_each(&self, mut f: impl FnMut(&Arc<PeerStats>)) {
        if let Some(m) = self.0.read().as_ref() {
            m.values().for_each(&mut f);
        }
    }

    /// The peers as they are now, to work on without holding the lock.
    pub fn snapshot(&self) -> Vec<Arc<PeerStats>> {
        self.0
            .read()
            .as_ref()
            .map_or_else(Vec::new, |m| m.values().cloned().collect())
    }
}

/// The start of the park recorded when a torrent's files are absent as a
/// whole (`park_absent`). It is kept in the saved `data_lost` text, so a
/// restart can tell it from a loss of pieces and re-read the files first.
pub const ABSENT_PARK: &str = "files absent: ";

/// How many torrents, across every engine, are parked for absent files.
/// The background pass that lifts those parks does nothing while it is 0,
/// which is every minute of a library whose disks are all mounted.
pub static ABSENT_PARKED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// What the files on disk say about the pieces a torrent's state claims.
enum FilesVerdict {
    /// They back the state.
    Fine,
    /// Absent as a whole: their disk is not mounted. Nothing is retracted.
    Offline(String),
    /// The disk refused to say (permissions, an I/O error).
    Unreadable(String),
    /// Files shorter than claimed, or deleted: these pieces are not held.
    Lost(Vec<u32>, String),
}

/// No announce event is owed.
pub const ANNOUNCE_EVENT_NONE: u8 = 0;
/// BEP 3 `event=completed`: this torrent finished downloading.
pub const ANNOUNCE_EVENT_COMPLETED: u8 = 1;
/// BEP 3 `event=stopped`: the user stopped this torrent and the trackers
/// should drop us from the swarm rather than wait for the entry to go stale.
pub const ANNOUNCE_EVENT_STOPPED: u8 = 2;
// The two are BITS, not a state: a download can finish and be stopped before
// the runner gets to it, and both are owed. Set with `fetch_or`, never
// `store`, or the second transition erases the first.

/// What one tracker has been told about this torrent, this session.
///
/// BEP 3's events are per tracker, not per torrent: `started` opens a session
/// with a tracker, `completed` and `stopped` are said to a tracker that heard
/// `started`. A torrent that fails over from one tracker to another, or has a
/// tracker added while it runs, owes each of them its own sequence. Keeping
/// one flag per torrent is how a second tracker came to hear a periodic
/// announce, or `completed`, without ever having heard `started`.
///
/// Kept small on purpose -- there is one per tracker per torrent, and a node
/// holds a million torrents.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackerSlot {
    /// FNV-1a of the tracker URL as listed on the torrent.
    pub key: u64,
    /// This tracker has acknowledged `started` in the current session.
    pub started: bool,
    /// `completed` is owed to this tracker, which saw us leeching.
    pub completed_owed: bool,
    /// `stopped` is owed to this tracker, which saw us `started`.
    pub stopped_owed: bool,
    /// BEP 31 `retry in: never`: not to be announced to again this session.
    pub disabled: bool,
    /// Unix seconds of the last answer from this tracker, 0 = never.
    pub last_ok: i64,
    /// Unix seconds before which this tracker must not be asked again on
    /// our own initiative: its `min interval`. A re-announce a person forces
    /// may cross it, as qBittorrent's does.
    pub not_before: i64,
    /// Unix seconds before which this tracker must not be asked AT ALL: it
    /// said so itself, with BEP 31 `retry in` or an HTTP `Retry-After`.
    /// Nothing crosses it, forced or not.
    pub hint_until: i64,
    /// Seconds this tracker asked to be left alone after its last answer: its
    /// own `interval` (the default when it states none), raised to its `min
    /// interval`, saturated at `u16::MAX`. A periodic announce waits it out,
    /// so one tracker's short interval does not re-announce the others of the
    /// torrent. 0 = none. Two bytes of the padding: the slot does not grow.
    pub pace: u16,
    /// Refusals in a row from a tracker that has not registered this torrent
    /// yet -- the count a race's registration retries are bounded by.
    pub refusals: u8,
    /// The class of this tracker's LAST answer or failure, as a code of
    /// `ERROR_CLASSES` (1-based); 0 = it answered without error, or has not
    /// answered at all (`last_ok` tells the two apart). A success resets it.
    /// One byte, in the padding the bools and `refusals` leave: the slot does
    /// not grow.
    pub last_class: u8,
    /// BEP 3 `tracker id`, echoed back as `trackerid=`.
    pub tracker_id: Option<Box<str>>,
}

/// The classes of a tracker error, most ACTIONABLE first: what an operator
/// does about it, not how bad it is. Position + 1 is the code kept in
/// `TrackerSlot::last_class`. `hydra::errclass` classifies messages into these.
pub const ERROR_CLASSES: [&str; 5] = ["auth", "dead", "throttled", "unreachable", "other"];

/// The code of a class name (see `TrackerSlot::last_class`); 0 for `""` or a
/// name that is not a class.
pub fn class_code(name: &str) -> u8 {
    ERROR_CLASSES
        .iter()
        .position(|c| *c == name)
        .map_or(0, |i| i as u8 + 1)
}

/// How long after a torrent is added a tracker's "unregistered" may still be a
/// moment rather than a verdict: the longest a race can retry (255 attempts, the
/// cap of `registration_attempts`, 5 s apart). The window is configurable per
/// engine (`registration_retry_minutes`) and never longer than this; a reader
/// without the engine's session at hand (a workflow fact, the list row) takes
/// the longest, the prudent side for a field a rule may delete on.
pub const REGISTRATION_WINDOW_MAX_SECS: i64 = 255 * 5;

/// What a whole torrent's tracker error is, from what EACH tracker it lists
/// last said. `""` = not in error, or not known to be.
///
/// `TorrentState::last_announce_error` is one message, the last tracker's: it
/// cannot say "dead on every tracker", and a success on one tracker wipes the
/// error of another. This reads the book instead.
///
/// A rule can delete files on `dead`, so every doubt reads as ALIVE (`""`):
/// - a tracker that answered without error;
/// - a tracker with no slot, or a slot that never answered (never announced):
///   unknown;
/// - a tracker retired by BEP 31 `retry in: never` (`disabled`);
/// - a tracker still being retried for registration (`started` false, it
///   refused at least once, and the torrent was added less than
///   `REGISTRATION_WINDOW_MAX_SECS` ago): the "unregistered" it says is what a
///   race expects to turn into a success. By TIME and not by the refusal count:
///   `started` is false after every restart and `refusals` counts every refusal,
///   so a torrent added months ago and deleted from its tracker would otherwise
///   wait for 72 refusals, days of announces, before reading dead.
///
/// Only when EVERY listed tracker is in a known error is there a class, and it
/// is the LEAST actionable of theirs (the last of `ERROR_CLASSES`): `dead` on
/// both is `dead`, `dead` and `throttled` is `throttled`, `auth` and `dead` is
/// `dead`. So `dead` needs every tracker to have said dead. A tracker the
/// breaker cuts is marked `unreachable` by the announcer (`book::record_cut`):
/// in error, so it gives a class, but never `dead`.
pub fn tracker_error_class(
    listed: &[&str],
    book: &[TrackerSlot],
    added_time: i64,
    now: i64,
) -> &'static str {
    let recent = now - added_time < REGISTRATION_WINDOW_MAX_SECS;
    let mut worst = 0u8;
    for url in listed {
        let code = tracker_code(url, book, recent);
        if code == 0 {
            return "";
        }
        worst = worst.max(code);
    }
    // `worst` is 0 only for an empty list: nothing listed, nothing in error.
    (worst as usize)
        .checked_sub(1)
        .and_then(|i| ERROR_CLASSES.get(i))
        .copied()
        .unwrap_or("")
}

/// The code of one tracker, from what it said over each address family; 0 when
/// it is not in error, or not known to be.
///
/// One family without error is enough for 0. Otherwise the LEAST actionable of
/// the two, as between trackers: `dead` over IPv6 while IPv4 cannot be reached
/// is a doubt, not a verdict. One case is no doubt: an IPv6 half that could not
/// connect and has never answered is a tracker with no AAAA record or a host
/// with no IPv6 route. It says nothing of the torrent, and counting it would
/// leave no torrent of an IPv4-only tracker ever reading `dead`.
fn tracker_code(url: &str, book: &[TrackerSlot], recent: bool) -> u8 {
    use crate::tracker::http::Family;
    let slot = |family| {
        let key = tracker_family_key(url, family);
        book.iter().find(|s| s.key == key)
    };
    let code = |s: &TrackerSlot| {
        let registering = !s.started && s.refusals > 0 && recent;
        if s.disabled || registering {
            0
        } else {
            s.last_class
        }
    };
    let never_reached =
        |s: &TrackerSlot| s.last_ok == 0 && s.last_class == class_code("unreachable");
    match (slot(Family::V4), slot(Family::V6)) {
        (Some(v4), Some(v6)) if never_reached(v6) => code(v4),
        (Some(v4), Some(v6)) => match (code(v4), code(v6)) {
            (0, _) | (_, 0) => 0,
            (v4, v6) => v4.max(v6),
        },
        (Some(only), None) | (None, Some(only)) => code(only),
        (None, None) => 0,
    }
}

/// One shared copy of `host`. The pool only grows, by one entry per distinct
/// tracker host ever announced to: a few dozen on a large node.
pub fn intern_host(host: &str) -> Arc<str> {
    static POOL: std::sync::LazyLock<RwLock<std::collections::HashSet<Arc<str>>>> =
        std::sync::LazyLock::new(Default::default);
    // A read lock for the usual case, a host already pooled: every announce
    // comes here.
    if let Some(h) = POOL.read().get(host) {
        return h.clone();
    }
    let mut pool = POOL.write();
    // Again under the write lock: another thread may have pooled it between.
    if let Some(h) = pool.get(host) {
        return h.clone();
    }
    let h: Arc<str> = Arc::from(host);
    pool.insert(h.clone());
    h
}

/// The write path's three side tables, under one lock: 32 bytes on a torrent
/// that has none, which is nearly every one.
#[derive(Default)]
struct WriteState {
    /// Files (below the save path) that another torrent names or that have
    /// another hardlink: `write_piece` writes into none of them, it only
    /// reads the range back and accepts the piece when the bytes are already
    /// there. `None` when there are none. See `guard_files`.
    guard: Option<Arc<std::collections::HashSet<PathBuf>>>,
    /// What `write_piece` found out about each file it writes into, once:
    /// see `WriteVerdicts`. Built by the first write and dropped when the
    /// torrent starts seeding (`release_piece_hashes`): a seed writes
    /// nothing, and one table on each was an estimated ~23 MB of empty maps
    /// across 290,000 seeds (from the type sizes, not measured).
    verdicts: Option<Arc<parking_lot::Mutex<WriteVerdicts>>>,
    /// See `FreeLinks`. Built by the first `set_free_links` that names a
    /// file, `None` (no free links) otherwise: one on each torrent was a
    /// 224-byte allocation, ~65 MB across 290,000 torrents (measured on
    /// Linux, jemalloc). Kept through seeding and rechecks, unlike the
    /// verdicts: a seed that downloads again must still open a given-up file
    /// fresh.
    free: Option<Arc<parking_lot::Mutex<FreeLinks>>>,
}

/// The key one family of a dual-stack announce to `url` is filed under. The
/// v4 slot keeps the URL's own key, so a single-family book is unchanged; the
/// v6 slot is the same key with a fixed tag, a family of its own: the tracker
/// paces, registers and throttles the two families as two peers.
pub fn tracker_family_key(url: &str, family: crate::tracker::http::Family) -> u64 {
    match family {
        crate::tracker::http::Family::V4 => tracker_key(url),
        crate::tracker::http::Family::V6 => other_family_key(tracker_key(url)),
    }
}

/// The key of the same tracker's other family (`tracker_family_key`).
pub fn other_family_key(key: u64) -> u64 {
    const V6_SLOT_TAG: u64 = 0x5f36_5f36_5f36_5f36;
    key ^ V6_SLOT_TAG
}

/// The key a tracker URL is filed under in the announce book.
pub fn tracker_key(url: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in url.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Which pieces each running check has read (by torrent object), one bit per piece, so the
/// Content tab can say how far each file has got. Kept here and not in
/// `TorrentState`: only the few torrents under a check hold one, where a
/// field would cost every torrent. Dropped when the check ends or is called off.
static RECHECK_SEEN: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<usize, CheckSeen>>,
> = std::sync::LazyLock::new(Default::default);

/// A torrent dropped under a check -- removed, or a test's -- takes its piece
/// map with it. The map is filed by address: left behind, it was found by
/// the next torrent allocated there, which then showed a check it never had.
impl Drop for TorrentState {
    fn drop(&mut self) {
        RECHECK_SEEN.lock().remove(&self.seen_key());
    }
}

/// One running check: the pieces it reads and those it has read.
struct CheckSeen {
    /// The pieces the check reads: every piece, or one file's
    /// (`TorrentManager::recheck_file`).
    scope: std::ops::Range<u32>,
    bits: Box<[u64]>,
}

/// A tracker an edit dropped while it held our session: its URL and the
/// `trackerid` it gave.
pub type LeavingTracker = (String, crate::tracker::http::Family, Option<String>);

/// What a torrent can tell the manager that holds it, without holding the
/// manager: one `Arc` per engine, handed to each torrent when it is inserted.
///
/// A torrent holds it as one pointer, set once when the manager inserts it
/// (see `TrackerTiers`): 8 bytes a torrent, 8 MB at a million.
#[derive(Default)]
pub struct ManagerLink {
    /// Bumped whenever the set of tracker hosts the catalogue names can have
    /// changed (see `TrackerTiers`); read by `tracker_host_counts`.
    pub(crate) tracker_gen: AtomicU64,
    /// The torrents `update_rates` looks at every second: those with a peer,
    /// or whose rates have not yet fallen to zero. See `TorrentState::mark_hot`.
    pub(crate) hot: dashmap::DashSet<InfoHash>,
    /// Something `update_rates` only learns from a full sweep has changed (a
    /// torrent came or went, a state changed): the next tick sweeps.
    pub(crate) dirty: AtomicBool,
    /// What this engine's DHT estimated of each swarm (BEP 33), for display.
    /// Empty on an engine without a DHT.
    pub dht_swarm: crate::dht::SwarmCache,
    /// Trackers an edit of the list dropped while they held our `started`
    /// session, per torrent: the URL and the `trackerid` it gave. The announcer
    /// says `stopped` to each once (`TorrentState::take_leaving`). Empty
    /// nearly always, hence the counter: a pass with nothing to say does not
    /// take the lock.
    leaving: parking_lot::Mutex<std::collections::HashMap<InfoHash, Vec<LeavingTracker>>>,
    leaving_n: std::sync::atomic::AtomicUsize,
}

/// A torrent's tracker tiers, with a change signal.
///
/// The list is replaced from a dozen places (the editor, the rehost, rules,
/// workers, the API, MCP). Whoever caches something derived from every
/// torrent's trackers -- the per-host counts behind the Trackers tab -- would
/// otherwise have to be told by each of them. The write guard bumps the
/// generation its manager attached when it is dropped, so no writer has to
/// know the cache exists, and a new writer cannot forget.
pub struct TrackerTiers {
    list: RwLock<Vec<Vec<String>>>,
    /// A strong count of the manager's `Arc<ManagerLink>` held as a raw
    /// pointer (null until the torrent is inserted), released in `Drop`. A
    /// `OnceLock<Arc<_>>` says the same in 16 bytes; this is 8, and
    /// `per_torrent_types_do_not_grow` counts every one of a million.
    link: std::sync::atomic::AtomicPtr<ManagerLink>,
}

impl TrackerTiers {
    pub fn new(tiers: Vec<Vec<String>>) -> Self {
        Self {
            list: RwLock::new(tiers),
            link: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
        }
    }

    pub fn read(&self) -> parking_lot::RwLockReadGuard<'_, Vec<Vec<String>>> {
        self.list.read()
    }

    /// Exclusive access. Dropping the guard counts as a change, whether or not
    /// the caller touched the list: a spurious bump costs one recount, a missed
    /// one a stale row.
    pub fn write(&self) -> TrackerTiersWrite<'_> {
        TrackerTiersWrite {
            guard: self.list.write(),
            link: self.link(),
        }
    }

    #[cfg(test)]
    pub fn try_write_for(&self, wait: std::time::Duration) -> Option<TrackerTiersWrite<'_>> {
        Some(TrackerTiersWrite {
            guard: self.list.try_write_for(wait)?,
            link: self.link(),
        })
    }

    /// Hand the manager's link to this torrent. Set once; a torrent only ever
    /// belongs to one manager.
    pub(crate) fn attach(&self, link: &Arc<ManagerLink>) {
        let raw = Arc::into_raw(link.clone()) as *mut ManagerLink;
        let won = self.link.compare_exchange(
            std::ptr::null_mut(),
            raw,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        if won.is_err() {
            // SAFETY: `raw` came from `Arc::into_raw` just above and was not
            // stored anywhere.
            drop(unsafe { Arc::from_raw(raw) });
        }
    }

    pub(crate) fn link(&self) -> Option<&ManagerLink> {
        let p = self.link.load(Ordering::Acquire);
        // SAFETY: non-null means `attach` stored a pointer from
        // `Arc::into_raw`, whose strong count this struct owns until `Drop`;
        // the reference cannot outlive `&self`, and `Drop` needs `&mut self`.
        unsafe { p.as_ref() }
    }
}

impl Drop for TrackerTiers {
    fn drop(&mut self) {
        let p = *self.link.get_mut();
        if !p.is_null() {
            // SAFETY: the count `attach` took, released exactly once here.
            drop(unsafe { Arc::from_raw(p) });
        }
    }
}

pub struct TrackerTiersWrite<'a> {
    guard: parking_lot::RwLockWriteGuard<'a, Vec<Vec<String>>>,
    link: Option<&'a ManagerLink>,
}

impl std::ops::Deref for TrackerTiersWrite<'_> {
    type Target = Vec<Vec<String>>;
    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl std::ops::DerefMut for TrackerTiersWrite<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

impl Drop for TrackerTiersWrite<'_> {
    fn drop(&mut self) {
        // Still under the write lock: a reader that sees the new generation
        // and walks waits for the lock, so it reads the new list.
        if let Some(l) = self.link {
            l.tracker_gen.fetch_add(1, Ordering::Release);
        }
    }
}

/// Bytes of a peer id after the client's eight-byte fingerprint.
pub const PEER_ID_TAIL: usize = 12;

/// Twelve random ASCII alphanumerics, the part of a peer id that is not the
/// client's fingerprint (same alphabet as the engine's own id).
pub fn draw_peer_id_tail() -> [u8; PEER_ID_TAIL] {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    let mut t = [0u8; PEER_ID_TAIL];
    for b in &mut t {
        *b =
            b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz"[rng.gen_range(0..62)];
    }
    t
}

// A one-off shape; naming it would add an alias that nothing else uses.
#[allow(clippy::type_complexity)]
pub struct TorrentState {
    /// Parsed straight from the .torrent, except `meta.trackers`, which is
    /// moved into `live_trackers` and left empty here: the operator can edit
    /// the tracker list at runtime, and what we announce to is the one fact
    /// worth keeping. What the file said is in the stored metainfo.
    pub meta: TorrentMeta,
    /// The tracker list actually announced to, in tiers. Edited in place by
    /// the set_trackers command; the announce loop takes a snapshot each
    /// pass, so a change lands on the next announce without a restart.
    pub live_trackers: TrackerTiers,
    /// In the manager's hot set (`ManagerLink::hot`). Only `mark_hot` and the
    /// manager's exit step write it.
    pub(crate) in_hot: AtomicBool,
    /// The peer id a tracker was last actually told, and when.
    ///
    /// Written AFTER an announce succeeds, never from the policy: the policy
    /// says what we intend to send next, and an operator who changed an
    /// override needs to see which torrents have caught up. Deriving this from
    /// the intention would make every torrent look compliant the instant the
    /// setting was saved -- the failure mode where nothing contradicts itself.
    ///
    /// None until this torrent has announced at least once since startup.
    pub announced_peer_id: RwLock<Option<([u8; 20], u64)>>,
    /// The random tail of this torrent's own peer id, drawn once and kept in
    /// its record (`peer_id_tail`), so a tracker and the swarm see the same id
    /// for this torrent across restarts and a different one for every other
    /// torrent (`peer_id_or`). Unset only until first asked, for a torrent
    /// whose record predates per-torrent ids.
    own_peer_tail: OnceLock<[u8; PEER_ID_TAIL]>,
    pub save_path: RwLock<PathBuf>,
    pub info_hash: InfoHash,
    pub added_time: i64,
    pub completed_time: AtomicI64,
    pub seed_mode: bool,

    pub status: AtomicU8,
    pub total_uploaded: AtomicU64,
    pub total_downloaded: AtomicU64,
    pub peers_connected: AtomicUsize,
    pub peers_interested: AtomicUsize,
    /// Peers this torrent learned about through PEX. Counted per torrent, not
    /// per process: the diagnostics of one engine must not include the PEX
    /// traffic of the engine sharing its process.
    pub pex_peers_discovered: AtomicU64,
    /// The policy of the engine that owns this torrent. Unset only for a
    /// torrent built outside a manager (a magnet being resolved, a unit test),
    /// which falls back to the constant default.
    pub policy: std::sync::OnceLock<Arc<crate::peer::extension::PeerPolicy>>,
    /// The dial ceilings of the engine that owns this torrent. Unset for a
    /// torrent built outside a manager, which falls back to unlimited.
    pub limiter: std::sync::OnceLock<Arc<crate::tracker::dial_limiter::DialLimiter>>,
    /// The byte-rate caps of the engine that owns this torrent (and of the
    /// client above it). Unset outside a manager, which reads as unlimited.
    pub rates: std::sync::OnceLock<Arc<crate::torrent::ratelimit::EngineRates>>,
    /// This torrent's own caps. Allocated the first time a limit is set on it
    /// and never otherwise: on a million-torrent hoard almost none carries
    /// one, and an empty `OnceLock<Box<_>>` is all the rest pay.
    own_rates: std::sync::OnceLock<Box<crate::torrent::ratelimit::RatePair>>,
    /// `[daemon] preallocate`: fingerprint of the wanted files and save path
    /// last reserved in full by this state; 0 = never. Lives and dies with
    /// the state, so a torrent added again starts from zero.
    pub prealloc_print: AtomicU64,
    /// File priorities, sequential, first/last piece: `None` for the default,
    /// which is what a million seeding torrents carry -- a null pointer each,
    /// nothing allocated. See `set_download_order`.
    download_order: RwLock<Option<Box<super::piece_picker::DownloadOrder>>>,
    /// Where this torrent reports that it finished downloading, so its engine
    /// can persist the fact at once.
    pub completed_tx: std::sync::OnceLock<tokio::sync::mpsc::UnboundedSender<InfoHash>>,
    /// The metainfo bytes of this torrent, by info-hash, from the store.
    ///
    /// The store is the only authority: it keys the blob by info-hash, so what
    /// comes back IS this torrent by construction. There is deliberately no
    /// fallback to a file. uploads/ used to be a second copy of these bytes and
    /// the one every runtime path actually read, which is how a torrent whose
    /// file had gone missing kept asking peers for pieces it could never
    /// verify. One copy, one authority, no way to disagree.
    ///
    /// Unset for a torrent built outside a manager (a magnet being resolved, a
    /// unit test): such a torrent cannot verify, which the callers already
    /// treat as "refuse the piece".
    pub blob_source: std::sync::OnceLock<Arc<dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync>>,
    pub is_paused: AtomicBool,
    /// An announce event owed to this torrent's trackers, not yet delivered.
    ///
    /// `ANNOUNCE_EVENT_NONE`, `_COMPLETED` or `_STOPPED`. Set where the
    /// transition happens -- in this crate -- and taken by the announce runner,
    /// which lives in the `hydra` binary and cannot be called from here. The
    /// runner clears it as it sends, so the event goes out once and once only.
    pub pending_announce_event: AtomicU8,
    /// Per-tracker announce state for the current session. Empty until the
    /// first announce; see `TrackerSlot`.
    pub announce_book: Mutex<Vec<TrackerSlot>>,
    /// `total_uploaded` / `total_downloaded` when the current session began.
    ///
    /// BEP 3 reports the bytes moved since the client sent `started` -- the
    /// session -- and every mainstream client restarts the count there. The
    /// totals are lifetime figures persisted across restarts; reporting them
    /// raw told a tracker, on every boot, that a peer announcing `started` had
    /// already uploaded hundreds of gigabytes. That is the exact signature
    /// tracker anti-cheat looks for, and a tracker crediting the first report
    /// of a new peer would have counted it all again.
    pub session_base_up: AtomicU64,
    pub session_base_down: AtomicU64,
    /// `total_uploaded` / `total_downloaded` as last credited to the engine's
    /// "moved since this process started" counter. See `take_uncounted`.
    ///
    /// Starts at the LIFETIME value the torrent was loaded with (resume
    /// record, engine move), never at zero: history that predates this
    /// process is not this process's traffic. Only `restore_lifetime` may
    /// write the totals wholesale, because it moves this mark with them.
    pub last_counted_up: AtomicU64,
    pub last_counted_down: AtomicU64,
    /// Seconds spent seeding, folded in at every state change and at the
    /// periodic sweep. See `fold_seed_time`.
    pub seed_secs: AtomicI64,
    /// Unix time this torrent last STARTED seeding, or 0 when it is not
    /// seeding. The open interval; `seed_secs` holds the closed ones.
    pub seed_since: AtomicI64,
    /// Anti-thrash: when true, this torrent serves no piece Requests
    /// (disk reads gated in peer::session), but stays connected and
    /// announced. Set by the per-disk seed-slot manager; cleared to resume.
    pub serving_suspended: AtomicBool,
    /// Set by TorrentManager::remove_torrent BEFORE the DashMap entry is
    /// dropped. Peer tasks keep an Arc<TorrentState> alive after the map
    /// entry disappears; they must observe this flag and exit their loop.
    /// Without it, zombie peer tasks keep servicing Piece messages and
    /// write_piece (create=true) re-creates the files we just deleted.
    pub is_removed: AtomicBool,
    /// A recheck of this torrent is queued or running. A second one asked
    /// meanwhile would read and hash the whole torrent again, and the two
    /// verdicts would land in whichever order they finish.
    pub rechecking: AtomicBool,
    /// A recheck was asked and has given no verdict yet: what the record
    /// says as `recheck_pending`, so a restart in between runs it again. Set
    /// with `rechecking`, cleared by the verdict or a stop the user asks for
    /// (`cancel_check`) -- not by the end of the
    /// task, which also comes after a pass that could not read the disk.
    pub(crate) recheck_owed: AtomicBool,
    /// The running check has published its verdict (`run_check`, under
    /// `check_publish`) and has not yet let go of `rechecking`. Set in the
    /// same step as the verdict, cleared when a check is asked: a start
    /// landing in between holds nothing back, the status is final.
    pub(crate) check_verdict_in: AtomicBool,
    /// How many proofs hold this torrent (see `ProofHold`). Above 0 it is read
    /// as checking: it is stopped at 0 % only because a job is still hashing
    /// what it shares with another torrent, and a verification asked in that
    /// time would read a folder that is not yet in place.
    proof_holds: AtomicU32,
    /// Moved on by a stop the user asks for (`cancel_check`): a recheck or a
    /// proof queued or under way when it moves is called off, publishes no
    /// verdict and starts nothing. Each check notes it when it begins.
    pub check_gen: AtomicU64,
    /// See `check_publish()`. One byte, in what was padding: the struct did
    /// not grow.
    check_publish: parking_lot::Mutex<()>,
    /// Checks of this torrent waiting for their turn on the disk
    /// (`wait_for_check`). A torrent queued behind 16 000 others read
    /// "Checking 0 %" like the two actually reading.
    check_waiting: AtomicU32,
    /// `check_gen` when the last proof hold was taken. A hold from before a
    /// stop no longer makes the torrent read as checking.
    proof_gen: AtomicU64,
    /// Pieces the running recheck has read so far (verified or not). 0 outside
    /// a check; what `checking_progress` is made of. The verdict itself is
    /// still installed in one go at the end, so `progress` stays what it was.
    pub recheck_done: AtomicU32,
    /// Which slices of the read cache are this copy's, see `read_copy`.
    read_copy: AtomicU32,
    /// What `write_piece` works with besides the data, empty and unallocated
    /// for nearly every torrent. See `WriteState`.
    write_state: RwLock<WriteState>,
    /// `error_msg` holds a note a recheck left (nothing was found where it was
    /// expected), not a fault: the first piece that lands clears it.
    recheck_note: AtomicBool,

    /// The torrent's 20-byte piece hashes: loaded from the store the
    /// first time something needs to verify data, dropped again the moment the
    /// torrent goes back to seeding, and never loaded at all for a torrent that
    /// only ever seeds. See `piece_hash` and `release_piece_hashes`.
    ///
    /// Behind an `Arc` so a verification already in flight keeps the table it
    /// is reading even if another thread releases it mid-check.
    piece_hashes: Mutex<Option<Arc<Vec<[u8; 20]>>>>,
    /// Which pieces are known to match their hash, and what their files
    /// looked like then: the others are checked before they are sent.
    pub proofs: super::proof::Proofs,
    /// The same, for a v2 torrent: a merkle hash per piece. Loaded and
    /// released on the same terms. Empty when the metainfo gives no usable
    /// table: no piece can be checked (`piece_check`).
    v2_checks: Mutex<Option<Arc<Vec<crate::torrent::merkle::PieceCheck>>>>,

    // Download mode
    pub picker: OnceLock<Arc<Mutex<PiecePicker>>>,
    /// The engine's download-memory budget, for a picker built after the
    /// fact (`retract_pieces`). Set when the engine adopts the torrent.
    pub piece_mem: OnceLock<Arc<super::piece_picker::PieceMem>>,
    /// 0 = the files have not been checked against the saved state yet,
    /// 1 = a session is checking them, 2 = done. See `verify_files_once`.
    pub files_checked: std::sync::atomic::AtomicU8,
    /// Broadcast of freshly completed pieces, so connected peers can be sent
    /// a Have. Created on first use and dropped again the moment the torrent
    /// starts seeding: a complete torrent never announces a new piece, and
    /// nothing subscribes to a channel that will never fire.
    ///
    /// It used to be built eagerly for every torrent not added in seed_mode
    /// and kept for life. A 256-slot ring costs ~8.4 KiB, and production had
    /// 81,005 such torrents holding one long after they had finished
    /// downloading: 682 MB of rings nothing would ever send to. See
    /// `have_sender`, `subscribe_have` and `release_have_tx`.
    have_tx: RwLock<Option<broadcast::Sender<u32>>>,

    // Per-torrent rate tracking
    pub upload_rate: RateTracker,
    pub download_rate: RateTracker,

    // Tracker scrape data
    pub scrape_seeders: AtomicU32,
    pub scrape_leechers: AtomicU32,
    /// Whether `scrape_seeders`/`scrape_leechers` hold a real answer (an
    /// announce or a scrape). Until then they are 0 by default, which is
    /// "never measured", not "dead swarm".
    pub scrape_known: AtomicBool,
    /// The host last announced to, interned (`intern_host`): a few distinct
    /// hosts serve a whole catalogue, so 290,000 torrents share a handful of
    /// strings instead of each holding its own.
    pub current_tracker: Mutex<Option<Arc<str>>>,
    pub last_announce_ok: AtomicBool,
    /// The port the last answered announce told its trackers, 0 = none yet. A
    /// different one lifts every tracker's `pace` (not its `min interval`).
    pub announced_port: std::sync::atomic::AtomicU16,
    pub last_announce_error: Mutex<String>,
    /// Unix seconds of the last SUCCESSFUL announce, 0 = never. Failures
    /// deliberately do not move it: "last announce 3h ago" next to an error
    /// is the useful reading, while stamping every failed attempt would show
    /// a fresh time for a tracker we have not reached in hours.
    pub last_announce_at: AtomicI64,
    /// Unix seconds when the next announce is due, 0 = unknown. The UI used
    /// to be handed a hardcoded 0 here, which it renders as "now", forever.
    pub next_announce_at: AtomicI64,

    /// Why this torrent is in `TorrentStatus::Error`, shown when the user
    /// opens it. Empty for every other status.
    pub error_msg: Mutex<String>,
    /// Parked because pieces it held were found missing (`mark_data_lost`).
    /// Unlike the other errors this one is saved with the record: the
    /// record of such a torrent says "nothing held", and only this tells
    /// the next start that it is a parked loss and not a download.
    pub data_lost: std::sync::atomic::AtomicBool,
    /// The user's "seed only" choice: this torrent serves what it holds and
    /// never asks for a piece nor writes a byte of its data. Its status stays
    /// whatever the pieces say (an incomplete one is `Downloading`, with a
    /// real `left` for the trackers); the flag is read where a request is made
    /// (`PeerDownload::is_downloading`, `webseed::wants_webseed`) and where a
    /// piece would be written (`DiskManager::write_piece`).
    pub seed_only: std::sync::atomic::AtomicBool,
    /// The `data_lost` park is for files absent as a whole (`park_absent`):
    /// their disk is not there, nothing was retracted, and the park lifts by
    /// itself once the files are back (`lift_absent_park`).
    pub files_absent: AtomicBool,
    /// The filesystem the files were on at the last good verdict
    /// (`volume::volume_id`), 0 when not known yet. Saved with the record:
    /// it is what tells, at a start with files missing, an unmounted disk
    /// from deleted files.
    pub data_vol: std::sync::atomic::AtomicU64,
    /// Consecutive failures to WRITE a verified piece to disk.
    ///
    /// Counted rather than acted on at the first one, because a full disk on a
    /// seedbox is often transient -- the drain frees space and the next piece
    /// lands. What is not transient is a read-only mount or a volume that went
    /// away, and those look identical for one piece.
    ///
    /// Reset by any successful write, so scattered failures never accumulate
    /// into a stop.
    pub disk_write_failures: AtomicU32,

    /// What the resume sweep last wrote for this torrent, so the next one
    /// can skip its row when nothing moved: the `digest` of the
    /// `statedb::Fingerprint` written (0: nothing written since it was
    /// loaded or added), and that fingerprint's piece count, which the quick
    /// download pass compares on its own. Kept by the `TorrentManager`.
    pub(crate) saved_fingerprint: AtomicU64,
    pub(crate) saved_num_have: AtomicU32,

    /// The peers connected now: inserted at handshake, removed at disconnect,
    /// both by `PeerGuard`. Each peer task holds its own `Arc<PeerStats>`, so
    /// the transfer hot path never looks here. Read by the peer panel, the
    /// choker, PEX, and the dial dedup of tracker, DHT and LSD ("don't redial
    /// a peer we already serve").
    pub peers: PeerRegistry,
}

/// Unix seconds. The seed counter needs a wall clock, not a monotonic one:
/// it is persisted and compared across restarts.
pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Unix seconds that only move at the pace of real time: what an interval is
/// measured on. The wall clock can be set forward by a month in one go (a
/// machine with no clock battery, then NTP); this one stays where it was and
/// goes on from there. A clock set back is followed.
pub fn steady_now_secs() -> i64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    static LEAD: AtomicI64 = AtomicI64::new(i64::MAX);
    let ran = START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as i64;
    let wall = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    steady_secs(&LEAD, wall, ran)
}

/// `steady_now_secs` on the clocks given: `wall` and `ran` (time since the
/// process started) in milliseconds, `lead` the smallest difference between
/// the two seen so far.
fn steady_secs(lead: &AtomicI64, wall: i64, ran: i64) -> i64 {
    let gap = wall - ran;
    let least = lead.fetch_min(gap, Ordering::Relaxed).min(gap);
    (least + ran).div_euclid(1000)
}

/// A number no copy of any torrent in this process has had.
fn next_read_copy() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl TorrentState {
    /// What the read cache keys this torrent's files by, with the info hash:
    /// no two engines holding one hash have the same.
    pub fn read_copy(&self) -> u32 {
        self.read_copy.load(Ordering::Acquire)
    }

    /// The files behind this torrent may no longer be those the read cache
    /// read (moved, renamed, about to be checked): nothing cached before this
    /// is served again.
    pub fn forget_cached_reads(&self) {
        self.read_copy.store(next_read_copy(), Ordering::Release);
    }

    /// Close the open seeding interval and start a new one if still seeding.
    ///
    /// Called at every state change and at the five-minute sweep, so the
    /// counter costs nothing in steady state -- a per-second loop over 300k
    /// torrents to move a number that only changes on transitions is the kind
    /// of cost that turns up in a CPU profile three weeks later.
    ///
    /// ⚠ Folding on the transitions that STOP seeding is the part that has to
    /// be right. Relying on the sweep alone would credit a torrent paused two
    /// minutes after a sweep with the whole five minutes -- an over-count, and
    /// an over-counted obligation is one deleted too early.
    ///
    /// For the same reason `now` counts only as far as real time went
    /// (`steady_now_secs`): a clock set forward has seeded nothing.
    pub fn fold_seed_time(&self, now: i64) {
        use std::sync::atomic::Ordering;
        let now = now.min(steady_now_secs());
        let seeding = (self.status.load(Ordering::Relaxed)
            == crate::torrent::TorrentStatus::Seeding as u8
            || self.is_partial_seed())
            && !self.is_paused.load(Ordering::Relaxed)
            && !self.is_removed.load(Ordering::Relaxed);
        let since = self.seed_since.load(Ordering::Relaxed);
        if since > 0 {
            let delta = (now - since).max(0);
            if delta > 0 {
                self.seed_secs.fetch_add(delta, Ordering::Relaxed);
            }
        }
        // A clock that jumped backwards leaves `since` in the future; storing
        // `now` anyway is what keeps the next fold from crediting the gap.
        self.seed_since
            .store(if seeding { now } else { 0 }, Ordering::Relaxed);
    }

    /// The counter including the interval still open, without mutating it.
    /// What the API should report: folding on a read would make a GET a write.
    pub fn seed_time_now(&self, now: i64) -> i64 {
        use std::sync::atomic::Ordering;
        let now = now.min(steady_now_secs());
        let base = self.seed_secs.load(Ordering::Relaxed);
        let since = self.seed_since.load(Ordering::Relaxed);
        if since > 0 {
            base + (now - since).max(0)
        } else {
            base
        }
    }
}

impl TorrentState {
    /// The class of this torrent's tracker error, from what each listed tracker
    /// last said (`tracker_error_class`). `""` unless every one is in error.
    pub fn tracker_error_class(&self) -> &'static str {
        // The book, then the list: the order `depart` takes them in. The other
        // order can deadlock behind a writer of the list (the lock is fair).
        let book = self.announce_book.lock().unwrap_or_else(|e| e.into_inner());
        let live = self.live_trackers.read();
        let listed: Vec<&str> = live.iter().flatten().map(String::as_str).collect();
        tracker_error_class(&listed, &book, self.added_time, now_secs())
    }

    /// A tracker an edit of the tier list dropped held our session: it is
    /// owed `stopped`, which the list the announcer walks no longer reaches.
    /// False for a torrent no manager holds.
    pub fn file_leaving(
        &self,
        url: String,
        family: crate::tracker::http::Family,
        tracker_id: Option<String>,
    ) -> bool {
        let Some(link) = self.live_trackers.link() else {
            return false;
        };
        link.leaving
            .lock()
            .entry(self.info_hash)
            .or_default()
            .push((url, family, tracker_id));
        link.leaving_n.fetch_add(1, Ordering::Release);
        true
    }

    /// The trackers owed `stopped` by an edit, handed over once.
    pub fn take_leaving(&self) -> Vec<LeavingTracker> {
        let Some(link) = self.live_trackers.link() else {
            return Vec::new();
        };
        if link.leaving_n.load(Ordering::Acquire) == 0 {
            return Vec::new();
        }
        let taken = link
            .leaving
            .lock()
            .remove(&self.info_hash)
            .unwrap_or_default();
        link.leaving_n.fetch_sub(taken.len(), Ordering::AcqRel);
        taken
    }

    /// The peer id this torrent presents to its trackers and its peers.
    ///
    /// `engine_id` is the id the engine would present: its first eight bytes
    /// (the client's fingerprint) are kept, so the id still names this client
    /// and this version; the twelve after them are the torrent's own.
    ///
    /// With several bindings, each listener and dial passes its binding's id
    /// here, and the announce passes the first binding's. The torrent's tail
    /// wins over every binding's: a tail configured on a binding is never
    /// presented for a torrent, nor for a magnet, whose id its torrent takes
    /// over (`MagnetJobs::take_resolved_tail`). Every binding's id starts with the client's
    /// fingerprint (`EngineConfig::resolved_bindings` gives one naming another
    /// client the engine's id), so a torrent is the same peer on every binding
    /// and to every tracker.
    ///
    /// A torrent whose record predates per-torrent ids draws its tail here,
    /// the first time it is asked: at its first announce after the restart
    /// (the `started` every restart sends anyway) or its first handshake,
    /// whichever comes first. Nothing extra is announced, and the rows reach
    /// the store at the pace the scheduler admits torrents, through the
    /// ordinary sweep (`edits_hash`), not all at once at startup.
    pub fn peer_id_or(&self, engine_id: [u8; 20]) -> [u8; 20] {
        let tail = self.own_peer_tail.get_or_init(draw_peer_id_tail);
        let mut id = engine_id;
        id[20 - PEER_ID_TAIL..].copy_from_slice(tail);
        id
    }

    /// This torrent has its own peer id (drawn here or read from its record).
    pub fn has_own_peer_id(&self) -> bool {
        self.own_peer_tail.get().is_some()
    }

    /// Draw this torrent's own peer id tail if it has none. Returns true when
    /// this call drew it. Never replaces one already set.
    pub fn draw_own_peer_id(&self) -> bool {
        let mut drew = false;
        self.own_peer_tail.get_or_init(|| {
            drew = true;
            draw_peer_id_tail()
        });
        drew
    }

    /// Restore the tail read from the record. Anything but twelve ASCII
    /// alphanumerics is ignored: the torrent then draws a new one at its
    /// first use, as one that never had any.
    pub fn restore_own_peer_id(&self, tail: &str) {
        let b = tail.as_bytes();
        if b.len() == PEER_ID_TAIL && b.iter().all(u8::is_ascii_alphanumeric) {
            let mut t = [0u8; PEER_ID_TAIL];
            t.copy_from_slice(b);
            let _ = self.own_peer_tail.set(t);
        }
    }

    /// The tail as the record keeps it, '' for none.
    pub fn own_peer_id_tail(&self) -> String {
        self.own_peer_tail
            .get()
            .map(|t| String::from_utf8_lossy(t).into_owned())
            .unwrap_or_default()
    }

    /// Some tracker has heard `started` and not yet `stopped`: a session is
    /// open there, whatever this process is doing with the torrent.
    pub fn has_announce_session(&self) -> bool {
        self.announce_book
            .lock()
            .map(|book| book.iter().any(|s| s.started))
            .unwrap_or(false)
    }

    /// Open a new announce session: the counters reported to trackers start
    /// from zero again, and every tracker is owed a fresh `started`.
    ///
    /// Called when a session genuinely begins -- the torrent was loaded by
    /// this process, or resumed after a stop. Not on a periodic announce, and
    /// not on a recheck: those are the same session.
    pub fn begin_announce_session(&self) {
        self.session_base_up.store(
            self.total_uploaded.load(Ordering::Relaxed),
            Ordering::Relaxed,
        );
        self.session_base_down.store(
            self.total_downloaded.load(Ordering::Relaxed),
            Ordering::Relaxed,
        );
        if let Ok(mut book) = self.announce_book.lock() {
            for slot in book.iter_mut() {
                slot.started = false;
                slot.completed_owed = false;
                slot.stopped_owed = false;
                // The floor paced the session that ended.
                slot.not_before = 0;
                slot.pace = 0;
                slot.tracker_id = None;
            }
        }
    }

    /// Set the lifetime totals a torrent arrives with -- from its resume
    /// record at boot, or from the record another engine handed over.
    ///
    /// Moves the counted mark with them, so those bytes are never credited to
    /// this process's session: they were moved before it, or by another
    /// engine that already counted them.
    pub fn restore_lifetime(&self, up: u64, down: u64) {
        self.total_uploaded.store(up, Ordering::Relaxed);
        self.total_downloaded.store(down, Ordering::Relaxed);
        self.last_counted_up.store(up, Ordering::Relaxed);
        self.last_counted_down.store(down, Ordering::Relaxed);
    }

    /// Bytes moved since the last call, given the current totals. Each byte is
    /// handed out exactly once, whoever asks: the 1 Hz walk and the removal
    /// race each other on purpose, and both must be able to settle.
    ///
    /// `fetch_max`, not `swap`: a caller holding an older read of the total
    /// would `swap` the mark BACKWARDS, and the next caller would count the
    /// gap a second time. The mark only ever moves forward. And it is touched
    /// only when the total moved, so the walk over a million idle torrents
    /// stays a pair of loads each.
    pub fn take_uncounted_with(&self, up: u64, down: u64) -> (u64, u64) {
        fn take(total: u64, mark: &AtomicU64) -> u64 {
            if mark.load(Ordering::Relaxed) >= total {
                return 0;
            }
            total.saturating_sub(mark.fetch_max(total, Ordering::Relaxed))
        }
        (
            take(up, &self.last_counted_up),
            take(down, &self.last_counted_down),
        )
    }

    /// `take_uncounted_with` on the totals as they are now.
    pub fn take_uncounted(&self) -> (u64, u64) {
        self.take_uncounted_with(
            self.total_uploaded.load(Ordering::Relaxed),
            self.total_downloaded.load(Ordering::Relaxed),
        )
    }

    /// Say that this torrent may now move bytes or has a peer, so the
    /// once-a-second `update_rates` walk must look at it.
    ///
    /// Called wherever traffic can start: a peer session registering, a
    /// piece landing from a source that has no peer (web seeds), a block
    /// served. A no-op once the torrent is in the set, which is nearly every
    /// call, so it can sit on the per-block path; and a no-op for a torrent
    /// no manager holds.
    pub fn mark_hot(&self) {
        if self.in_hot.load(Ordering::SeqCst) {
            return;
        }
        if let Some(l) = self.live_trackers.link() {
            if !self.in_hot.swap(true, Ordering::SeqCst) {
                l.hot.insert(self.info_hash);
            }
        }
    }

    /// Say that this torrent's state changed, so the next `update_rates` tick
    /// recounts the catalogue's per-state figures instead of waiting for its
    /// periodic sweep.
    pub fn note_status_changed(&self) {
        if let Some(l) = self.live_trackers.link() {
            l.dirty.store(true, Ordering::Release);
        }
    }

    /// BEP 3 `uploaded`: bytes sent to peers since the session began.
    pub fn session_uploaded(&self) -> u64 {
        self.total_uploaded
            .load(Ordering::Relaxed)
            .saturating_sub(self.session_base_up.load(Ordering::Relaxed))
    }

    /// BEP 3 `downloaded`: verified bytes received since the session began.
    pub fn session_downloaded(&self) -> u64 {
        self.total_downloaded
            .load(Ordering::Relaxed)
            .saturating_sub(self.session_base_down.load(Ordering::Relaxed))
    }

    /// BEP 3 `left`: bytes this client still needs, from the pieces it holds.
    ///
    /// Not `total_size - downloaded`. The traffic counter knows nothing of data
    /// that was already on disk -- a resumed download, a partial cross-seed --
    /// so the subtraction announced a torrent at 90 % as one at 0 %. The piece
    /// map is the fact; a seed holds everything by definition.
    pub fn bytes_left(&self) -> u64 {
        if self.status.load(Ordering::Relaxed) == TorrentStatus::Seeding as u8 {
            return 0;
        }
        let Some(picker) = self.picker.get() else {
            // No piece map: either a seed (handled above) or a torrent whose
            // state is not known yet. Claiming to need all of it is the answer
            // that never tells a tracker we have data we do not.
            return self.meta.total_size;
        };
        let Ok(p) = picker.lock() else {
            return self.meta.total_size;
        };
        let n = self.meta.num_pieces();
        if n == 0 {
            return 0;
        }
        // O(1): every piece is `piece_length` long except possibly the last.
        let plen = self.meta.piece_length as u64;
        let mut have = p.num_have() as u64 * plen;
        if p.has_piece(n - 1) {
            have = have.saturating_sub(plen - self.meta.piece_size(n - 1) as u64);
        }
        self.meta.total_size.saturating_sub(have)
    }

    /// Keep the DHT's latest estimate of this torrent's swarm (BEP 33), for
    /// display, replacing the last one. Nothing when the torrent is outside a
    /// manager or has been removed.
    pub fn record_dht_swarm(&self, estimate: crate::dht::SwarmEstimate, now: std::time::Instant) {
        // A scrape that ends after the torrent was removed must not put its
        // entry back: the removal has already emptied the cache.
        if self.is_removed.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        if let Some(link) = self.live_trackers.link() {
            link.dht_swarm.put(self.info_hash, estimate, now);
        }
    }

    /// The DHT's estimate of this torrent's swarm, if one is fresh at `now`
    /// (see `dht::SWARM_ESTIMATE_TTL`). Never the trackers' counts.
    pub fn dht_swarm(&self, now: std::time::Instant) -> Option<crate::dht::SwarmEstimate> {
        self.live_trackers
            .link()
            .and_then(|l| l.dht_swarm.get(&self.info_hash, now))
    }

    /// Is this torrent barred from downloading? See `seed_only`.
    pub fn is_seed_only(&self) -> bool {
        self.seed_only.load(Ordering::Relaxed)
    }

    /// Files are skipped and every piece of the others is held: nothing left
    /// to fetch, and yet not a whole copy. Says nothing of the status, so it
    /// is true of a stopped torrent too.
    pub fn selection_done(&self) -> bool {
        self.picker
            .get()
            .is_some_and(|p| p.lock().unwrap_or_else(|e| e.into_inner()).selection_done())
    }

    /// Running with its selection done: it serves the pieces it holds and asks
    /// for none (a BEP 21 partial seed). Its status stays `Downloading`, since
    /// `Seeding` means every piece is held wherever the engine reads it: the
    /// bitfield, HaveAll, `left`. What a user is shown is "seeding".
    pub fn is_partial_seed(&self) -> bool {
        self.status.load(Ordering::Relaxed) == TorrentStatus::Downloading as u8
            && self.selection_done()
    }

    /// Does this torrent lack a piece it means to have?
    pub fn wants_pieces(&self) -> bool {
        self.status.load(Ordering::Relaxed) != TorrentStatus::Seeding as u8
            && self
                .picker
                .get()
                .is_some_and(|p| p.lock().unwrap_or_else(|e| e.into_inner()).wants_any())
    }

    /// Files are skipped and no other piece is lacking, whether there are
    /// others or not: true of a finished selection, and of a torrent whose
    /// files are all skipped.
    pub fn nothing_to_fetch(&self) -> bool {
        self.picker.get().is_some_and(|p| {
            let p = p.lock().unwrap_or_else(|e| e.into_inner());
            p.skips_pieces() && !p.wants_any()
        })
    }

    /// Bytes still to be fetched: `bytes_left` without the skipped pieces.
    /// `left` in an announce stays the whole of what is missing.
    pub fn bytes_to_fetch(&self) -> u64 {
        if self.status.load(Ordering::Relaxed) != TorrentStatus::Seeding as u8 {
            if let Some(p) = self.picker.get() {
                let p = p.lock().unwrap_or_else(|e| e.into_inner());
                if p.skips_pieces() {
                    return (0..self.meta.num_pieces())
                        .filter(|&i| !p.has_piece(i) && p.is_wanted(i))
                        .map(|i| self.meta.piece_size(i) as u64)
                        .sum();
                }
            }
        }
        self.bytes_left()
    }

    /// Per piece, whether a file that is not skipped lies in it. `None` when no
    /// file is skipped.
    fn wanted_mask(&self) -> Option<Vec<bool>> {
        self.with_file_priorities(|prio| {
            prio.contains(&super::piece_picker::PRIO_SKIP).then(|| {
                let mut mask = vec![false; self.meta.num_pieces() as usize];
                for (f, _) in self
                    .meta
                    .files
                    .iter()
                    .zip(prio)
                    .filter(|(f, &p)| f.length > 0 && p != super::piece_picker::PRIO_SKIP)
                {
                    mask[self.pieces_of(f)].fill(true);
                }
                mask
            })
        })
    }

    fn pieces_of(&self, f: &FileEntry) -> std::ops::RangeInclusive<usize> {
        let len = u64::from(self.meta.piece_length.max(1));
        (f.offset / len) as usize..=((f.offset + f.length - 1) / len) as usize
    }

    /// The pieces a copy of the files that are not skipped holds.
    pub fn wanted_pieces(&self) -> Vec<u32> {
        let mask = self.wanted_mask();
        (0..self.meta.num_pieces())
            .filter(|&i| mask.as_ref().is_none_or(|m| m[i as usize]))
            .collect()
    }

    /// A skipped file that is here whole all the same, downloaded before it was
    /// skipped: a copy of the other files does not have it.
    pub fn skipped_but_here(&self) -> Option<usize> {
        let mask = self.wanted_mask()?;
        let save = self.save_path.read().clone();
        let whole = self.bytes_left() == 0;
        let picker = self
            .picker
            .get()
            .map(|p| p.lock().unwrap_or_else(|e| e.into_inner()));
        self.meta.files.iter().enumerate().position(|(i, f)| {
            if f.length == 0 || self.pieces_of(f).all(|p| mask[p]) {
                return false;
            }
            match &picker {
                _ if whole => true,
                Some(p) => self.pieces_of(f).all(|i| p.has_piece(i as u32)),
                // Never checked: the size on the disk is all there is to go by.
                None => std::fs::metadata(self.meta.disk_path(&save, i))
                    .is_ok_and(|m| m.len() >= f.length),
            }
        })
    }

    /// Bytes of the files that are not skipped, `None` when none is.
    pub fn wanted_size(&self) -> Option<u64> {
        self.with_file_priorities(|prio| {
            prio.contains(&super::piece_picker::PRIO_SKIP).then(|| {
                self.meta
                    .files
                    .iter()
                    .zip(prio)
                    .filter(|(_, &p)| p != super::piece_picker::PRIO_SKIP)
                    .map(|(f, _)| f.length)
                    .sum()
            })
        })
    }

    /// The last wanted piece just came in, or the last file still lacking was
    /// just skipped: note when, start counting seed time, and tell the
    /// completion listener. No `completed` event for the trackers: that one
    /// says a whole copy exists (BEP 3).
    pub fn note_selection_done(&self) {
        self.completed_time.store(now_secs(), Ordering::Relaxed);
        self.fold_seed_time(now_secs());
        self.note_status_changed();
        self.notify_completed();
    }

    /// The PEX / IPv6 policy this torrent runs under.
    /// Signal that this torrent finished downloading. Cheap and non-blocking,
    /// and a no-op for a torrent with no engine behind it.
    pub fn notify_completed(&self) {
        if let Some(tx) = self.completed_tx.get() {
            let _ = tx.send(self.info_hash);
        }
    }

    /// The dial ceilings this torrent runs under.
    pub fn limiter(&self) -> &crate::tracker::dial_limiter::DialLimiter {
        self.limiter
            .get()
            .map(|l| l.as_ref())
            .unwrap_or(&crate::tracker::dial_limiter::DEFAULT_LIMITER)
    }

    /// The engine (and client) caps this torrent runs under.
    pub fn engine_rates(&self) -> &crate::torrent::ratelimit::EngineRates {
        self.rates
            .get()
            .map(|r| r.as_ref())
            .unwrap_or(&crate::torrent::ratelimit::UNLIMITED)
    }

    /// Every bucket a block of this torrent has to clear, narrowest first.
    pub fn rate_chain(
        &self,
        dir: crate::torrent::ratelimit::Dir,
    ) -> crate::torrent::ratelimit::Chain<'_> {
        crate::torrent::ratelimit::Chain::new(
            self.own_rates.get().map(|b| b.as_ref()),
            self.engine_rates(),
            dir,
        )
    }

    /// This torrent's own caps in bytes/s, `(up, down)`. 0 = none.
    pub fn rate_limits(&self) -> (u64, u64) {
        self.own_rates
            .get()
            .map_or((0, 0), |p| (p.up.rate(), p.down.rate()))
    }

    /// Set this torrent's own caps in bytes/s; `None` leaves a direction as it
    /// is, 0 lifts it. Clearing a torrent that never had a cap allocates
    /// nothing -- a bulk "unlimited" over the whole hoard must not build a
    /// million empty buckets.
    pub fn set_rate_limits(&self, up: Option<u64>, down: Option<u64>) {
        let wants = up.is_some_and(|v| v > 0) || down.is_some_and(|v| v > 0);
        let pair = match self.own_rates.get() {
            Some(p) => p,
            None if wants => self.own_rates.get_or_init(Default::default),
            None => return,
        };
        if let Some(v) = up {
            pair.up.set_rate(v);
        }
        if let Some(v) = down {
            pair.down.set_rate(v);
        }
    }

    /// This torrent's download order; the default when none was set.
    pub fn download_order(&self) -> super::piece_picker::DownloadOrder {
        self.download_order
            .read()
            .as_deref()
            .cloned()
            .unwrap_or_default()
    }

    /// Run `f` on the per-file priorities as stored (empty = all normal),
    /// without copying them.
    pub fn with_file_priorities<R>(&self, f: impl FnOnce(&[u8]) -> R) -> R {
        match self.download_order.read().as_deref() {
            Some(o) => f(&o.file_prio),
            None => f(&[]),
        }
    }

    /// `(sequential, first_last)` without copying the per-file list: what a
    /// listing row reports, read for every torrent of a page.
    pub fn download_order_flags(&self) -> (bool, bool) {
        self.download_order
            .read()
            .as_deref()
            .map_or((false, false), |o| (o.sequential, o.first_last))
    }

    /// The order as the resume record keeps it: `None` for the default.
    pub fn stored_download_order(&self) -> Option<super::piece_picker::DownloadOrder> {
        self.download_order.read().as_deref().cloned()
    }

    /// Replace this torrent's download order and hand it to the picker.
    /// Returns whether anything changed.
    ///
    /// The default is stored as `None`, so turning every setting back off
    /// frees what turning one on allocated. A torrent with no picker -- a
    /// seed -- keeps the settings for display and for the day a recheck gives
    /// it pieces to fetch (`apply_download_order`), and pays nothing else:
    /// with nothing to pick, an order has nothing to act on.
    pub fn set_download_order(&self, mut order: super::piece_picker::DownloadOrder) -> bool {
        let n = self.meta.files.len();
        if order.file_prio.len() != n
            || order
                .file_prio
                .iter()
                .all(|&p| p == super::piece_picker::PRIO_NORMAL)
        {
            // A record from another file list (it cannot happen for one
            // info-hash, but a stray value must not index out of range), or
            // all normal: nothing per file to keep.
            order.file_prio = Vec::new();
        }
        let new = if order.is_default() {
            None
        } else {
            Some(Box::new(order))
        };
        {
            let mut slot = self.download_order.write();
            if *slot == new {
                return false;
            }
            *slot = new;
        }
        self.apply_download_order();
        true
    }

    /// Hand the current order to the picker, if this torrent has one. Called
    /// when the order changes and when a picker is created for a torrent that
    /// had none (a recheck of a seed).
    pub fn apply_download_order(&self) {
        let Some(picker) = self.picker.get() else {
            return;
        };
        let order = {
            let slot = self.download_order.read();
            slot.as_deref().and_then(|o| {
                super::piece_picker::PickOrder::build(
                    o,
                    &self.meta.files,
                    self.meta.piece_length,
                    self.meta.num_pieces(),
                )
            })
        };
        if let Ok(mut p) = picker.lock() {
            p.set_order(order);
        }
    }

    pub fn policy(&self) -> &crate::peer::extension::PeerPolicy {
        self.policy
            .get()
            .map(|p| p.as_ref())
            .unwrap_or(&crate::peer::extension::DEFAULT_POLICY)
    }

    /// The have-broadcast sender, creating the channel on first use.
    ///
    /// Only the download path calls this, and only when a piece completes, so
    /// a torrent that merely seeds never allocates the ring at all.
    pub fn have_sender(&self) -> broadcast::Sender<u32> {
        if let Some(tx) = self.have_tx.read().as_ref() {
            return tx.clone();
        }
        let mut slot = self.have_tx.write();
        // Another thread may have created it while we waited for the write lock.
        if let Some(tx) = slot.as_ref() {
            return tx.clone();
        }
        let tx = broadcast::channel(256).0;
        *slot = Some(tx.clone());
        tx
    }

    /// Subscribe to the have-broadcast, if there is one.
    ///
    /// Deliberately does NOT create the channel: a peer session attaching to a
    /// seeding torrent would otherwise allocate the very ring this scheme
    /// exists to avoid, once per torrent, the first time anyone connected.
    pub fn subscribe_have(&self) -> Option<broadcast::Receiver<u32>> {
        self.have_tx.read().as_ref().map(|tx| tx.subscribe())
    }

    /// Drop the have-broadcast. Called when the torrent reaches Seeding.
    ///
    /// Existing subscribers keep their `Receiver` and simply see the channel
    /// close, which is exactly right: there will be no further pieces to
    /// announce. If a recheck later finds the torrent incomplete, the download
    /// path calls `have_sender` and a fresh channel is built.
    pub fn release_have_tx(&self) {
        *self.have_tx.write() = None;
    }

    /// The expected SHA-1 of one piece, loading the hash table on first use.
    ///
    /// Returns `None` when the table cannot be read -- no blob in the store for
    /// this info-hash, or a blob that does not parse. Callers MUST treat that
    /// as "cannot verify", never as "verified": the two call sites compare
    /// against the returned hash, so a `None` has to fail the piece rather than
    /// pass it.
    pub fn piece_hash(&self, piece: u32) -> Option<[u8; 20]> {
        let table = {
            let mut slot = match self.piece_hashes.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            if slot.is_none() {
                let ih = self.info_hash_hex();
                let bytes = match self.metainfo_bytes() {
                    Some(b) => b,
                    None => {
                        tracing::error!(
                            info_hash = %ih,
                            "no metainfo in the store; refusing to verify"
                        );
                        return None;
                    }
                };
                match crate::torrent::metainfo::piece_hashes_from_bytes(&bytes) {
                    Ok(h) => {
                        if h.len() as u32 != self.meta.num_pieces {
                            tracing::error!(
                                info_hash = %ih,
                                "piece hashes disagree with metadata: {} in the store, {} expected; refusing to verify",
                                h.len(), self.meta.num_pieces
                            );
                            return None;
                        }
                        *slot = Some(Arc::new(h));
                    }
                    Err(e) => {
                        tracing::error!(info_hash = %ih, "cannot parse the stored metainfo: {}", e);
                        return None;
                    }
                }
            }
            // Clone the Arc, not the table, and drop the lock before indexing.
            slot.clone()?
        };
        table.get(piece as usize).copied()
    }

    /// This torrent's metainfo bytes, or None when the store has no blob for
    /// it. The single point where a runtime path obtains a .torrent.
    pub fn metainfo_bytes(&self) -> Option<Vec<u8>> {
        let src = self.blob_source.get()?;
        src(&self.info_hash_hex())
    }

    /// The info-hash as lowercase hex, which is how the store keys it.
    pub fn info_hash_hex(&self) -> String {
        crate::torrent::hex_encode(&self.info_hash)
    }

    /// Drop the piece hash table.
    ///
    /// Called when a torrent reaches Seeding, by download completion or by a
    /// recheck that found everything. A seeder never verifies: it reads a piece
    /// off disk and sends it. Keeping the table would hand back the 20 bytes
    /// per piece this whole scheme exists to avoid -- 20.1 KiB for the average
    /// production torrent -- for the entire remaining life of the torrent,
    /// which for a seedbox is forever.
    ///
    /// Safe to call at any time and from any thread: a verification in flight
    /// holds its own `Arc` and finishes against the table it started with, and
    /// anything that needs the hashes again just reloads them.
    pub fn release_piece_hashes(&self) {
        let mut slot = match self.piece_hashes.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        *slot = None;
        drop(slot);
        let mut v2 = match self.v2_checks.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        *v2 = None;
        drop(v2);
        // A seed writes nothing: what the writes found out goes too.
        self.forget_write_verdicts();
    }

    /// `release_piece_hashes` from the async runtime: a table being loaded or
    /// read right now is left to whoever is at it.
    pub fn try_release_piece_hashes(&self) {
        if let Ok(mut slot) = self.piece_hashes.try_lock() {
            *slot = None;
        }
        if let Ok(mut slot) = self.v2_checks.try_lock() {
            *slot = None;
        }
    }

    /// Whether a whole piece -- alignment padding included, as `map_block`
    /// reads it -- is the piece the metainfo describes. None when it cannot
    /// be told: no metainfo to check against, which a caller must treat as a
    /// refusal, never as a pass.
    pub fn verify_piece(&self, piece: u32, data: &[u8]) -> Option<bool> {
        Some(self.piece_check(piece)?.matches(data))
    }

    /// What a piece is checked against, owned: taken here, where the table is
    /// loaded, and applied wherever the hashing runs (a blocking thread).
    pub fn piece_check(&self, piece: u32) -> Option<PieceCheck> {
        if !self.meta.v2 {
            return self.piece_hash(piece).map(PieceCheck::V1);
        }
        let table = {
            let mut slot = match self.v2_checks.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            if slot.is_none() {
                let bytes = self.metainfo_bytes()?;
                // A metainfo that gives no table never will: an empty one is
                // kept in its place, which answers None for every piece.
                // Looked for again, each piece would read and parse the whole
                // metainfo, and log the same error. A metainfo the store does
                // not have (above) is asked for again.
                let table = match crate::torrent::metainfo::v2_piece_table(&bytes) {
                    Ok(t) if t.len() as u32 == self.meta.num_pieces => t,
                    Ok(t) => {
                        tracing::error!(info_hash = %self.info_hash_hex(), "v2 piece table has {} entries, {} pieces expected; refusing to verify", t.len(), self.meta.num_pieces);
                        Vec::new()
                    }
                    Err(e) => {
                        tracing::error!(info_hash = %self.info_hash_hex(), "v2 piece table: {e}; refusing to verify");
                        Vec::new()
                    }
                };
                *slot = Some(Arc::new(table));
            }
            slot.clone()?
        };
        table.get(piece as usize).cloned().map(PieceCheck::V2)
    }

    pub fn new(meta: TorrentMeta, save_path: PathBuf, seed_mode: bool) -> Self {
        Self::new_with_times(meta, save_path, seed_mode, None, None, !seed_mode)
    }

    /// Create a TorrentState, optionally restoring added_time / completed_time
    /// from fastresume. `None` falls back to `SystemTime::now()` (fresh add).
    pub fn new_with_times(
        mut meta: TorrentMeta,
        save_path: PathBuf,
        seed_mode: bool,
        added_time_override: Option<i64>,
        completed_time_override: Option<i64>,
        // A picker is ~5 bytes per piece and is useless to a torrent that has
        // nothing left to pick. The caller knows whether this one still needs
        // one; it is NOT the same question as `seed_mode`, because a torrent
        // added as a download and since completed is no longer picking either.
        needs_picker: bool,
    ) -> Self {
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let added = added_time_override.filter(|&t| t > 0).unwrap_or(now_secs);
        let completed = completed_time_override
            .filter(|&t| t > 0)
            .unwrap_or(if seed_mode { now_secs } else { 0 });
        let ih = meta.info_hash;
        let status = if seed_mode {
            TorrentStatus::Seeding as u8
        } else {
            TorrentStatus::Stopped as u8
        };
        let picker: OnceLock<Arc<Mutex<PiecePicker>>> = OnceLock::new();
        if needs_picker {
            let _ = picker.set(Arc::new(Mutex::new(PiecePicker::new(meta.num_pieces()))));
        }
        // Only downloaders use the have-broadcast; seeders never send/subscribe,
        // so skip the 256-slot ring allocation for every seeder.
        // Built lazily by `have_sender`; a seeder never asks for one.
        Self {
            live_trackers: TrackerTiers::new(std::mem::take(&mut meta.trackers)),
            announced_peer_id: RwLock::new(None),
            own_peer_tail: OnceLock::new(),
            in_hot: AtomicBool::new(false),
            meta,
            save_path: RwLock::new(save_path),
            info_hash: ih,
            added_time: added,
            completed_time: AtomicI64::new(completed),
            seed_mode,
            status: AtomicU8::new(status),
            total_uploaded: AtomicU64::new(0),
            total_downloaded: AtomicU64::new(0),
            peers_connected: AtomicUsize::new(0),
            peers_interested: AtomicUsize::new(0),
            pex_peers_discovered: AtomicU64::new(0),
            policy: std::sync::OnceLock::new(),
            limiter: std::sync::OnceLock::new(),
            rates: std::sync::OnceLock::new(),
            own_rates: std::sync::OnceLock::new(),
            prealloc_print: AtomicU64::new(0),
            download_order: RwLock::new(None),
            completed_tx: std::sync::OnceLock::new(),
            blob_source: std::sync::OnceLock::new(),
            is_paused: AtomicBool::new(false),
            pending_announce_event: AtomicU8::new(ANNOUNCE_EVENT_NONE),
            announce_book: Mutex::new(Vec::new()),
            session_base_up: AtomicU64::new(0),
            session_base_down: AtomicU64::new(0),
            last_counted_up: AtomicU64::new(0),
            last_counted_down: AtomicU64::new(0),
            seed_secs: AtomicI64::new(0),
            seed_since: AtomicI64::new(0),
            serving_suspended: AtomicBool::new(false),
            is_removed: AtomicBool::new(false),
            rechecking: AtomicBool::new(false),
            recheck_owed: AtomicBool::new(false),
            check_verdict_in: AtomicBool::new(false),
            proof_holds: AtomicU32::new(0),
            check_gen: AtomicU64::new(0),
            check_publish: parking_lot::Mutex::new(()),
            check_waiting: AtomicU32::new(0),
            proof_gen: AtomicU64::new(0),
            recheck_done: AtomicU32::new(0),
            read_copy: AtomicU32::new(next_read_copy()),
            write_state: RwLock::new(WriteState::default()),
            recheck_note: AtomicBool::new(false),
            piece_hashes: Mutex::new(None),
            proofs: super::proof::Proofs::default(),
            v2_checks: Mutex::new(None),
            picker,
            have_tx: RwLock::new(None),
            upload_rate: RateTracker::new(),
            download_rate: RateTracker::new(),
            scrape_seeders: AtomicU32::new(0),
            scrape_leechers: AtomicU32::new(0),
            scrape_known: AtomicBool::new(false),
            current_tracker: Mutex::new(None),
            last_announce_ok: AtomicBool::new(false),
            announced_port: std::sync::atomic::AtomicU16::new(0),
            last_announce_error: Mutex::new(String::new()),
            disk_write_failures: AtomicU32::new(0),
            last_announce_at: AtomicI64::new(0),
            next_announce_at: AtomicI64::new(0),
            error_msg: Mutex::new(String::new()),
            data_lost: std::sync::atomic::AtomicBool::new(false),
            seed_only: std::sync::atomic::AtomicBool::new(false),
            files_absent: AtomicBool::new(false),
            data_vol: std::sync::atomic::AtomicU64::new(0),
            piece_mem: OnceLock::new(),
            files_checked: std::sync::atomic::AtomicU8::new(0),
            peers: PeerRegistry::default(),
            saved_fingerprint: AtomicU64::new(0),
            saved_num_have: AtomicU32::new(0),
        }
    }

    /// Taken by a recheck from its last look at `check_gen` to the end of its
    /// verdict (pieces, status, the record written), and by a stop around
    /// what it changes. A stop that moved `check_gen` after that last look,
    /// with nothing held, let the verdict land on a stopped torrent; it now
    /// lands before the verdict, which then does not publish, or after it,
    /// and finds it finished. Nothing slow is done under it but the write.
    pub(super) fn check_publish(&self) -> parking_lot::MutexGuard<'_, ()> {
        self.check_publish.lock()
    }

    /// A job is proving what this torrent shares with another one, and will
    /// check it when done. Until the returned guard is dropped the torrent
    /// reads as checking, and a verification asked from outside is a no-op.
    pub fn hold_for_proof(self: &Arc<Self>) -> ProofHold {
        let gen = self.check_gen.load(Ordering::SeqCst);
        self.proof_gen.store(gen, Ordering::SeqCst);
        self.proof_holds.fetch_add(1, Ordering::SeqCst);
        ProofHold(self.clone(), gen)
    }

    /// Take over a hold that was placed when the torrent was created, so that
    /// no reader ever saw it without (`start_held`).
    pub fn adopt_proof_hold(self: &Arc<Self>) -> ProofHold {
        ProofHold(self.clone(), self.proof_gen.load(Ordering::SeqCst))
    }

    /// Created already held, for a torrent whose add is followed by a proof.
    pub fn start_held(&self) {
        self.proof_gen
            .store(self.check_gen.load(Ordering::SeqCst), Ordering::SeqCst);
        self.proof_holds.fetch_add(1, Ordering::SeqCst);
    }

    /// A check of this torrent waits for its turn until the guard is dropped.
    /// Counted, not a flag: a recheck and a proof can wait at once.
    pub fn wait_for_check(self: &Arc<Self>) -> CheckWait {
        self.check_waiting.fetch_add(1, Ordering::SeqCst);
        CheckWait(self.clone())
    }

    /// What the piece map is filed under: this torrent object, not its hash,
    /// which two engines can share.
    fn seen_key(&self) -> usize {
        self as *const Self as usize
    }

    /// A check of every piece starts reading: the figure at 0 and an empty
    /// piece map.
    pub fn begin_recheck_progress(&self) {
        self.begin_recheck_progress_of(0..self.meta.num_pieces());
    }

    /// A check of the pieces `scope` starts, or is asked: the figure at 0 and
    /// an empty piece map. Set when the check is asked as well, so the
    /// Content tab knows which files a waiting check is for.
    pub fn begin_recheck_progress_of(&self, scope: std::ops::Range<u32>) {
        let words = (self.meta.num_pieces() as usize).div_ceil(64);
        RECHECK_SEEN.lock().insert(
            self.seen_key(),
            CheckSeen {
                scope,
                bits: vec![0u64; words].into_boxed_slice(),
            },
        );
        self.recheck_done.store(0, Ordering::SeqCst);
    }

    /// The pieces the check of this torrent reads, asked or running; `None`
    /// when there is none.
    pub fn recheck_scope(&self) -> Option<std::ops::Range<u32>> {
        RECHECK_SEEN
            .lock()
            .get(&self.seen_key())
            .map(|c| c.scope.clone())
    }

    /// No check is reading: no figure and no map. The figure goes first, a
    /// reader seeing `rechecking` false must not find one left over.
    pub fn end_recheck_progress(&self) {
        self.recheck_done.store(0, Ordering::SeqCst);
        RECHECK_SEEN.lock().remove(&self.seen_key());
    }

    /// The running check has read `piece`, whatever its verdict.
    pub fn mark_rechecked(&self, piece: u32) {
        if let Some(c) = RECHECK_SEEN.lock().get_mut(&self.seen_key()) {
            if let Some(w) = c.bits.get_mut(piece as usize / 64) {
                *w |= 1 << (piece % 64);
            }
        }
    }

    /// Bytes of the stream range `[offset, offset + len)` lying in pieces the
    /// running check has read; `None` when no check is reading.
    pub fn rechecked_bytes(&self, offset: u64, len: u64) -> Option<u64> {
        let guard = RECHECK_SEEN.lock();
        let map = &guard.get(&self.seen_key())?.bits;
        if len == 0 {
            return Some(0);
        }
        let pl = self.meta.piece_length.max(1) as u64;
        let end = offset + len;
        let mut n = 0;
        for i in (offset / pl)..=((end - 1) / pl) {
            let seen = map
                .get(i as usize / 64)
                .is_some_and(|w| w & (1 << (i % 64)) != 0);
            if seen {
                n += end.min((i + 1) * pl) - offset.max(i * pl);
            }
        }
        Some(n)
    }

    /// True while a check of this torrent waits for its turn on the disk and
    /// none of its checks is reading yet. Read with the state: it means
    /// something only while the torrent shows as checking.
    pub fn waiting_for_check(&self) -> bool {
        self.check_waiting.load(Ordering::SeqCst) > 0
            && self.recheck_done.load(Ordering::SeqCst) == 0
    }

    /// True while a proof holds this torrent, and no stop called it off.
    pub fn held_for_proof(&self) -> bool {
        self.proof_holds.load(Ordering::SeqCst) > 0
            && self.proof_gen.load(Ordering::SeqCst) == self.check_gen.load(Ordering::SeqCst)
    }

    /// The data is missing: park the torrent instead of promising pieces we
    /// cannot deliver. Suspending the serve path is what stops the bleeding —
    /// every request was allocating a formatted error only to reject the peer.
    /// Idempotent: the first caller wins, later ones are cheap loads.
    pub fn mark_error(&self, msg: &str) {
        if self.status.load(Ordering::Relaxed) == TorrentStatus::Error as u8 {
            return;
        }
        if let Ok(mut g) = self.error_msg.lock() {
            *g = msg.to_string();
        }
        self.status
            .store(TorrentStatus::Error as u8, Ordering::Relaxed);
        self.note_status_changed();
        self.serving_suspended.store(true, Ordering::Relaxed);
        tracing::warn!("torrent {:?} parked in error: {}", self.meta.name, msg);
    }

    /// The disk refused what we fetched: stop fetching, keep serving.
    ///
    /// Deliberately not `mark_error`, which also suspends the serve path. That
    /// is right when the data has gone -- there is nothing left to offer -- and
    /// wrong here: a volume that is full or read-only still READS, and a node
    /// that stopped seeding everything it holds because one download could not
    /// write would have traded a stalled torrent for a stalled library.
    pub fn mark_write_error(&self, msg: &str) {
        if self.status.load(Ordering::Relaxed) == TorrentStatus::Error as u8 {
            return;
        }
        if let Ok(mut g) = self.error_msg.lock() {
            *g = msg.to_string();
        }
        self.status
            .store(TorrentStatus::Error as u8, Ordering::Relaxed);
        self.note_status_changed();
        tracing::error!(torrent = %self.meta.name, "stopped fetching: {}", msg);
    }

    /// Before the first peer is told what we hold: check that the files on
    /// disk can back it. Once per torrent per run, lazily -- a library of a
    /// million torrents pays one `stat` per file only for the torrents that
    /// are actually used, never at startup.
    ///
    /// A saved bitfield is believed without reading a byte, so one that was
    /// damaged (a digit flipped in the database) or outlived its data (a file
    /// cut short, deleted, replaced) would offer and serve pieces that were
    /// never there. This does not hash anything: it only refuses the claim
    /// of bytes past the end of a file, or in a file gone from a folder that
    /// is there. Files absent as a whole (an unmounted disk) park the torrent
    /// without retracting anything. A hole inside a file is for a recheck.
    pub async fn verify_files_once(self: &Arc<Self>) {
        // A download that holds nothing has nothing to doubt: no thread hop
        // for it, a session of a fresh download starts as fast as ever.
        if self.files_checked.load(Ordering::SeqCst) == 0 {
            let nothing_held = self
                .picker
                .get()
                .is_some_and(|p| p.lock().unwrap().num_have() == 0);
            if nothing_held {
                let _ =
                    self.files_checked
                        .compare_exchange(0, 2, Ordering::SeqCst, Ordering::SeqCst);
                return;
            }
        }
        match self
            .files_checked
            .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
        {
            Ok(_) => {
                let t = self.clone();
                let _ = tokio::task::spawn_blocking(move || t.check_files_back_the_state()).await;
                self.files_checked.store(2, Ordering::SeqCst);
            }
            Err(2) => {}
            // Another session is at it: do not tell our peer anything first.
            Err(_) => {
                for _ in 0..100 {
                    if self.files_checked.load(Ordering::SeqCst) == 2 {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            }
        }
    }

    fn check_files_back_the_state(&self) {
        // A recheck reads the disk and is the authority.
        if self.status.load(Ordering::Relaxed) == TorrentStatus::Checking as u8 {
            return;
        }
        // Nothing held: nothing to doubt.
        if let Some(p) = self.picker.get() {
            if p.lock().unwrap().num_have() == 0 {
                return;
            }
        }
        self.apply_files_verdict(self.assess_files());
    }

    /// Before a check carried over from a restart or an engine move reads
    /// anything: when the files are absent as a whole (a disk not mounted,
    /// judged as a start judges it), the torrent is parked with its pieces
    /// kept, and true is returned. Such a check must not run: reading nothing
    /// it would publish "nothing held" over pieces only the missing disk
    /// hides, save it, and clear its mark, and a complete seed waiting its
    /// turn came back at 0 % and downloaded everything. It runs once the park
    /// is lifted (`TorrentManager::run_owed_checks`).
    ///
    /// Touches the disk (one `stat` per file): never on the async runtime.
    pub fn park_if_offline(&self) -> bool {
        match self.assess_files() {
            FilesVerdict::Offline(msg) => {
                self.park_absent(&msg);
                tracing::warn!(
                    torrent = %self.meta.name,
                    "parked, its check left for when the disk is back: {}",
                    msg
                );
                true
            }
            _ => false,
        }
    }

    /// The torrent holds data and its files cannot be reached now: absent as
    /// a whole with their disk (judged as a start judges it), or a disk that
    /// refuses to answer. Files deleted from the disk they were on do not
    /// count: those are gone for good.
    ///
    /// Touches the disk (one `stat` per file): never on the async runtime.
    pub fn files_out_of_reach(&self) -> bool {
        let holds = self
            .picker
            .get()
            .is_none_or(|p| p.lock().unwrap().num_have() > 0);
        holds
            && (self.files_absent.load(Ordering::Relaxed)
                || matches!(
                    self.assess_files(),
                    FilesVerdict::Offline(_) | FilesVerdict::Unreadable(_)
                ))
    }

    /// Act on what `assess_files` found. Returns whether the torrent is left
    /// with no park of its own making (the files back the state).
    fn apply_files_verdict(&self, verdict: FilesVerdict) -> bool {
        match verdict {
            FilesVerdict::Fine => true,
            FilesVerdict::Offline(msg) => {
                self.park_absent(&msg);
                tracing::warn!(torrent = %self.meta.name, "parked: {}", msg);
                false
            }
            FilesVerdict::Unreadable(msg) => {
                self.mark_error(&msg);
                false
            }
            FilesVerdict::Lost(lost, msg) => {
                let n = self.retract_pieces(&lost, &msg);
                if n > 0 {
                    tracing::warn!(torrent = %self.meta.name, "{} piece(s) claimed by the saved state are not on disk", n);
                }
                n == 0
            }
        }
    }

    /// What the files on disk say about the pieces the state claims, without
    /// changing anything but the recorded filesystem (on a good verdict).
    /// One `stat` per file.
    fn assess_files(&self) -> FilesVerdict {
        let save = self.save_path.read().clone();
        // No folder at all is a volume that is not mounted, not a loss of
        // pieces: park it, keep what it holds recorded, and lift the park
        // when the volume is back.
        if !save.exists() {
            return FilesVerdict::Offline(format!(
                "save path {} is not there. The torrent comes back by itself once its disk is \
                 mounted, or recheck this torrent",
                save.display()
            ));
        }
        let plen = self.meta.piece_length as u64;
        // (file index, path, bytes on disk) for every file of the torrent with
        // a length, and the files that are not there.
        let mut found: Vec<(usize, PathBuf, u64)> = Vec::new();
        let mut absent: Vec<(usize, PathBuf)> = Vec::new();
        for (i, f) in self.meta.files.iter().enumerate() {
            if f.length == 0 {
                continue;
            }
            let path = self.meta.disk_path(&save, i);
            // Only a file that is not there is a file of zero bytes. A stat
            // the disk refused (permissions, an I/O error, a mount that went
            // away) says nothing about the pieces: park the torrent and leave
            // its bitfield for when the disk answers, as a read would.
            match std::fs::metadata(&path) {
                Ok(m) => found.push((i, path, m.len())),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => absent.push((i, path)),
                Err(e) => {
                    return FilesVerdict::Unreadable(format!(
                        "cannot stat {}: {}",
                        path.display(),
                        e
                    ))
                }
            }
        }
        // Every file there at its full length: this is a good verdict, and
        // the filesystem it was found on is the one to compare against the
        // next time files are missing. One `statvfs`.
        let whole = absent.is_empty()
            && found
                .iter()
                .all(|(i, _, len)| *len >= self.meta.files[*i].length);
        if whole {
            if let Some((_, p, _)) = found.first() {
                self.note_data_vol(p);
            }
            return FilesVerdict::Fine;
        }
        // Only a missing file the state claims pieces of says anything about
        // the disk. One the torrent holds no piece of is a download that has
        // not got there yet (its folder not created): taken for an unmounted
        // disk, it would park a download in progress, and on a pool any such
        // file would. No picker is a torrent loaded whole: every file counts.
        let absent: Vec<(usize, PathBuf)> = match self.picker.get() {
            None => absent,
            Some(p) => {
                let p = p.lock().unwrap();
                absent
                    .into_iter()
                    .filter(|(i, _)| {
                        let f = &self.meta.files[*i];
                        let (from, to) = (f.offset / plen, (f.offset + f.length - 1) / plen);
                        (from..=to).any(|piece| p.has_piece(piece as u32))
                    })
                    .collect()
            }
        };
        if let Some((_, first_absent)) = absent.first() {
            if self.absent_means_offline(first_absent, found.is_empty(), &absent) {
                let first = absent
                    .iter()
                    .take(3)
                    .map(|(_, p)| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                return FilesVerdict::Offline(format!(
                    "not found under {}, e.g. {}. Its disk looks not mounted: the torrent \
                     comes back by itself once it is, or recheck this torrent",
                    save.display(),
                    first
                ));
            }
        }
        // A file that is there but shorter, or a file deleted: the bytes it
        // lacks, and every piece that touches them, are no longer held.
        let mut lost: Vec<u32> = Vec::new();
        let mut short: Vec<String> = Vec::new();
        let mut gaps: Vec<(usize, PathBuf, u64)> = found
            .into_iter()
            .filter(|(i, _, actual)| *actual < self.meta.files[*i].length)
            .collect();
        gaps.extend(absent.into_iter().map(|(i, p)| (i, p, 0)));
        gaps.sort_by_key(|(i, _, _)| *i);
        for (i, path, actual) in &gaps {
            let f = &self.meta.files[*i];
            let (from, to) = (f.offset + actual, f.offset + f.length);
            lost.extend((from / plen..=(to - 1) / plen).map(|p| p as u32));
            short.push(format!(
                "{} ({} of {} bytes)",
                path.display(),
                actual,
                f.length
            ));
        }
        let msg = format!(
            "files on disk are shorter than the saved state claims: {}. The pieces they \
             cannot hold are no longer counted as held; recheck this torrent once the data \
             is back",
            short.iter().take(3).cloned().collect::<Vec<_>>().join(", ")
        );
        FilesVerdict::Lost(lost, msg)
    }

    /// Stop counting `pieces` as held, and say why in the torrent's error.
    /// Returns how many were held. Nothing held: nothing changes and nothing
    /// is said, so a failure that repeats does not repeat its report.
    ///
    /// A torrent with no picker (loaded complete, or trusted by
    /// skip_checking) gets one holding everything else: the bitfield is where
    /// the loss is recorded, saved and offered to peers.
    pub fn retract_pieces(&self, pieces: &[u32], msg: &str) -> usize {
        let mut created = false;
        let picker = self.picker.get_or_init(|| {
            created = true;
            let n = self.meta.num_pieces();
            let mut p = PiecePicker::new(n);
            p.import_bitfield(&super::full_bitfield(n));
            Arc::new(Mutex::new(p))
        });
        if created {
            if let Some(mem) = self.piece_mem.get() {
                picker.lock().unwrap().attach_mem(mem.clone());
            }
            self.apply_download_order();
        }
        let mut cleared = Vec::new();
        {
            let mut p = picker.lock().unwrap();
            for piece in pieces {
                if p.has_piece(*piece) {
                    p.clear_have(*piece);
                    cleared.push(*piece);
                }
            }
        }
        if !cleared.is_empty() {
            self.mark_data_lost(msg);
            self.report_lost(&cleared);
        }
        cleared.len()
    }

    /// Have the connected peers told that we no longer hold `pieces` (BEP 54).
    ///
    /// ⚠ Called once the bitfield AND the status say so: a seed's bitfield is
    /// read off its status, so a peer that connects before the status changes
    /// is still offered everything, and must find the loss after what it saw.
    pub fn report_lost(&self, pieces: &[u32]) {
        let noted = self
            .picker
            .get()
            .is_some_and(|p| p.lock().unwrap().note_lost(pieces));
        if noted {
            self.wake_sessions();
        }
    }

    /// Wake every session of this torrent, to look at what changed for its
    /// peer. An idle seeding session has no timer to do it on.
    pub fn wake_sessions(&self) {
        self.peers.for_each(|p| p.punch_wake.notify_one());
    }

    /// Pieces we counted as held are not on the disk any more, or never
    /// were: say so where the API says torrent errors, and stop presenting
    /// the torrent as whole.
    ///
    /// Like `mark_write_error` and for the same reason it does not suspend
    /// serving: the pieces still held are good. A seed becomes an errored
    /// download; the lost pieces are fetched again once a recheck says the
    /// disk is dealt with. Always replaces the message -- this is news.
    pub fn mark_data_lost(&self, msg: &str) {
        if let Ok(mut g) = self.error_msg.lock() {
            *g = msg.to_string();
        }
        self.data_lost.store(true, Ordering::Relaxed);
        // Pieces are gone now, not just out of reach: no longer a park that
        // lifts by itself.
        self.set_files_absent(false);
        let cur = self.status.load(Ordering::Relaxed);
        if cur == TorrentStatus::Seeding as u8 || cur == TorrentStatus::Downloading as u8 {
            self.status
                .store(TorrentStatus::Error as u8, Ordering::Relaxed);
            self.note_status_changed();
        }
        tracing::error!(torrent = %self.meta.name, "{}", msg);
    }

    /// What the record keeps of a data-lost park: its message, '' when the
    /// torrent is not parked for lost data.
    pub fn data_lost_msg(&self) -> String {
        if !self.data_lost.load(Ordering::Relaxed) {
            return String::new();
        }
        let msg = self.error_msg.lock().map(|g| g.clone()).unwrap_or_default();
        if msg.is_empty() {
            "pieces held were found missing from the disk".to_string()
        } else {
            msg
        }
    }

    /// Files this torrent holds pieces of are absent (`absent`, the first at
    /// `first_absent`; `none_here` when no file at all is there). Is that
    /// its disk not being mounted, rather than the files being deleted?
    ///
    /// Decided by the filesystem when one was recorded at a good verdict:
    /// absent on another filesystem than that one is offline (the empty
    /// mount point belongs to the disk below it), absent on that very one is
    /// deleted. A FUSE pool (mergerfs) is always taken for offline, since a
    /// branch can be out while the mount stays up. With nothing recorded
    /// (a torrent not checked since this build, or Windows), the folders
    /// decide: no file of the torrent here, or a folder of it gone.
    fn absent_means_offline(
        &self,
        first_absent: &std::path::Path,
        none_here: bool,
        absent: &[(usize, PathBuf)],
    ) -> bool {
        if super::volume::is_pooled(first_absent) {
            return true;
        }
        let recorded = self.data_vol.load(Ordering::Relaxed);
        match (recorded, super::volume::volume_id(first_absent)) {
            (0, _) | (_, None) => {
                none_here
                    || absent
                        .iter()
                        .any(|(_, p)| p.parent().is_some_and(|d| !d.exists()))
            }
            (rec, Some(now)) => rec != now,
        }
    }

    /// Record the filesystem `path` is on as the one this torrent's data
    /// lives on (see `data_vol`).
    pub fn note_data_vol(&self, path: &std::path::Path) {
        if let Some(v) = super::volume::volume_id(path) {
            self.data_vol.store(v, Ordering::Relaxed);
        }
    }

    /// `note_data_vol` for the torrent's first file with a length, if it is
    /// there. Called at a good verdict (a recheck that found pieces, a
    /// finished download); touches the disk, so never on the async runtime.
    pub fn note_data_vol_of_files(&self) {
        let save = self.save_path.read().clone();
        if let Some(i) = self.meta.files.iter().position(|f| f.length > 0) {
            let path = self.meta.disk_path(&save, i);
            if path.exists() {
                self.note_data_vol(&path);
            }
        }
    }

    /// The files are not there as a whole (a disk not mounted, or a folder
    /// gone with it). Parked like a loss, and persisted like one, but no
    /// piece is retracted: the bitfield is what was verified, and the park
    /// says the disk is not there to check it against. `lift_absent_park`
    /// lifts it once the files are back in full. Logs nothing: callers say
    /// it once per torrent or once per disk.
    pub fn park_absent(&self, detail: &str) {
        let msg = format!("{ABSENT_PARK}{detail}");
        if let Ok(mut g) = self.error_msg.lock() {
            *g = msg;
        }
        self.data_lost.store(true, Ordering::Relaxed);
        self.serving_suspended.store(true, Ordering::Relaxed);
        self.set_files_absent(true);
        let cur = self.status.load(Ordering::Relaxed);
        if cur == TorrentStatus::Seeding as u8 || cur == TorrentStatus::Downloading as u8 {
            self.status
                .store(TorrentStatus::Error as u8, Ordering::Relaxed);
            self.note_status_changed();
        }
    }

    /// The torrent is removed: its park, if any, no longer counts in
    /// `ABSENT_PARKED`, so the pass does not keep running for it.
    pub fn forget_absent_park(&self) {
        self.set_files_absent(false);
    }

    /// Set `files_absent`, keeping `ABSENT_PARKED` right.
    fn set_files_absent(&self, on: bool) {
        if self.files_absent.swap(on, Ordering::Relaxed) != on {
            if on {
                ABSENT_PARKED.fetch_add(1, Ordering::Relaxed);
            } else {
                ABSENT_PARKED.fetch_sub(1, Ordering::Relaxed);
            }
        }
    }

    /// Look again at a torrent parked for absent files, and lift the park
    /// when the files back the state again. Returns whether it was lifted.
    ///
    /// The same judgement as the check before the first peer, so a lift
    /// decides exactly what a start with the disk mounted would have: files
    /// still offline keep the park; files deleted meanwhile become a loss of
    /// the pieces they held (parked for a recheck); files that back the
    /// state lift it, and the status goes back to what the bitfield says
    /// (Seeding when whole, Downloading otherwise) or stays Stopped. The
    /// caller puts a download back in its queue.
    ///
    /// Touches the disk (one `stat` per file): never on the async runtime.
    pub fn lift_absent_park(&self) -> bool {
        if !self.files_absent.load(Ordering::Relaxed) {
            return false;
        }
        let verdict = self.assess_files();
        match verdict {
            FilesVerdict::Offline(_) | FilesVerdict::Unreadable(_) => return false,
            FilesVerdict::Fine | FilesVerdict::Lost(..) => {}
        }
        // Back: the park goes, and what the disk says replaces it.
        if let Ok(mut g) = self.error_msg.lock() {
            g.clear();
        }
        self.data_lost.store(false, Ordering::Relaxed);
        self.serving_suspended.store(false, Ordering::Relaxed);
        self.set_files_absent(false);
        self.files_checked.store(2, Ordering::SeqCst);
        let whole = self.is_whole();
        let target = if whole {
            TorrentStatus::Seeding
        } else {
            TorrentStatus::Downloading
        };
        let restored = self
            .status
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |cur| {
                (cur == TorrentStatus::Error as u8).then_some(target as u8)
            })
            .is_ok();
        // Pieces deleted meanwhile: retracted now, which parks the torrent
        // for a recheck, as a start with the disk mounted would have.
        if !self.apply_files_verdict(verdict) {
            return false;
        }
        if restored {
            if whole {
                self.release_have_tx();
            }
            self.fold_seed_time(now_secs());
        }
        true
    }

    /// Whether nothing is known to be missing: no picker (added with
    /// `seed_mode`, or loaded complete), or a complete one.
    ///
    /// Not `seed_mode`: that is how the torrent was added, and it stays set
    /// when a recheck, or a piece given back, then finds pieces missing. Both
    /// make a picker to say so, so the picker is the fact.
    pub fn is_whole(&self) -> bool {
        self.picker
            .get()
            .is_none_or(|p| p.lock().unwrap_or_else(|e| e.into_inner()).is_complete())
    }

    /// Whether no wanted piece is missing: whole, or lacking only skipped files.
    pub fn lacks_nothing_wanted(&self) -> bool {
        self.picker
            .get()
            .is_none_or(|p| !p.lock().unwrap_or_else(|e| e.into_inner()).wants_any())
    }

    /// Every file of the torrent is on disk at its full length.
    pub fn files_in_place(&self) -> bool {
        let save = self.save_path.read().clone();
        self.meta.files.iter().enumerate().all(|(i, f)| {
            f.length == 0
                || std::fs::metadata(self.meta.disk_path(&save, i))
                    .is_ok_and(|m| m.len() >= f.length)
        })
    }

    /// Put back, at start, the park a previous run saved: the torrent is in
    /// error again with its message, and fetches nothing until a recheck.
    /// A stopped torrent stays stopped and keeps the park for its resume.
    ///
    /// A park for absent files is put back as it was, without touching the
    /// disk (a stale network mount would hang the start): the volume pass
    /// that runs before the first announce lifts it if the disk is back
    /// (`TorrentManager::check_volumes`).
    pub fn restore_data_lost(&self, msg: &str) {
        if msg.is_empty() {
            return;
        }
        if let Some(detail) = msg.strip_prefix(ABSENT_PARK) {
            self.park_absent(detail);
            return;
        }
        // A record that says every piece is held cannot be a parked loss: a
        // build without the park (a rollback) fetched the data back while
        // the column kept its old value. Parking it would stop a sound seed.
        let whole = self
            .picker
            .get()
            .is_none_or(|p| p.lock().unwrap().is_complete());
        if whole {
            return;
        }
        if let Ok(mut g) = self.error_msg.lock() {
            *g = msg.to_string();
        }
        self.data_lost.store(true, Ordering::Relaxed);
        let cur = self.status.load(Ordering::Relaxed);
        if cur == TorrentStatus::Seeding as u8 || cur == TorrentStatus::Downloading as u8 {
            self.status
                .store(TorrentStatus::Error as u8, Ordering::Relaxed);
            self.note_status_changed();
        }
    }

    /// From now on, never write into these files (paths below the save path,
    /// as `FileOp::path`): a piece whose range falls in one is accepted only if
    /// the disk already holds exactly those bytes, and then nothing is written
    /// there. A byte that differs refuses the piece and parks the torrent, the
    /// file untouched. Replaces the previous set.
    pub fn guard_files(&self, files: std::collections::HashSet<PathBuf>) {
        self.write_state.write().guard = (!files.is_empty()).then(|| Arc::new(files));
    }

    /// The per-file verdicts of `write_piece`, to share with its blocking task.
    /// Built on first use.
    pub fn write_verdicts(&self) -> Arc<parking_lot::Mutex<WriteVerdicts>> {
        if let Some(v) = &self.write_state.read().verdicts {
            return v.clone();
        }
        self.write_state
            .write()
            .verdicts
            .get_or_insert_with(Arc::default)
            .clone()
    }

    /// Forget what was found about the files: the next piece asks again. A
    /// recheck calls it, so a file linked or claimed since is seen. A write in
    /// flight keeps the table it holds; the next one starts a new one.
    pub fn forget_write_verdicts(&self) {
        self.write_state.write().verdicts = None;
    }

    /// The files `guard_files` set, cheap to clone. One shared empty set
    /// stands for "none", so the torrents without a guard allocate nothing.
    pub fn guarded(&self) -> Arc<std::collections::HashSet<PathBuf>> {
        static NONE: std::sync::LazyLock<Arc<std::collections::HashSet<PathBuf>>> =
            std::sync::LazyLock::new(Arc::default);
        self.write_state
            .read()
            .guard
            .clone()
            .unwrap_or_else(|| NONE.clone())
    }

    /// Stop guarding `rel`: the file under that name is the torrent's own
    /// now (see `FreeLinks`).
    pub fn unguard_file(&self, rel: &std::path::Path) {
        let mut w = self.write_state.write();
        if let Some(set) = w.guard.as_ref().filter(|set| set.contains(rel)) {
            let mut files = (**set).clone();
            files.remove(rel);
            w.guard = (!files.is_empty()).then(|| Arc::new(files));
        }
    }

    /// Record the free files the path-claim proof linked below `save_path`
    /// (see `FreeLinks`). Replaces what was recorded, in place, so a write in
    /// flight sees the new record; none recorded and no file allocates
    /// nothing.
    pub fn set_free_links(&self, save_path: PathBuf, files: std::collections::HashSet<PathBuf>) {
        let record = FreeLinks {
            at: save_path,
            linked: files,
            undone: Default::default(),
            settled: Default::default(),
            settlements: 0,
        };
        let mut w = self.write_state.write();
        match &w.free {
            Some(free) => *free.lock() = record,
            None if !record.linked.is_empty() => {
                w.free = Some(Arc::new(parking_lot::Mutex::new(record)))
            }
            None => {}
        }
    }

    /// The free links, to share with the blocking task of `write_piece`.
    /// `None`: there are none.
    pub fn free_links(&self) -> Option<Arc<parking_lot::Mutex<FreeLinks>>> {
        self.write_state.read().free.clone()
    }

    /// The files of this torrent (paths below the save path) that are not on
    /// disk at the place the torrent expects them, in torrent order. A file
    /// that sits elsewhere -- loose in the parent folder, say -- is not there.
    pub fn files_not_on_disk(&self) -> Vec<PathBuf> {
        let root = self.save_path.read().clone();
        (0..self.meta.files.len())
            .filter(|i| !self.meta.disk_path(&root, *i).exists())
            .map(|i| self.meta.disk_rel(i))
            .collect()
    }

    /// Said by a recheck that found nothing where it looked: shown like an
    /// error message, without parking the torrent, and forgotten once a piece
    /// lands.
    pub fn set_recheck_note(&self, msg: &str) {
        if let Ok(mut g) = self.error_msg.lock() {
            *g = msg.to_string();
        }
        self.recheck_note.store(true, Ordering::Relaxed);
    }

    /// A piece landed: a note from a recheck is stale. Only that note -- an
    /// error the torrent is parked in stays.
    pub fn clear_recheck_note(&self) {
        if self.recheck_note.swap(false, Ordering::Relaxed)
            && self.status.load(Ordering::Relaxed) != TorrentStatus::Error as u8
        {
            if let Ok(mut g) = self.error_msg.lock() {
                g.clear();
            }
        }
    }

    /// Forget a fault the operator has dealt with.
    ///
    /// Called when a recheck publishes its verdict: asking for one is
    /// somebody declaring the underlying problem fixed, and the verdict is
    /// the disk agreeing. Not when it starts: a check a stop called off
    /// leaves the fault, as it leaves the pieces. Nothing cleared `error_msg`
    /// before, so a torrent that erred, was repaired and came back kept its
    /// panic message on display for the rest of the process's life -- and the
    /// operator had no way to tell a torrent that is broken from one that was.
    ///
    /// The failure count goes with it: leaving it at the threshold would put
    /// the torrent back in error on its first unlucky write instead of its
    /// third.
    pub fn clear_error(&self) {
        if let Ok(mut g) = self.error_msg.lock() {
            g.clear();
        }
        self.disk_write_failures.store(0, Ordering::Relaxed);
        self.serving_suspended.store(false, Ordering::Relaxed);
        self.data_lost.store(false, Ordering::Relaxed);
        self.set_files_absent(false);
        self.recheck_note.store(false, Ordering::Relaxed);
    }

    pub fn have_bitfield(&self) -> Bytes {
        let n = self.meta.num_pieces() as usize;
        let byte_len = n.div_ceil(8);
        if self.status.load(Ordering::Relaxed) == TorrentStatus::Seeding as u8 {
            let mut buf = vec![0xFFu8; byte_len];
            let trailing = n % 8;
            if trailing > 0 {
                buf[byte_len - 1] = 0xFF << (8 - trailing);
            }
            Bytes::from(buf)
        } else if let Some(p) = self.picker.get() {
            // Advertise partial progress during leeching — otherwise peers never
            // request from us and our upload stays at 0 until we fully complete.
            Bytes::from(p.lock().unwrap().export_bitfield())
        } else {
            Bytes::from(vec![0u8; byte_len])
        }
    }
}

/// BEP 27: whether this torrent may look for peers anywhere but its trackers.
///
/// A private torrent must not be announced to the DHT, offered over PEX, or
/// broadcast on the local network. The rule is one line, and it was written
/// twice in two distant files -- the DHT registration and the peer session --
/// which is one copy too many for something a private tracker will ban an
/// account over. Both call this.
impl TorrentMeta {
    pub fn allows_peer_discovery(&self) -> bool {
        !self.private
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A torrent with no peer must cost one lock and a null pointer, nothing
    /// on the heap: most torrents of a large catalogue have none.
    #[cfg(target_pointer_width = "64")]
    #[test]
    fn an_empty_peer_registry_is_two_words() {
        assert_eq!(std::mem::size_of::<PeerRegistry>(), 16);
        assert!(PeerRegistry::default().0.read().is_none());
    }

    /// The write-path state costs nothing until something is written, and
    /// is dropped again once the torrent seeds.
    #[test]
    fn write_state_is_built_on_first_write_and_dropped_on_seeding() {
        let (st, _, _) = state_for("writestate", 2);
        assert!(
            st.write_state.read().guard.is_none(),
            "a guard was allocated"
        );
        assert!(
            st.write_state.read().verdicts.is_none(),
            "verdicts were allocated"
        );
        assert!(st.guarded().is_empty());

        st.write_verdicts()
            .lock()
            .files
            .insert(PathBuf::from("a"), true);
        assert_eq!(st.write_verdicts().lock().files.len(), 1, "not kept");
        st.release_piece_hashes();
        assert!(st.write_state.read().verdicts.is_none(), "kept by a seed");

        st.guard_files(std::iter::once(PathBuf::from("a")).collect());
        assert!(st.guarded().contains(&PathBuf::from("a")));
        st.guard_files(Default::default());
        assert!(
            st.write_state.read().guard.is_none(),
            "an empty guard allocated"
        );
    }

    /// The tracker list is kept once, as the live list, not twice.
    #[test]
    fn the_tracker_list_is_kept_once() {
        let (st, _, _) = state_for("trackersonce", 1);
        assert!(st.meta.trackers.is_empty(), "the .torrent's copy was kept");
        assert_eq!(
            *st.live_trackers.read(),
            vec![vec!["http://tracker/annc".to_string()]]
        );
    }

    /// Parsed metainfo hands its tiers over; nothing else can read them
    /// from outside the crate.
    #[test]
    fn parsed_metainfo_hands_its_tiers_over() {
        let tiers = vec![vec!["http://a.example/announce".to_string()]];
        let m = TorrentMeta::default().with_trackers(tiers.clone());
        let mut n = m.clone();
        assert_eq!(n.take_trackers(), tiers);
        assert!(n.trackers.is_empty(), "taken, not copied");
        assert_eq!(m.into_trackers(), tiers);
    }

    /// Free links are allocated only for a torrent the proof linked a file
    /// for, and survive seeding and a recheck once they are.
    #[test]
    fn free_links_are_built_only_for_a_linked_file() {
        let (st, _, _) = state_for("freelinks", 2);
        st.set_free_links(PathBuf::from("/save"), Default::default());
        assert!(st.free_links().is_none(), "no file linked, yet allocated");

        let rel = PathBuf::from("a");
        st.set_free_links(
            PathBuf::from("/save"),
            std::iter::once(rel.clone()).collect(),
        );
        let held = st.free_links().expect("a linked file not recorded");
        held.lock().undone.insert(rel.clone());
        st.release_piece_hashes();
        st.forget_write_verdicts();
        assert!(
            st.free_links().unwrap().lock().undone.contains(&rel),
            "forgotten by a seed or a recheck"
        );

        // Replaced in place: a write holding the old handle sees it.
        st.set_free_links(PathBuf::from("/save"), Default::default());
        assert!(held.lock().linked.is_empty() && held.lock().undone.is_empty());
    }

    /// One of each per torrent, 300,000 times over: a field that makes them
    /// bigger must be a decision, not an accident. The bounds are the sizes
    /// measured on x86_64 when this was written (a `PathBuf` is 8 bytes
    /// larger on Windows); raise one on purpose.
    #[cfg(target_pointer_width = "64")]
    #[test]
    fn per_torrent_types_do_not_grow() {
        use std::mem::size_of;
        let state = size_of::<TorrentState>();
        // Raised on purpose: the swarm-measured flag (`scrape_known`) tells a
        // never-measured swarm apart from a measured zero, so a rule cannot act
        // on a count no tracker has answered for.
        //
        // Raised again by 8: a torrent holds a pointer to what its manager
        // shares with it (`ManagerLink`: the hot set `update_rates` walks, the
        // tracker generation), so that a peer registering or a tracker list
        // written can say so without a handle on the manager. One pointer,
        // not an `OnceLock<Arc<_>>` (16): 8 MB at a million torrents.
        //
        // Raised by 16: the torrent's own peer id tail (`own_peer_tail`, 12
        // bytes and its `Once`), so each torrent presents its own id. The
        // eight bytes of fingerprint are the engine's, not stored again.
        //
        // Raised by 16: which pieces were checked (`proofs`), a lock and one
        // pointer, null until a piece is. 16 MB at a million torrents.
        let bound = if cfg!(windows) { 1016 } else { 1008 };
        assert!(state <= bound, "TorrentState grew to {state} bytes");
        let meta = size_of::<TorrentMeta>();
        assert!(meta <= 160, "TorrentMeta grew to {meta} bytes");
        assert_eq!(
            size_of::<RwLock<WriteState>>(),
            32,
            "the write path's state is one lock and three pointers"
        );
    }

    #[test]
    fn interned_hosts_are_shared() {
        let a = intern_host("tracker.example");
        let b = intern_host(&String::from("tracker.example"));
        assert!(Arc::ptr_eq(&a, &b), "two copies of one host");
        assert_eq!(&*a, "tracker.example");
    }

    fn peer(addr: std::net::SocketAddr) -> Arc<PeerStats> {
        Arc::new(PeerStats::new(addr, [0; 20], String::new(), false, false))
    }

    fn torrent_bytes(n: usize) -> (Vec<u8>, Vec<[u8; 20]>) {
        let mut hashes = Vec::new();
        let mut pieces = Vec::new();
        for i in 0..n {
            let h = [(i + 1) as u8; 20];
            hashes.push(h);
            pieces.extend_from_slice(&h);
        }
        let mut b = Vec::new();
        b.extend_from_slice(b"d8:announce19:http://tracker/annc");
        b.extend_from_slice(b"4:infod");
        b.extend_from_slice(format!("6:lengthi{}e", n * 16384).as_bytes());
        b.extend_from_slice(b"4:name8:some.bin");
        b.extend_from_slice(b"12:piece lengthi16384e");
        b.extend_from_slice(format!("6:pieces{}:", pieces.len()).as_bytes());
        b.extend_from_slice(&pieces);
        b.extend_from_slice(b"ee");
        (b, hashes)
    }

    fn state_for(tag: &str, n: usize) -> (TorrentState, Vec<[u8; 20]>, String) {
        let (bytes, hashes) = torrent_bytes(n);
        // No file is written any more: the metainfo reaches the torrent the
        // way it does in production, from the store. The path is still handed
        // back so the callers' cleanup stays harmless.
        let mut p = std::env::temp_dir();
        p.push(format!(
            "typhon-state-{}-{}.torrent",
            std::process::id(),
            tag
        ));
        let path = p.to_string_lossy().into_owned();
        let meta = crate::torrent::metainfo::parse_torrent_bytes(&bytes).unwrap();
        let st = TorrentState::new(meta, std::path::PathBuf::from("/tmp"), true);
        let blob = bytes.clone();
        let _ = st
            .blob_source
            .set(Arc::new(move |_: &str| Some(blob.clone())));
        (st, hashes, path)
    }

    /// A torrent wired to a store whose blob the test can swap or remove.
    ///
    /// This is how a metainfo goes missing now: not by deleting a file, but by
    /// the store no longer answering for that hash.
    // A one-off shape; naming it would add an alias that nothing else uses.
    #[allow(clippy::type_complexity)]
    fn state_with_store(n: usize) -> (TorrentState, Vec<[u8; 20]>, Arc<Mutex<Option<Vec<u8>>>>) {
        let (bytes, hashes) = torrent_bytes(n);
        let meta = crate::torrent::metainfo::parse_torrent_bytes(&bytes).unwrap();
        let st = TorrentState::new(meta, std::path::PathBuf::from("/tmp"), true);
        let slot = Arc::new(Mutex::new(Some(bytes)));
        let handle = slot.clone();
        let _ = st.blob_source.set(Arc::new(move |_: &str| {
            handle.lock().unwrap_or_else(|e| e.into_inner()).clone()
        }));
        (st, hashes, slot)
    }

    /// A torrent dropped while its check's piece map is held takes the map
    /// with it: filed by address, the map was otherwise found by the next
    /// torrent allocated at that address (seen on Windows CI as
    /// `rechecked_bytes_follow_the_pieces_read` reporting a check it never had).
    #[test]
    fn a_dropped_torrent_leaves_no_check_map_behind() {
        let st = Box::new(state_for("seenleak", 2).0);
        st.begin_recheck_progress();
        let key = st.seen_key();
        assert!(RECHECK_SEEN.lock().contains_key(&key));
        drop(st);
        assert!(!RECHECK_SEEN.lock().contains_key(&key));
    }

    /// A torrent whose metainfo the store does not have cannot verify, and says
    /// so by returning None.
    ///
    /// This is the whole point of dropping the file fallback: `None` is what
    /// makes `write_piece` refuse the piece. If this ever returned a hash from
    /// somewhere else, a torrent could accept data nothing had checked.
    #[test]
    fn piece_hash_without_a_store_blob_refuses_to_verify() {
        let (bytes, _) = torrent_bytes(4);
        let meta = crate::torrent::metainfo::parse_torrent_bytes(&bytes).unwrap();
        let st = TorrentState::new(meta, std::path::PathBuf::from("/tmp"), true);
        // Wired, but the store holds nothing for this hash.
        let _ = st.blob_source.set(Arc::new(|_: &str| None));
        assert_eq!(st.piece_hash(0), None, "verified a piece with no metainfo");

        // And with no source wired at all (a torrent built outside a manager).
        let meta2 = crate::torrent::metainfo::parse_torrent_bytes(&bytes).unwrap();
        let bare = TorrentState::new(meta2, std::path::PathBuf::from("/tmp"), true);
        assert_eq!(
            bare.piece_hash(0),
            None,
            "verified a piece with no blob source"
        );
    }

    /// ⭐ A v2 torrent whose piece layers are missing refuses every piece, and
    /// finds that out once: its metainfo is not read again for each of them. A
    /// metainfo the store did not have yet is still asked for again.
    #[test]
    fn a_v2_table_that_cannot_be_built_is_looked_for_once() {
        let mut bytes =
            b"d4:infod9:file treed5:a.bind0:d6:lengthi163840e11:pieces root32:".to_vec();
        bytes.extend_from_slice(&[7u8; 32]);
        bytes.extend_from_slice(b"eee12:meta versioni2e4:name5:a.bin12:piece lengthi16384eee");
        let meta = crate::torrent::metainfo::parse_torrent_bytes(&bytes).expect("a held v2 loads");
        assert!(meta.v2);
        assert_eq!(meta.num_pieces, 10);
        let st = TorrentState::new(meta, std::path::PathBuf::from("/tmp"), true);
        let store: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));
        let reads = Arc::new(AtomicUsize::new(0));
        let (from, count) = (store.clone(), reads.clone());
        let _ = st.blob_source.set(Arc::new(move |_: &str| {
            count.fetch_add(1, Ordering::SeqCst);
            from.lock().unwrap_or_else(|e| e.into_inner()).clone()
        }));

        assert!(st.piece_check(0).is_none(), "no metainfo");
        assert!(st.piece_check(1).is_none(), "no metainfo");
        assert_eq!(reads.swap(0, Ordering::SeqCst), 2, "asked for again");

        *store.lock().unwrap() = Some(bytes);
        for piece in 0..10 {
            assert!(st.piece_check(piece).is_none(), "piece {piece} was checked");
            assert_ne!(st.verify_piece(piece, &[0u8; 16384]), Some(true));
        }
        assert_eq!(reads.load(Ordering::SeqCst), 1, "read once for all pieces");
        // Released with the other tables, and looked for again after that.
        st.release_piece_hashes();
        assert!(st.piece_check(0).is_none());
        assert_eq!(reads.load(Ordering::SeqCst), 2);
    }

    /// A seeder holds no hashes until something asks to verify, and then it
    /// gets the right ones.
    #[test]
    fn piece_hash_loads_on_demand_and_matches() {
        let (st, hashes, path) = state_for("ondemand", 4);
        assert!(
            st.piece_hashes.lock().unwrap().is_none(),
            "hashes were loaded eagerly"
        );
        assert_eq!(st.piece_hash(0), Some(hashes[0]));
        assert_eq!(st.piece_hash(3), Some(hashes[3]));
        assert!(
            st.piece_hashes.lock().unwrap().is_some(),
            "table was not cached"
        );
        assert_eq!(st.piece_hash(4), None, "out-of-range piece returned a hash");
        std::fs::remove_file(&path).ok();
    }

    /// A seeder must never allocate the have-broadcast ring.
    ///
    /// This is the whole point: 81,005 production torrents were holding an
    /// 8.4 KiB channel nothing would ever send to. `subscribe_have` in
    /// particular must not create one, or the first peer to attach would
    /// resurrect it for every torrent.
    #[test]
    fn seeding_torrent_never_allocates_the_have_ring() {
        let (st, _, path) = state_for("havetx-seed", 3);
        assert!(
            st.have_tx.read().is_none(),
            "ring allocated at construction"
        );
        assert!(st.subscribe_have().is_none(), "subscribe created a ring");
        assert!(st.have_tx.read().is_none(), "subscribe left a ring behind");
        std::fs::remove_file(&path).ok();
    }

    /// A downloader gets one on demand, and subscribers then see it.
    #[test]
    fn downloader_gets_a_ring_on_demand_and_peers_can_subscribe() {
        let (st, _, path) = state_for("havetx-dl", 3);
        let tx = st.have_sender();
        assert!(st.have_tx.read().is_some(), "sender did not cache the ring");
        let mut rx = st.subscribe_have().expect("subscribe found no ring");
        tx.send(7).expect("send failed with a live subscriber");
        assert_eq!(rx.try_recv().ok(), Some(7), "subscriber missed the piece");

        // Asking twice hands back the same channel, not a second one.
        let tx2 = st.have_sender();
        assert!(tx.same_channel(&tx2), "have_sender built a second ring");
        std::fs::remove_file(&path).ok();
    }

    /// Releasing frees it, and a later download rebuilds one.
    #[test]
    fn release_have_tx_frees_and_a_later_download_rebuilds() {
        let (st, _, path) = state_for("havetx-rel", 3);
        let _ = st.have_sender();
        st.release_have_tx();
        assert!(st.have_tx.read().is_none(), "release kept the ring");
        assert!(
            st.subscribe_have().is_none(),
            "release left a subscribable ring"
        );
        st.release_have_tx(); // idempotent
        let _ = st.have_sender();
        assert!(
            st.have_tx.read().is_some(),
            "could not rebuild after release"
        );
        std::fs::remove_file(&path).ok();
    }

    /// Releasing gives the memory back and is idempotent.
    #[test]
    fn release_drops_the_table_and_can_be_repeated() {
        let (st, hashes, path) = state_for("release", 4);
        assert_eq!(st.piece_hash(1), Some(hashes[1]));
        assert!(st.piece_hashes.lock().unwrap().is_some());

        st.release_piece_hashes();
        assert!(
            st.piece_hashes.lock().unwrap().is_none(),
            "release kept the table"
        );
        st.release_piece_hashes(); // no-op, must not panic
        assert!(st.piece_hashes.lock().unwrap().is_none());

        // Still correct afterwards: a later recheck reloads from the store.
        assert_eq!(
            st.piece_hash(1),
            Some(hashes[1]),
            "reload after release failed"
        );
        std::fs::remove_file(&path).ok();
    }

    /// The release really frees the table rather than hiding it: with the blob
    /// gone afterwards there is nothing left to serve, and the engine says so
    /// instead of quietly answering from a stale copy.
    #[test]
    fn release_is_not_a_cache_that_survives_the_store() {
        let (st, hashes, blob) = state_with_store(3);
        assert_eq!(st.piece_hash(0), Some(hashes[0]));
        st.release_piece_hashes();
        *blob.lock().unwrap() = None;
        assert_eq!(
            st.piece_hash(0),
            None,
            "answered from a table it claimed to release"
        );
    }

    /// A verification already in flight keeps the table it started with, so
    /// releasing concurrently cannot make it read freed memory or fail.
    #[test]
    fn release_during_a_verification_does_not_disturb_it() {
        let (st, hashes, path) = state_for("concurrent", 6);
        assert_eq!(st.piece_hash(0), Some(hashes[0]));
        let in_flight = st.piece_hashes.lock().unwrap().clone().unwrap();
        st.release_piece_hashes();
        // The Arc held by the "verifier" is still whole and still correct.
        assert_eq!(in_flight.len(), 6);
        assert_eq!(in_flight[5], hashes[5]);
        std::fs::remove_file(&path).ok();
    }

    /// ⚠️ The one that matters: a torrent the store no longer answers for must
    /// report "I cannot verify", never a hash. Both call sites turn None into a
    /// refusal, so returning Some(anything) here would silently bless unchecked
    /// data -- and the opposite failure, refusing every piece forever, is what
    /// cost 19 475 wasted piece requests in production on 2026-09-13.
    #[test]
    fn piece_hash_is_none_when_the_store_loses_the_blob() {
        let (st, _, blob) = state_with_store(3);
        *blob.lock().unwrap() = None;
        assert_eq!(
            st.piece_hash(0),
            None,
            "verification passed without a hash table"
        );
    }

    /// A metainfo that no longer agrees with the metadata is refused whole,
    /// rather than verifying some pieces against the wrong offsets.
    #[test]
    fn piece_hash_refuses_a_table_of_the_wrong_length() {
        let (st, _, blob) = state_with_store(5);
        let (other, _) = torrent_bytes(2);
        *blob.lock().unwrap() = Some(other);
        assert_eq!(
            st.piece_hash(0),
            None,
            "accepted a table of the wrong length"
        );
    }

    /// The registry behaves like the map it replaced, and frees itself with
    /// its last peer.
    #[test]
    fn peer_registry_stores_removes_and_frees() {
        let peers = PeerRegistry::default();
        let a: std::net::SocketAddr = "10.0.0.1:6881".parse().unwrap();
        let b: std::net::SocketAddr = "10.0.0.2:6881".parse().unwrap();
        assert!(
            peers.insert(a, peer(a)).is_none(),
            "first insert was not new"
        );
        assert!(peers.insert(b, peer(b)).is_none());
        assert!(
            peers.insert(a, peer(a)).is_some(),
            "duplicate insert must report the old entry"
        );
        assert_eq!(peers.len(), 2, "duplicate must not grow the map");
        assert!(peers.contains_key(&a));
        assert_eq!(peers.get(&b).map(|p| p.addr), Some(b));
        assert_eq!(peers.snapshot().len(), 2);
        assert!(peers.remove(&a).is_some());
        assert!(!peers.contains_key(&a));
        assert_eq!(peers.len(), 1);
        assert!(peers.remove(&a).is_none(), "removed twice");
        assert!(peers.remove(&b).is_some());
        assert!(peers.is_empty());
        assert!(peers.0.read().is_none(), "the last peer must free the map");
    }

    /// A torrent whose pieces are all held, saved under `save`.
    fn seeded_under(save: std::path::PathBuf) -> TorrentState {
        let (bytes, _) = torrent_bytes(4);
        let meta = crate::torrent::metainfo::parse_torrent_bytes(&bytes).unwrap();
        let st = TorrentState::new(meta, save, true);
        let n = st.meta.num_pieces();
        let mut p = PiecePicker::new(n);
        p.import_bitfield(&crate::torrent::full_bitfield(n));
        let _ = st.picker.set(Arc::new(Mutex::new(p)));
        st
    }

    fn scratch(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("typhon-verify-{}-{}", std::process::id(), tag));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// The wall clock is set forward by a month (no battery behind it, then
    /// NTP): the month was not seeded, and is not credited.
    #[test]
    fn a_clock_set_forward_is_not_seeding_time() {
        let st = seeded_under(scratch("seed-clock"));
        st.status
            .store(TorrentStatus::Seeding as u8, Ordering::Relaxed);
        st.is_paused.store(false, Ordering::Relaxed);
        let now = now_secs();
        let later = now + 30 * 86_400;
        st.fold_seed_time(now);
        assert!(st.seed_time_now(later) < 60, "the interval still open");
        st.fold_seed_time(later);
        assert!(
            st.seed_secs.load(Ordering::Relaxed) < 60,
            "the interval closed: {} s",
            st.seed_secs.load(Ordering::Relaxed)
        );
    }

    /// The clock intervals are measured on: real time, whatever the wall clock
    /// is set to, forward, back, and forward again.
    #[test]
    fn the_steady_clock_never_runs_ahead_of_real_time() {
        let lead = AtomicI64::new(i64::MAX);
        let at = |wall, ran| steady_secs(&lead, wall, ran);
        const DAY: i64 = 86_400_000;
        assert_eq!(at(1_000_000, 0), 1_000);
        assert_eq!(at(1_010_000, 10_000), 1_010, "ten seconds");
        assert_eq!(at(1_020_000 + 30 * DAY, 20_000), 1_020, "set forward");
        assert_eq!(at(1_030_000, 30_000), 1_030, "and corrected");
        assert_eq!(at(1_040_000 - DAY, 40_000), 1_040 - 86_400, "set back");
        assert_eq!(at(1_050_000, 50_000), 1_050 - 86_400, "and forward");
    }

    /// Time that did pass is credited in full.
    #[test]
    fn seeding_time_that_passed_is_credited() {
        let st = seeded_under(scratch("seed-clock-real"));
        st.status
            .store(TorrentStatus::Seeding as u8, Ordering::Relaxed);
        st.is_paused.store(false, Ordering::Relaxed);
        st.fold_seed_time(1_000);
        st.fold_seed_time(1_300);
        assert_eq!(st.seed_secs.load(Ordering::Relaxed), 300);
        assert_eq!(st.seed_time_now(1_400), 400);
    }

    /// A file on disk that is shorter than the saved state claims still takes
    /// the pieces it cannot hold with it, and the torrent is parked for them.
    #[test]
    fn verify_files_retracts_the_pieces_of_a_file_that_is_too_short() {
        let dir = scratch("short");
        std::fs::write(dir.join("some.bin"), vec![0u8; 100]).unwrap();
        let st = seeded_under(dir.clone());
        st.check_files_back_the_state();
        let held = st.picker.get().unwrap().lock().unwrap().num_have();
        assert_eq!(held, 0, "a short file kept the pieces it cannot hold");
        assert_eq!(
            st.status.load(Ordering::Relaxed),
            TorrentStatus::Error as u8
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Every file absent under a folder that is there is what an unmounted
    /// disk looks like (an empty mount point). It is not a loss of pieces: the
    /// torrent is parked, nothing is retracted, so the saved bitfield is
    /// intact for the next start with the disk back.
    #[test]
    fn verify_files_parks_without_retracting_when_no_file_is_there() {
        let dir = scratch("unmounted");
        let st = seeded_under(dir.clone());
        st.check_files_back_the_state();
        let p = st.picker.get().unwrap().lock().unwrap();
        assert_eq!(p.num_have(), 4, "an unmounted disk retracted pieces");
        drop(p);
        assert_eq!(
            st.status.load(Ordering::Relaxed),
            TorrentStatus::Error as u8,
            "not parked"
        );
        assert!(
            st.data_lost_msg().starts_with(ABSENT_PARK),
            "not recorded as absent, so a restart would not re-read the files: {}",
            st.data_lost_msg()
        );
        assert!(st.serving_suspended.load(Ordering::Relaxed));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A restart puts the park for absent files back without touching the
    /// disk; once the files are back in full, lifting it brings the torrent
    /// back as it was, pieces and all.
    #[test]
    fn an_absent_park_lifts_once_the_files_are_back() {
        let dir = scratch("back-after-restart");
        let st = seeded_under(dir.clone());
        st.check_files_back_the_state();
        let saved = st.data_lost_msg();
        assert!(saved.starts_with(ABSENT_PARK), "{saved}");

        std::fs::write(dir.join("some.bin"), vec![0u8; 4 * 16384]).unwrap();
        let again = seeded_under(dir.clone());
        again
            .status
            .store(TorrentStatus::Seeding as u8, Ordering::Relaxed);
        again.restore_data_lost(&saved);
        assert_eq!(
            again.status.load(Ordering::Relaxed),
            TorrentStatus::Error as u8,
            "restored without the volume pass deciding"
        );
        assert!(again.files_absent.load(Ordering::Relaxed));
        assert!(again.lift_absent_park(), "not lifted with the files back");
        assert_eq!(
            again.status.load(Ordering::Relaxed),
            TorrentStatus::Seeding as u8,
            "the park outlived the disk coming back"
        );
        assert!(again.data_lost_msg().is_empty());
        assert!(!again.serving_suspended.load(Ordering::Relaxed));
        assert_eq!(again.picker.get().unwrap().lock().unwrap().num_have(), 4);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// An unfinished download comes back too: its file only has to hold the
    /// pieces it claims, not the whole torrent.
    #[test]
    fn a_lift_takes_back_an_unfinished_download_whose_file_holds_its_pieces() {
        let dir = scratch("lift-partial");
        let (bytes, _) = torrent_bytes(4);
        let meta = crate::torrent::metainfo::parse_torrent_bytes(&bytes).unwrap();
        // Not seed mode, and no picker allocated: the one below is it.
        let st = TorrentState::new_with_times(meta, dir.clone(), false, None, None, false);
        let mut p = PiecePicker::new(4);
        p.import_bitfield(&crate::torrent::full_bitfield(4));
        let _ = st.picker.set(Arc::new(Mutex::new(p)));
        {
            let mut p = st.picker.get().unwrap().lock().unwrap();
            p.clear_have(2);
            p.clear_have(3);
        }
        st.status
            .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
        st.park_absent("test");
        std::fs::write(dir.join("some.bin"), vec![0u8; 2 * 16384]).unwrap();
        assert!(st.lift_absent_park());
        assert_eq!(
            st.status.load(Ordering::Relaxed),
            TorrentStatus::Downloading as u8
        );
        assert_eq!(st.picker.get().unwrap().lock().unwrap().num_have(), 2);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Files deleted while their disk was out are a loss once it is back:
    /// the pieces go, and the torrent waits for a recheck.
    #[cfg(unix)]
    #[test]
    fn a_lift_on_files_deleted_meanwhile_retracts_their_pieces() {
        let dir = scratch("lift-deleted");
        let st = seeded_under(dir.clone());
        st.data_vol.store(
            super::super::volume::volume_id(&dir).unwrap(),
            Ordering::Relaxed,
        );
        st.park_absent("test");
        assert!(!st.lift_absent_park());
        assert_eq!(st.picker.get().unwrap().lock().unwrap().num_have(), 0);
        assert!(!st.files_absent.load(Ordering::Relaxed));
        assert!(st.data_lost.load(Ordering::Relaxed));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A stopped torrent whose park is lifted stays stopped.
    #[test]
    fn a_lifted_park_leaves_a_stopped_torrent_stopped() {
        let dir = scratch("lift-stopped");
        let st = seeded_under(dir.clone());
        st.status
            .store(TorrentStatus::Stopped as u8, Ordering::Relaxed);
        st.park_absent("test");
        std::fs::write(dir.join("some.bin"), vec![0u8; 4 * 16384]).unwrap();
        assert!(st.lift_absent_park());
        assert_eq!(
            st.status.load(Ordering::Relaxed),
            TorrentStatus::Stopped as u8
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A good verdict records the filesystem the files are on.
    #[cfg(unix)]
    #[test]
    fn a_whole_torrent_records_its_filesystem() {
        let dir = scratch("records-vol");
        std::fs::write(dir.join("some.bin"), vec![0u8; 4 * 16384]).unwrap();
        let st = seeded_under(dir.clone());
        st.check_files_back_the_state();
        assert_eq!(
            st.data_vol.load(Ordering::Relaxed),
            super::super::volume::volume_id(&dir).unwrap()
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Files absent on the very filesystem recorded at the last good verdict
    /// were deleted, even when none is left: their pieces are retracted.
    #[cfg(unix)]
    #[test]
    fn files_absent_on_their_recorded_filesystem_are_deleted() {
        let dir = scratch("deleted-same-vol");
        let st = seeded_under(dir.clone());
        st.data_vol.store(
            super::super::volume::volume_id(&dir).unwrap(),
            Ordering::Relaxed,
        );
        st.check_files_back_the_state();
        assert_eq!(st.picker.get().unwrap().lock().unwrap().num_have(), 0);
        assert!(!st.files_absent.load(Ordering::Relaxed));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Files absent where the folder now belongs to another filesystem than
    /// the recorded one: the disk is not mounted, even with a folder that is
    /// there and another file of the torrent present.
    #[cfg(unix)]
    #[test]
    fn files_absent_on_another_filesystem_are_offline() {
        let dir = scratch("offline-other-vol");
        std::fs::create_dir_all(dir.join("pack/sub")).unwrap();
        std::fs::write(dir.join("pack/b.bin"), vec![0u8; 32768]).unwrap();
        let st = seeded_pack_under(dir.clone());
        let here = super::super::volume::volume_id(&dir).unwrap();
        st.data_vol.store(here.wrapping_add(1), Ordering::Relaxed);
        st.check_files_back_the_state();
        assert_eq!(st.picker.get().unwrap().lock().unwrap().num_have(), 4);
        assert!(st.files_absent.load(Ordering::Relaxed));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A save path that is not there parks as absent, so the park lifts by
    /// itself once the disk is mounted.
    #[test]
    fn a_missing_save_path_parks_as_absent() {
        let dir = scratch("no-save-path");
        let st = seeded_under(dir.join("not-mounted"));
        st.check_files_back_the_state();
        assert!(st.files_absent.load(Ordering::Relaxed));
        assert!(st.data_lost_msg().starts_with(ABSENT_PARK));
        assert_eq!(st.picker.get().unwrap().lock().unwrap().num_have(), 4);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// An absent park whose files are still missing at the next start stays
    /// a park, and keeps the pieces it was saved with.
    #[test]
    fn an_absent_park_holds_at_restart_while_the_files_are_still_gone() {
        let dir = scratch("still-gone");
        let st = seeded_under(dir.clone());
        st.check_files_back_the_state();
        let saved = st.data_lost_msg();

        let again = seeded_under(dir.clone());
        again
            .status
            .store(TorrentStatus::Seeding as u8, Ordering::Relaxed);
        again.restore_data_lost(&saved);
        assert_eq!(
            again.status.load(Ordering::Relaxed),
            TorrentStatus::Error as u8,
            "not parked while its files are gone"
        );
        assert_eq!(
            again.picker.get().unwrap().lock().unwrap().num_have(),
            4,
            "the pieces were retracted"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A multi-file torrent named `pack`: `sub/a.bin` (pieces 0-1) then
    /// `b.bin` (pieces 2-3), every piece held, saved under `save`.
    fn seeded_pack_under(save: std::path::PathBuf) -> TorrentState {
        let mut b = Vec::new();
        b.extend_from_slice(b"d8:announce19:http://tracker/annc4:infod5:filesl");
        b.extend_from_slice(
            b"d6:lengthi32768e4:pathl3:sub5:a.bineed6:lengthi32768e4:pathl5:b.bineee",
        );
        b.extend_from_slice(b"4:name4:pack12:piece lengthi16384e6:pieces80:");
        b.extend_from_slice(&[7u8; 80]);
        b.extend_from_slice(b"ee");
        let meta = crate::torrent::metainfo::parse_torrent_bytes(&b).unwrap();
        let st = TorrentState::new(meta, save, true);
        let n = st.meta.num_pieces();
        let mut p = PiecePicker::new(n);
        p.import_bitfield(&crate::torrent::full_bitfield(n));
        let _ = st.picker.set(Arc::new(Mutex::new(p)));
        st
    }

    /// A file gone from a folder that is still there was deleted, not
    /// unmounted: its pieces are retracted, the other file's are kept.
    #[test]
    fn verify_files_retracts_a_file_gone_from_a_folder_that_is_there() {
        let dir = scratch("gone-from-folder");
        std::fs::create_dir_all(dir.join("pack/sub")).unwrap();
        std::fs::write(dir.join("pack/b.bin"), vec![0u8; 32768]).unwrap();
        let st = seeded_pack_under(dir.clone());
        st.check_files_back_the_state();
        let p = st.picker.get().unwrap().lock().unwrap();
        assert_eq!(p.num_have(), 2, "only the deleted file's pieces go");
        assert!(!p.has_piece(0) && !p.has_piece(1));
        drop(p);
        assert!(
            !st.data_lost_msg().starts_with(ABSENT_PARK),
            "a deleted file was taken for an unmounted disk"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A folder the torrent needs that is gone (a volume mounted below it)
    /// parks the torrent as absent even when another of its files is there.
    #[test]
    fn verify_files_parks_when_a_folder_of_the_torrent_is_gone() {
        let dir = scratch("folder-gone");
        std::fs::create_dir_all(dir.join("pack")).unwrap();
        std::fs::write(dir.join("pack/b.bin"), vec![0u8; 32768]).unwrap();
        let st = seeded_pack_under(dir.clone());
        st.check_files_back_the_state();
        assert_eq!(
            st.picker.get().unwrap().lock().unwrap().num_have(),
            4,
            "a missing folder retracted pieces"
        );
        assert!(st.data_lost_msg().starts_with(ABSENT_PARK));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// `seeded_pack_under` as a download that holds only `b.bin` (pieces
    /// 2-3), with `b.bin` written in full and `sub/` not created yet.
    fn partial_pack_without_its_second_folder(tag: &str) -> (std::path::PathBuf, TorrentState) {
        let dir = scratch(tag);
        std::fs::create_dir_all(dir.join("pack")).unwrap();
        std::fs::write(dir.join("pack/b.bin"), vec![0u8; 32768]).unwrap();
        let st = seeded_pack_under(dir.clone());
        {
            let mut p = st.picker.get().unwrap().lock().unwrap();
            p.clear_have(0);
            p.clear_have(1);
        }
        st.status
            .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
        (dir, st)
    }

    /// A download whose next folder is not created yet is a download in
    /// progress, not an unmounted disk: the missing file holds no piece.
    #[test]
    fn a_partial_download_whose_next_folder_is_not_there_yet_is_not_parked() {
        let (dir, st) = partial_pack_without_its_second_folder("partial-no-folder");
        st.check_files_back_the_state();
        assert!(
            !st.files_absent.load(Ordering::Relaxed),
            "parked as not mounted: {}",
            st.data_lost_msg()
        );
        assert_eq!(
            st.status.load(Ordering::Relaxed),
            TorrentStatus::Downloading as u8
        );
        assert_eq!(st.picker.get().unwrap().lock().unwrap().num_have(), 2);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// On a pool (mergerfs, Unraid user shares) a missing file the torrent
    /// holds no piece of does not park it either.
    #[test]
    fn on_a_pool_a_missing_file_with_no_piece_held_does_not_park() {
        let (dir, st) = partial_pack_without_its_second_folder("pooled-unheld");
        super::super::volume::POOLED_FOR_TEST.with(|c| c.set(true));
        st.check_files_back_the_state();
        super::super::volume::POOLED_FOR_TEST.with(|c| c.set(false));
        assert!(
            !st.files_absent.load(Ordering::Relaxed),
            "parked as not mounted: {}",
            st.data_lost_msg()
        );
        assert_eq!(
            st.status.load(Ordering::Relaxed),
            TorrentStatus::Downloading as u8
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// On a pool a missing file the torrent holds pieces of still parks it
    /// as not mounted, pieces kept.
    #[test]
    fn on_a_pool_a_missing_file_with_pieces_held_still_parks() {
        let dir = scratch("pooled-held");
        std::fs::create_dir_all(dir.join("pack/sub")).unwrap();
        std::fs::write(dir.join("pack/b.bin"), vec![0u8; 32768]).unwrap();
        let st = seeded_pack_under(dir.clone());
        super::super::volume::POOLED_FOR_TEST.with(|c| c.set(true));
        st.check_files_back_the_state();
        super::super::volume::POOLED_FOR_TEST.with(|c| c.set(false));
        assert!(st.files_absent.load(Ordering::Relaxed), "not parked");
        assert!(st.data_lost_msg().starts_with(ABSENT_PARK));
        assert_eq!(st.picker.get().unwrap().lock().unwrap().num_have(), 4);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The whole torrent present and complete is left alone.
    #[test]
    fn verify_files_leaves_a_complete_file_alone() {
        let dir = scratch("complete");
        std::fs::write(dir.join("some.bin"), vec![0u8; 4 * 16384]).unwrap();
        let st = seeded_under(dir.clone());
        st.check_files_back_the_state();
        let p = st.picker.get().unwrap().lock().unwrap();
        assert_eq!(p.num_have(), 4, "a complete file lost pieces");
        drop(p);
        assert!(
            !st.serving_suspended.load(Ordering::Relaxed),
            "a complete file was parked"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A stat that fails for any other reason says nothing about the pieces:
    /// the torrent is parked with the error and its bitfield is left alone.
    /// A path component that is a plain file fails with ENOTDIR whoever runs
    /// the test, root included, which a permission refusal would not. Unix
    /// only: Windows answers that path with "not found", which is a missing file.
    #[cfg(unix)]
    #[test]
    fn verify_files_parks_on_a_stat_error_and_keeps_the_pieces() {
        let dir = scratch("enotdir");
        let blocker = dir.join("not-a-folder");
        std::fs::write(&blocker, b"x").unwrap();
        let st = seeded_under(blocker.clone());
        let before = st.picker.get().unwrap().lock().unwrap().export_bitfield();
        st.check_files_back_the_state();
        let p = st.picker.get().unwrap().lock().unwrap();
        assert_eq!(p.num_have(), 4, "an unreadable disk retracted pieces");
        assert_eq!(p.export_bitfield(), before, "the bitfield was rewritten");
        drop(p);
        assert_eq!(
            st.status.load(Ordering::Relaxed),
            TorrentStatus::Error as u8,
            "not parked"
        );
        assert!(
            st.serving_suspended.load(Ordering::Relaxed),
            "still serving what it cannot read"
        );
        let msg = st.error_msg.lock().unwrap().clone();
        assert!(
            msg.contains("some.bin"),
            "error does not name the file: {msg}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A saved park on a torrent whose record holds every piece is stale (a
    /// build without the park fetched the data back): a sound seed is not
    /// stopped for it.
    #[test]
    fn a_stale_data_lost_park_does_not_stop_a_whole_seed() {
        let st = seeded_under(std::env::temp_dir());
        st.status
            .store(TorrentStatus::Seeding as u8, Ordering::Relaxed);
        st.restore_data_lost("pieces held were found missing");
        assert_eq!(
            st.status.load(Ordering::Relaxed),
            TorrentStatus::Seeding as u8,
            "a whole seed was parked for a loss it no longer has"
        );
        assert!(st.data_lost_msg().is_empty());
    }
}

#[cfg(test)]
mod punch_queue_tests {
    use super::PeerStats;
    use std::net::SocketAddr;

    fn stats() -> PeerStats {
        PeerStats::new(
            "203.0.113.34:6881".parse().unwrap(),
            [0u8; 20],
            "test".into(),
            false,
            false,
        )
    }

    fn addr(n: u8) -> SocketAddr {
        format!("203.0.113.{n}:6881").parse().unwrap()
    }

    #[test]
    fn a_queued_introduction_is_kept() {
        let s = stats();
        assert!(s.queue_punch(addr(1)));
        assert_eq!(s.punch_outbox.lock().unwrap().as_slice(), &[addr(1)]);
    }

    /// Asking twice for the same peer does not make it dial twice. A peer that
    /// repeats its request would otherwise have us send as many messages as it
    /// asked for.
    #[test]
    fn the_same_peer_is_not_queued_twice() {
        let s = stats();
        assert!(s.queue_punch(addr(1)));
        assert!(!s.queue_punch(addr(1)), "already waiting");
        assert_eq!(s.punch_outbox.lock().unwrap().len(), 1);
    }

    /// ⭐ A rendezvous asks us to make somebody else open connections. An
    /// unbounded queue is exactly the amplifier that turns a swarm into an
    /// attack, so the queue has a ceiling and says no past it.
    #[test]
    fn the_queue_has_a_ceiling() {
        let s = stats();
        for i in 0..16 {
            assert!(s.queue_punch(addr(i)), "the first sixteen are accepted");
        }
        assert!(!s.queue_punch(addr(200)), "the seventeenth is refused");
        assert_eq!(s.punch_outbox.lock().unwrap().len(), 16);
    }
}

#[cfg(test)]
mod error_recovery_tests {
    use super::*;
    use crate::torrent::meta::TorrentMeta;
    use std::path::PathBuf;

    fn torrent() -> Arc<TorrentState> {
        let t = Arc::new(TorrentState::new(
            TorrentMeta {
                info_hash: [11u8; 20],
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

    /// ⭐ A full or read-only volume still READS. Suspending the serve path
    /// here would stop seeding everything the node already holds because one
    /// download could not write -- a stalled library traded for a stalled
    /// torrent. That is the whole difference from `mark_error`.
    #[test]
    fn a_write_error_stops_fetching_but_keeps_serving() {
        let t = torrent();
        t.mark_write_error("cannot write to disk: No space left on device");

        assert_eq!(t.status.load(Ordering::Relaxed), TorrentStatus::Error as u8);
        assert!(
            !t.serving_suspended.load(Ordering::Relaxed),
            "what is already on disk is still worth uploading"
        );
        assert!(t.error_msg.lock().unwrap().contains("No space left"));
    }

    /// The first fault wins, as `mark_error` does: later ones would overwrite
    /// the message that actually explains what happened first.
    #[test]
    fn the_first_fault_is_the_one_reported() {
        let t = torrent();
        t.mark_write_error("first");
        t.mark_write_error("second");
        assert_eq!(*t.error_msg.lock().unwrap(), "first");
    }

    /// ⭐ Nothing cleared `error_msg` before this. A torrent that erred, was
    /// repaired and came back kept its panic on display for the life of the
    /// process, and the operator could not tell a torrent that is broken from
    /// one that was.
    #[test]
    fn clearing_forgets_the_message_and_the_count() {
        let t = torrent();
        t.disk_write_failures.store(3, Ordering::Relaxed);
        t.mark_write_error("cannot write to disk: whatever");
        t.serving_suspended.store(true, Ordering::Relaxed);

        t.clear_error();

        assert!(t.error_msg.lock().unwrap().is_empty(), "no stale panic");
        assert_eq!(
            t.disk_write_failures.load(Ordering::Relaxed),
            0,
            "left at the threshold, the next unlucky write would error again \
             on the first piece instead of the third"
        );
        assert!(!t.serving_suspended.load(Ordering::Relaxed));
    }
}

#[cfg(test)]
mod announce_session_tests {
    use super::*;

    /// A single-file torrent of `total` bytes. Bencode lengths computed.
    fn meta(total: u64, piece: u32) -> TorrentMeta {
        let n = total.div_ceil(piece as u64) as usize;
        let mut info = Vec::new();
        info.extend_from_slice(
            format!(
                "d6:lengthi{total}e4:name1:x12:piece lengthi{piece}e6:pieces{}:",
                n * 20
            )
            .as_bytes(),
        );
        info.extend(std::iter::repeat_n(0xAB, n * 20));
        info.push(b'e');
        let mut out = b"d8:announce20:http://t.example/ann4:info".to_vec();
        out.extend_from_slice(&info);
        out.push(b'e');
        crate::torrent::metainfo::parse_torrent_bytes(&out).expect("fixture parses")
    }

    /// `left` comes from the pieces held, not from the traffic counter: data
    /// already on disk was never downloaded by us, and still is not needed.
    #[test]
    fn left_counts_the_pieces_we_do_not_hold() {
        // Three pieces of 16 KiB and a short last one of 1 000 bytes.
        let total = 3 * 16384 + 1000;
        let t = TorrentState::new_with_times(
            meta(total, 16384),
            "/tmp".into(),
            false,
            Some(1),
            Some(0),
            true,
        );
        assert_eq!(t.bytes_left(), total, "nothing held, everything left");
        {
            let p = t.picker.get().unwrap();
            let mut p = p.lock().unwrap();
            p.set_have(0);
            p.set_have(3);
        }
        assert_eq!(
            t.bytes_left(),
            2 * 16384,
            "the short last piece counts at its real size"
        );
        t.total_downloaded.store(0, Ordering::Relaxed);
        assert_eq!(
            t.bytes_left(),
            2 * 16384,
            "the traffic counter is irrelevant"
        );
        t.status
            .store(TorrentStatus::Seeding as u8, Ordering::Relaxed);
        assert_eq!(t.bytes_left(), 0, "a seed needs nothing");
    }

    #[test]
    fn the_session_counters_never_go_negative() {
        let t = TorrentState::new_with_times(
            meta(16384, 16384),
            "/tmp".into(),
            true,
            Some(1),
            Some(0),
            false,
        );
        t.total_uploaded.store(100, Ordering::Relaxed);
        t.begin_announce_session();
        t.total_uploaded.store(50, Ordering::Relaxed);
        assert_eq!(
            t.session_uploaded(),
            0,
            "a counter that moved back reads zero, never wraps"
        );
    }

    #[test]
    fn tracker_keys_are_stable_and_distinct() {
        assert_eq!(
            tracker_key("https://a/announce"),
            tracker_key("https://a/announce")
        );
        assert_ne!(
            tracker_key("https://a/announce"),
            tracker_key("https://b/announce")
        );
    }

    // --- the class of a torrent's tracker error, from each tracker's book ---

    const A: &str = "https://tracker-a/announce";
    const B: &str = "https://tracker-b/announce";

    /// A slot for `url` that answered with this class ("" = answered, no error).
    fn said(url: &str, class: &str) -> TrackerSlot {
        TrackerSlot {
            key: tracker_key(url),
            last_ok: if class.is_empty() { 1 } else { 0 },
            last_class: class_code(class),
            ..Default::default()
        }
    }

    const NOW: i64 = 2_000_000_000;

    /// The class of a torrent added `age` seconds ago.
    fn class_aged(listed: &[&str], book: &[TrackerSlot], age: i64) -> &'static str {
        tracker_error_class(listed, book, NOW - age, NOW)
    }

    /// The class of a torrent added 30 days ago, long past any registration.
    fn class_of(listed: &[&str], book: &[TrackerSlot]) -> &'static str {
        class_aged(listed, book, 30 * 86400)
    }

    #[test]
    fn a_tracker_one_family_answers_is_not_in_error() {
        use crate::tracker::http::Family;
        let v6_unreachable = TrackerSlot {
            key: tracker_family_key(A, Family::V6),
            last_class: class_code("unreachable"),
            ..Default::default()
        };
        assert_eq!(class_of(&[A], &[said(A, ""), v6_unreachable.clone()]), "");
        let v4_unreachable = TrackerSlot {
            key: tracker_family_key(A, Family::V4),
            last_class: class_code("unreachable"),
            ..Default::default()
        };
        assert_eq!(
            class_of(&[A], &[v4_unreachable, v6_unreachable]),
            "unreachable",
            "both families in error is an error"
        );
        assert_eq!(tracker_family_key(A, Family::V4), tracker_key(A));
        assert_ne!(tracker_family_key(A, Family::V6), tracker_key(A));
    }

    /// A rule can delete files on `dead`: one family saying it is not enough
    /// while the other is in another error. Only an IPv6 half that never
    /// connected is left out, as on any IPv4-only tracker.
    #[test]
    fn one_family_saying_dead_is_not_enough() {
        use crate::tracker::http::Family;
        let over = |family, class: &str, last_ok: i64| TrackerSlot {
            key: tracker_family_key(A, family),
            last_class: class_code(class),
            last_ok,
            ..Default::default()
        };
        for (v4, v6, v6_last_ok, expected) in [
            ("unreachable", "dead", 0, "unreachable"),
            ("throttled", "dead", 0, "throttled"),
            ("dead", "throttled", 0, "throttled"),
            ("dead", "dead", 0, "dead"),
            ("dead", "unreachable", 0, "dead"),
            ("dead", "unreachable", 1, "unreachable"),
            ("", "dead", 0, ""),
            ("dead", "", 1, ""),
        ] {
            let book = [over(Family::V4, v4, 0), over(Family::V6, v6, v6_last_ok)];
            assert_eq!(class_of(&[A], &book), expected, "v4 {v4:?}, v6 {v6:?}");
        }
    }

    /// The slot is one per tracker per torrent, a node holds a million
    /// torrents: the class byte must fit in the padding.
    #[test]
    fn the_class_byte_does_not_grow_the_slot() {
        assert_eq!(std::mem::size_of::<TrackerSlot>(), 56);
    }

    #[test]
    fn a_class_name_and_its_code_round_trip() {
        assert_eq!(class_code(""), 0);
        assert_eq!(class_code("nonsense"), 0);
        for (i, name) in ERROR_CLASSES.iter().enumerate() {
            assert_eq!(class_code(name), i as u8 + 1);
        }
    }

    /// One tracker that answers keeps the torrent out of error: the other's
    /// "unregistered" is not the torrent's.
    #[test]
    fn dead_on_one_tracker_and_ok_on_another_is_not_dead() {
        let book = [said(A, "dead"), said(B, "")];
        assert_eq!(class_of(&[A, B], &book), "");
    }

    #[test]
    fn dead_on_every_tracker_is_dead() {
        let book = [said(A, "dead"), said(B, "dead")];
        assert_eq!(class_of(&[A, B], &book), "dead");
    }

    #[test]
    fn a_single_dead_tracker_is_dead() {
        assert_eq!(class_of(&[A], &[said(A, "dead")]), "dead");
    }

    /// Every tracker in error, not all dead: the least actionable class, and
    /// whichever order the book holds them in.
    #[test]
    fn dead_and_throttled_is_throttled() {
        assert_eq!(
            class_of(&[A, B], &[said(A, "dead"), said(B, "throttled")]),
            "throttled"
        );
        assert_eq!(
            class_of(&[A, B], &[said(B, "throttled"), said(A, "dead")]),
            "throttled"
        );
        assert_eq!(
            class_of(&[A, B], &[said(A, "auth"), said(B, "dead")]),
            "dead"
        );
        assert_eq!(
            class_of(&[A, B], &[said(A, "unreachable"), said(B, "other")]),
            "other"
        );
    }

    /// A tracker never announced to -- no slot, or a slot that never heard
    /// anything -- is unknown, and unknown is not dead.
    #[test]
    fn a_tracker_never_announced_to_keeps_the_torrent_from_dead() {
        assert_eq!(class_of(&[A, B], &[said(A, "dead")]), "", "no slot");
        let silent = TrackerSlot {
            key: tracker_key(B),
            ..Default::default()
        };
        assert_eq!(
            class_of(&[A, B], &[said(A, "dead"), silent]),
            "",
            "no answer"
        );
    }

    /// A tracker the breaker cut is marked unreachable by the announcer: it is
    /// down, not dead, and the torrent reads unreachable, not dead.
    #[test]
    fn a_tracker_cut_by_the_breaker_keeps_the_torrent_from_dead() {
        let book = [said(A, "dead"), said(B, "unreachable")];
        assert_eq!(class_of(&[A, B], &book), "unreachable");
    }

    /// A race retries a tracker that has not registered the torrent yet: its
    /// "unregistered" is a moment, not a verdict.
    #[test]
    fn a_tracker_still_retrying_registration_is_not_dead() {
        let mut retrying = said(B, "dead");
        retrying.refusals = 3;
        let book = [said(A, "dead"), retrying.clone()];
        assert_eq!(class_aged(&[A, B], &book, 60), "", "added a minute ago");
        // The window spent, the answer stands.
        assert_eq!(
            class_aged(&[A, B], &book, REGISTRATION_WINDOW_MAX_SECS),
            "dead",
            "the longest retry is over"
        );
        // A tracker that registered us is not in a registration retry.
        retrying.started = true;
        assert_eq!(
            class_aged(&[A, B], &[said(A, "dead"), retrying], 60),
            "dead"
        );
    }

    /// ⭐ `started` is false after every restart and `refusals` counts every
    /// refusal: a torrent added a month ago and deleted from its only tracker
    /// is dead at its first refusal, not after days of them; the same state
    /// a minute after the add is a registration still in progress.
    #[test]
    fn an_old_torrent_refused_once_is_dead_and_a_new_one_is_not() {
        let mut refused = said(A, "dead");
        refused.refusals = 1;
        assert_eq!(class_aged(&[A], &[refused.clone()], 30 * 86400), "dead");
        assert_eq!(class_aged(&[A], &[refused], 60), "");
    }

    /// BEP 31 `retry in: never` retires a tracker: not heard from, not dead.
    #[test]
    fn a_retired_tracker_keeps_the_torrent_from_dead() {
        let mut gone = said(B, "dead");
        gone.disabled = true;
        assert_eq!(class_of(&[A, B], &[said(A, "dead"), gone]), "");
    }

    #[test]
    fn no_tracker_is_no_error() {
        assert_eq!(class_of(&[], &[]), "");
        assert_eq!(class_of(&[], &[said(A, "dead")]), "");
    }

    /// Only the trackers the torrent lists count: a slot left by a tracker the
    /// operator removed says nothing about it.
    #[test]
    fn a_tracker_no_longer_listed_does_not_count() {
        let book = [said(A, "dead"), said(B, "")];
        assert_eq!(class_of(&[A], &book), "dead");
    }

    /// The book first, then the tracker list, as `depart` takes them. Read the
    /// other way round, a reader holding the list while it waits for the book
    /// that `depart` holds blocks every writer of the list (the lock is fair),
    /// and `depart` behind them: three threads stuck for good, and no error.
    #[test]
    fn the_class_waits_for_the_book_without_holding_the_tracker_list() {
        let t = Arc::new(TorrentState::new_with_times(
            meta(16384, 16384),
            "/tmp".into(),
            false,
            Some(1),
            Some(0),
            true,
        ));
        *t.live_trackers.write() = vec![vec![A.to_string()]];
        // What `depart` holds while it reads the list.
        let book = t.announce_book.lock().unwrap();
        let reader = {
            let t = t.clone();
            std::thread::spawn(move || t.tracker_error_class())
        };
        std::thread::sleep(std::time::Duration::from_millis(200));
        let writer = t
            .live_trackers
            .try_write_for(std::time::Duration::from_millis(500));
        assert!(
            writer.is_some(),
            "the class held the tracker list while it waited for the book"
        );
        drop(writer);
        drop(book);
        assert_eq!(reader.join().unwrap(), "");
    }

    // ----- one connection per peer (#162) -----

    fn conn(addr: &str, remote: u8, local: u8, outbound: bool, label: &str) -> Arc<PeerStats> {
        Arc::new(
            PeerStats::new(
                addr.parse().unwrap(),
                [remote; 20],
                label.into(),
                false,
                false,
            )
            .with_connection(outbound, [local; 20]),
        )
    }

    fn torrent_arc(_tag: &str) -> Arc<TorrentState> {
        let meta = TorrentMeta {
            info_hash: [1u8; 20],
            name: "t".into(),
            num_pieces: 1,
            piece_length: 16384,
            total_size: 16384,
            files: Vec::new(),
            trackers: Vec::new(),
            url_list: Vec::new(),
            private: false,
            multi_file: false,
            info_dict_len: 0,
            v2: false,
            renames: Default::default(),
        };
        Arc::new(TorrentState::new(
            meta,
            std::path::PathBuf::from("/tmp"),
            true,
        ))
    }

    /// Register `sessions` in order the way two sessions of one torrent do,
    /// returning the labels left in the registry and the guards.
    fn register(
        t: &Arc<TorrentState>,
        sessions: &[Arc<PeerStats>],
    ) -> (Vec<String>, Vec<PeerGuard>) {
        let guards: Vec<_> = sessions
            .iter()
            .filter_map(|s| PeerGuard::try_new(t.clone(), s.clone()))
            .collect();
        let mut left: Vec<String> = t
            .peers
            .snapshot()
            .iter()
            .map(|p| p.client.clone())
            .collect();
        left.sort();
        (left, guards)
    }

    // KEY TEST: #162
    /// A and B each opened a connection to the other (C1 by A, C2 by B). Each
    /// end sees one as outbound and one as inbound, in either order, and both
    /// must keep the very same connection, whichever id is the greater.
    #[test]
    fn both_ends_keep_the_same_connection() {
        for (a_id, b_id) in [(9u8, 3u8), (3, 9)] {
            for a_sees_c1_first in [true, false] {
                for b_sees_c1_first in [true, false] {
                    // At A: C1 is outbound, C2 inbound (from B's ephemeral port).
                    let ta = torrent_arc("dup-a");
                    let c1_at_a = conn("10.1.1.2:6881", b_id, a_id, true, "C1");
                    let c2_at_a = conn("10.1.1.2:40000", b_id, a_id, false, "C2");
                    let order_a = if a_sees_c1_first {
                        [c1_at_a, c2_at_a]
                    } else {
                        [c2_at_a, c1_at_a]
                    };
                    let (left_a, _ga) = register(&ta, &order_a);
                    assert_eq!(left_a.len(), 1, "A holds the peer twice");
                    assert_eq!(ta.peers_connected.load(Ordering::Relaxed), 1);

                    // At B: C1 is inbound (from A's ephemeral port), C2 outbound.
                    let tb = torrent_arc("dup-b");
                    let c1_at_b = conn("10.1.1.1:40001", a_id, b_id, false, "C1");
                    let c2_at_b = conn("10.1.1.1:6881", a_id, b_id, true, "C2");
                    let order_b = if b_sees_c1_first {
                        [c1_at_b, c2_at_b]
                    } else {
                        [c2_at_b, c1_at_b]
                    };
                    let (left_b, _gb) = register(&tb, &order_b);
                    assert_eq!(left_b.len(), 1, "B holds the peer twice");

                    assert_eq!(
                        left_a, left_b,
                        "ends kept different connections: ids {a_id}/{b_id},                          A first C1 {a_sees_c1_first}, B first C1 {b_sees_c1_first}"
                    );
                    // The greater id keeps the connection it opened.
                    let expected = if a_id > b_id { "C1" } else { "C2" };
                    assert_eq!(left_a, [expected]);
                }
            }
        }
    }

    #[test]
    fn the_losing_session_is_asked_to_close_and_counted_out() {
        let t = torrent_arc("dup-evict");
        let inbound = conn("10.1.1.2:40000", 3, 9, false, "in");
        let outbound = conn("10.1.1.2:6881", 3, 9, true, "out");
        let before = DUP_DROPPED.load(Ordering::Relaxed);
        let (left, _g) = register(&t, &[inbound.clone(), outbound.clone()]);
        // 9 > 3: the outbound one stays.
        assert_eq!(left, ["out"]);
        assert!(inbound.closing.load(Ordering::Relaxed));
        assert!(!outbound.closing.load(Ordering::Relaxed));
        assert_eq!(t.peers_connected.load(Ordering::Relaxed), 1);
        assert!(DUP_DROPPED.load(Ordering::Relaxed) > before);
    }

    /// Two dials racing to one peer: the one already here stays. Two inbound:
    /// the new one replaces it.
    #[test]
    fn same_direction_duplicates_fall_back_to_a_fixed_choice() {
        let t = torrent_arc("dup-out");
        let (left, _g) = register(
            &t,
            &[
                conn("10.1.1.2:6881", 3, 9, true, "first"),
                conn("10.1.1.2:6882", 3, 9, true, "second"),
            ],
        );
        assert_eq!(left, ["first"], "two outbound: the existing one stays");

        let t = torrent_arc("dup-in");
        let (left, _g) = register(
            &t,
            &[
                conn("10.1.1.2:40000", 3, 9, false, "old"),
                conn("10.1.1.2:40001", 3, 9, false, "new"),
            ],
        );
        assert_eq!(left, ["new"], "two inbound: the new one wins");
    }

    /// ⭐ The registry is keyed by address: a second session at one address
    /// must not leave the first running outside it, whatever its peer ID.
    #[test]
    fn a_second_session_at_one_address_leaves_no_ghost() {
        // Two peer IDs: the new session replaces the old one.
        let t = torrent_arc("same-addr");
        let first = conn("10.1.1.2:6881", 3, 9, false, "first");
        let second = conn("10.1.1.2:6881", 4, 9, false, "second");
        let (left, _g) = register(&t, &[first.clone(), second]);
        assert_eq!(left, ["second"]);
        assert!(first.closing.load(Ordering::Relaxed), "the first runs on");
        assert_eq!(t.peers_connected.load(Ordering::Relaxed), 1);

        // One peer ID: the rule for duplicates picks the survivor.
        let t = torrent_arc("same-addr-dup");
        let outbound = conn("10.1.1.2:6881", 3, 9, true, "out");
        let inbound = conn("10.1.1.2:6881", 3, 9, false, "in");
        let (left, _g) = register(&t, &[outbound, inbound]);
        assert_eq!(left, ["out"]);
        assert_eq!(t.peers_connected.load(Ordering::Relaxed), 1);
    }

    /// A peer ID is free to forge: it must not push out a session of another IP.
    #[test]
    fn the_same_peer_id_from_another_ip_is_not_a_duplicate() {
        let t = torrent_arc("dup-spoof");
        let (left, _g) = register(
            &t,
            &[
                conn("10.1.1.2:6881", 3, 9, true, "victim"),
                conn("10.9.9.9:40000", 3, 9, false, "other"),
            ],
        );
        assert_eq!(left, ["other", "victim"]);
    }

    #[test]
    fn a_session_connected_to_itself_is_dropped() {
        let t = torrent_arc("dup-self");
        let (left, _g) = register(
            &t,
            &[
                conn("10.1.1.2:6881", 5, 5, true, "out"),
                conn("10.1.1.2:40000", 5, 5, false, "in"),
            ],
        );
        assert_eq!(left, ["out"]);
    }

    #[test]
    fn by_peer_id_finds_a_peer_under_another_port() {
        let t = torrent_arc("byid");
        let s = conn("10.1.1.2:40000", 3, 9, false, "in");
        let _g = PeerGuard::new(t.clone(), s.clone());
        let found = t.peers.by_peer_id(&[3; 20]).expect("not found by id");
        assert_eq!(found.addr.port(), 40000);
        assert!(t.peers.by_peer_id(&[4; 20]).is_none());
        s.listen_port.store(6881, Ordering::Relaxed);
        assert!(t.peers.has_listen_addr(&"10.1.1.2:6881".parse().unwrap()));
        assert!(!t.peers.has_listen_addr(&"10.1.1.2:6882".parse().unwrap()));
    }
}
