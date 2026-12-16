//! Two different torrents naming the same file on disk.
//!
//! The engine writes a torrent's pieces wherever its metainfo says its files
//! are, and nothing stopped a second torrent from naming files a first one
//! already held. Same folder name, same file names, different bytes -- a
//! re-upload that kept the release name, a REPACK that did not rename, an
//! encode published twice under one title. The second torrent found files at
//! its paths, rechecked them, failed the pieces that differed, fetched them,
//! and wrote them over the first torrent's file. The first never rehashes what
//! it has already verified, so it went on seeding the mix: complete by its own
//! account, rejected by every peer, and played back broken by whatever read
//! the file. No error, no log line, no counter.
//!
//! Measured on a 1.09M-torrent catalogue (reported 2026-10-07): 14 paths named
//! by two or more torrents with different sizes, and on every one of them at
//! most one torrent's pieces matched the disk. One had BOTH torrents broken --
//! the ping-pong of two rechecks -- and one was a 25-episode season seeded
//! broken for seven weeks.
//!
//! The rule this module enforces: nothing writes into a file another torrent
//! has claimed unless the bytes are proven identical. Proven means hashed, not
//! sized: two `.nfo` files of the same length can differ, and `mkvpropedit`
//! rewrites a 25 GB file in place without changing its size by one byte.
//!
//! What it does about an incoming torrent, per file, before anything is
//! written:
//!
//! - nobody names the path: nothing to do;
//! - another torrent names it with the same pieces and the same file list
//!   (cross-seeding the very same bytes): shared, as it always was;
//! - another torrent names it with another size: the two cannot both be
//!   right, so the incoming torrent gets a folder of its own;
//! - another torrent names it with the same size: unknown until hashed, so the
//!   incoming torrent also gets a folder of its own, and every file whose
//!   pieces verify against the existing file is hardlinked into it -- the
//!   disk cost is that of the files that really differ, nothing more.
//!
//! The proof reads the EXISTING files and hashes them against the incoming
//! torrent's pieces before a single link is made, so a restart in the middle
//! leaves no unproven link behind: at worst a paused torrent with an empty
//! folder, which downloads what it needs when resumed.
//!
//! The isolated folder also takes the files of the incoming torrent that are
//! already on disk at their original path, regular, of the declared size, with
//! no other name, and named by no torrent at all, without which a film already
//! on the disk would be downloaded again because of an `.nfo`. They go through
//! the very same proof as the files another torrent names, and are linked on
//! the same terms: every piece verifies, or every piece wholly inside the file
//! does. The pieces at its edges that it shares with a file the torrent does
//! not have (its `.nfo`) cannot be read, so they are NOT proven: a film whose
//! size is not a multiple of the piece size is linked on its interior, and
//! one whose edge bytes are wrong (a preallocated leftover stopped one piece
//! short) is linked all the same. A file with a wrong interior piece (a
//! leftover of zeros, a truncated copy completed with zeros) is not linked: it
//! is downloaded into the isolated folder. They are linked after the proof, so
//! the restart case above is unchanged.
//!
//! An edge piece is checked when it arrives: written through the byte
//! comparison of the guard, which accepts it only if the linked file already
//! holds those bytes. A colliding file that does not is refused and the
//! torrent parked, as for any file another torrent holds. A free file that
//! does not is given up instead (`typhon_engine::torrent::meta::FreeLinks`):
//! the torrent's own name for it is removed -- never the original, which keeps
//! its inode and bytes --, its pieces count as missing again and it is
//! downloaded into a new file of the isolated folder. The original is never
//! written. That way out is in memory: after a restart the link (two names)
//! is compared and refused like a shared file, the torrent parked, nothing
//! written.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use typhon_engine::torrent::meta::{TorrentMeta, TorrentState};

use crate::api::AppState;

/// The anomaly kind, as `/api/health/anomalies` reports it.
pub const PATH_COLLISION: &str = "path_collision";

/// What to do with an incoming torrent whose files another torrent already
/// names with other bytes (`[dedup] path_collision`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// A folder of its own next to the one it asked for, with the files whose
    /// own pieces verify hardlinked in. Nobody is refused and nothing is
    /// overwritten, which is why it is the default.
    #[default]
    Isolate,
    /// Refuse the add and say why. For an operator who would rather pick the
    /// release by hand.
    Refuse,
    /// Every version before this one: share the path and let the recheck
    /// overwrite whatever differs. Kept for an operator who relies on it
    /// knowingly; logged and reported every time it lets one through.
    Legacy,
}

/// One torrent already naming some of the paths being checked.
#[derive(Debug, Clone)]
pub struct Claimant {
    pub info_hash: String,
    /// Same pieces and same file list: the same bytes under the same names.
    /// Sharing a path with it is what cross-seeding is.
    pub identical: bool,
    /// The checked paths it names, with the size IT expects there.
    pub files: Vec<(PathBuf, u64)>,
}

/// The paths of one torrent that other torrents name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overlap {
    /// Named by another torrent with another size: both cannot be right.
    pub conflicts: Vec<PathBuf>,
    /// Same size, another torrent: maybe the same bytes, maybe not.
    pub unproven: Vec<PathBuf>,
    /// The non-identical torrents involved.
    pub with: Vec<String>,
}

impl Overlap {
    pub fn is_clear(&self) -> bool {
        self.conflicts.is_empty() && self.unproven.is_empty()
    }
}

/// How two paths compare on this platform: NTFS does not tell `A.mkv` from
/// `a.mkv`, so two torrents differing only by case name the same file there.
pub fn path_key(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::Normal(n) => out.push(alias_free(&n.to_string_lossy())),
            other => out.push(other.as_os_str()),
        }
    }
    #[cfg(windows)]
    {
        PathBuf::from(out.to_string_lossy().to_lowercase())
    }
    #[cfg(not(windows))]
    {
        out
    }
}

/// A file name without the spellings that reach the same file on the
/// platforms that ignore them: a trailing `.` or space (`film.mkv.`) and an
/// NTFS default stream suffix (`film.mkv::$DATA`). Kept on every platform: two
/// torrents that only differ so are treated as naming one file, which at worst
/// isolates one of them.
fn alias_free(name: &str) -> String {
    let mut n = name;
    loop {
        let before = n;
        if let Some(i) = n.to_ascii_uppercase().rfind("::$DATA") {
            if i + "::$DATA".len() == n.len() {
                n = &n[..i];
            }
        }
        let t = n.trim_end_matches(['.', ' ']);
        // A name made only of dots (`.`, `..`) is not an alias of anything.
        if !t.is_empty() {
            n = t;
        }
        if n == before {
            break;
        }
    }
    n.to_string()
}

/// `a == b` the way `path_key` compares names: folded to lower case on
/// Windows (where `Été` and `été` are one file), exact elsewhere. Allocates
/// nothing, for the callers that test every torrent.
pub fn name_eq(a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> bool {
    #[cfg(windows)]
    {
        let (a, b) = (a.to_string_lossy(), b.to_string_lossy());
        a.chars()
            .flat_map(char::to_lowercase)
            .eq(b.chars().flat_map(char::to_lowercase))
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

/// `p.starts_with(base)` by component, with names compared by `name_eq`.
pub fn path_starts_with(p: &Path, base: &Path) -> bool {
    let mut p = p.components();
    base.components().all(|b| match p.next() {
        Some(a) => name_eq(a.as_os_str(), b.as_os_str()),
        None => false,
    })
}

/// Which of `mine` (path, size this torrent expects) other torrents name.
///
/// A path named by one claimant with another size is a conflict even if a
/// second claimant agrees on the size: the file can only hold one of them.
///
/// Paths are compared by `path_key` (case-folded on Windows) and reported as
/// this torrent writes them: `S02/E01.mkv`, never `s02/e01.mkv`. A caller
/// looking one up in a table keyed by `path_key` folds it again.
pub fn overlap(mine: &[(PathBuf, u64)], claimants: &[Claimant]) -> Overlap {
    let want: HashMap<PathBuf, (u64, &PathBuf)> =
        mine.iter().map(|(p, l)| (path_key(p), (*l, p))).collect();
    let mut conflicts: HashSet<PathBuf> = HashSet::new();
    let mut unproven: HashSet<PathBuf> = HashSet::new();
    let mut with: Vec<String> = Vec::new();
    for c in claimants.iter().filter(|c| !c.identical) {
        let mut touched = false;
        for (p, theirs) in &c.files {
            let k = path_key(p);
            let Some(&(len, own)) = want.get(&k) else {
                continue;
            };
            touched = true;
            if len == *theirs {
                unproven.insert(own.clone());
            } else {
                conflicts.insert(own.clone());
            }
        }
        if touched && !with.contains(&c.info_hash) {
            with.push(c.info_hash.clone());
        }
    }
    let mut unproven: Vec<PathBuf> = unproven
        .into_iter()
        .filter(|p| !conflicts.contains(p))
        .collect();
    let mut conflicts: Vec<PathBuf> = conflicts.into_iter().collect();
    conflicts.sort();
    unproven.sort();
    Overlap {
        conflicts,
        unproven,
        with,
    }
}

/// What to do with an incoming torrent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Nothing in the way, or only torrents holding the very same bytes.
    Proceed,
    /// Where it asked, but held until the files listed (relative to the
    /// torrent's root) are proven: present on disk, named by no torrent, and
    /// linked from somewhere else -- the *arr library, typically. A recheck
    /// that fetched over them would rewrite that other copy too.
    ProveInPlace(Vec<PathBuf>),
    /// In a folder of its own.
    Isolate,
    Refuse(String),
}

/// The decision, from what was found. Pure: every input is a fact gathered
/// before, so the rule can be read and tested on its own.
///
/// A `seed_mode` add (`skip_checking`) with no size conflict proceeds: the
/// caller said the data is right, the torrent writes nothing until a recheck,
/// and a recheck of a torrent sharing files goes through `guarded_recheck`.
/// A size conflict is not something skip_checking can vouch for -- the file
/// cannot be two sizes -- so it is isolated like any other.
pub fn decide(ov: &Overlap, foreign: &[PathBuf], mode: Mode, seed_mode: bool) -> Decision {
    if ov.is_clear() {
        return if foreign.is_empty() || seed_mode {
            Decision::Proceed
        } else {
            Decision::ProveInPlace(foreign.to_vec())
        };
    }
    if seed_mode && ov.conflicts.is_empty() {
        return Decision::Proceed;
    }
    match mode {
        Mode::Legacy => Decision::Proceed,
        Mode::Refuse => {
            Decision::Refuse(format!(
            "{} file(s) of this torrent are already another torrent's with other bytes ({}{}); \
             adding it there would overwrite them",
            ov.conflicts.len() + ov.unproven.len(),
            ov.conflicts
                .iter()
                .chain(&ov.unproven)
                .take(3)
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", "),
            if ov.conflicts.len() + ov.unproven.len() > 3 { ", ..." } else { "" },
        ))
        }
        Mode::Isolate => Decision::Isolate,
    }
}

/// The save path an isolated torrent gets: a folder next to the one it asked
/// for, named after what it would have created there plus its hash, so two
/// releases of one title sit side by side and say which is which.
pub fn isolated_save_path(save_path: &str, name: &str, info_hash: &str) -> PathBuf {
    let top = Path::new(name)
        .components()
        .next()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .unwrap_or_else(|| name.to_string());
    let short = &info_hash[..info_hash.len().min(8)];
    Path::new(save_path).join(format!("{top} [{short}]"))
}

/// The save path an isolated torrent was asked for, read back from the one
/// it got: `None` for a torrent that sits where it was put. Files missing
/// from it are fetched into, and only read from, its own folder.
pub fn isolated_from(save_path: &Path, name: &str, info_hash: &str) -> Option<PathBuf> {
    let asked = save_path.parent()?;
    (isolated_save_path(&asked.to_string_lossy(), name, info_hash) == save_path)
        .then(|| asked.to_path_buf())
}

/// The directory a torrent's file paths hang off: the save path. Its paths
/// start with the torrent's folder (`name/<file>`, or wherever a file was
/// renamed to) or, for a single file, are the file's own name.
pub fn root_of(_meta: &TorrentMeta, save_path: &Path) -> PathBuf {
    save_path.to_path_buf()
}

/// Every file of `meta` under `save_path`: (absolute path, path below the
/// save path, size).
pub fn files_of(meta: &TorrentMeta, save_path: &Path) -> Vec<(PathBuf, PathBuf, u64)> {
    meta.files
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let rel = meta.disk_rel(i);
            (save_path.join(&rel), rel, f.length)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Adds in flight
// ---------------------------------------------------------------------------

fn inflight() -> &'static Mutex<Vec<PathBuf>> {
    static S: OnceLock<Mutex<Vec<PathBuf>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(Vec::new()))
}

/// A path held by an add between its check and the moment the engine holds
/// the torrent. Released when dropped.
#[derive(Debug)]
pub struct Reservation(PathBuf);

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut g = inflight().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = g.iter().position(|p| *p == self.0) {
            g.swap_remove(i);
        }
    }
}

/// How long an add waits behind another one on the same branch before going
/// ahead anyway. Each holds the path for a scan and an insert, well under a
/// second; this is a safety valve, not a timeout anyone should reach.
const RESERVE_PATIENCE: Duration = Duration::from_secs(30);

/// Hold `root` against every other add on the same branch.
///
/// The check reads what the engines hold and the add makes the engine hold
/// one more: two adds naming the same folder at the same instant -- the same
/// release grabbed from two trackers, which is exactly when it happens --
/// would both pass a check that ran before either was added. Adds on
/// unrelated paths never wait for each other.
pub fn reserve(root: &Path) -> Reservation {
    let deadline = Instant::now() + RESERVE_PATIENCE;
    loop {
        {
            let mut g = inflight().lock().unwrap_or_else(|e| e.into_inner());
            let busy = g.iter().any(|p| p.starts_with(root) || root.starts_with(p));
            if !busy || Instant::now() >= deadline {
                if busy {
                    tracing::warn!(path = %root.display(), "path claim: waited too long on another add, going ahead");
                }
                g.push(root.to_path_buf());
                return Reservation(root.to_path_buf());
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Hold the folder of `t` for a delete that takes its files: the same hold an
/// add takes, so the two never overlap. The delete decides which files to
/// spare from what the engines and the store hold, and an add of a torrent
/// that reads the same files registers it only after its own check: without
/// the hold, an add landing between the two left the delete sparing nothing
/// for a torrent it never saw. Waits at most `RESERVE_PATIENCE`, like an add.
pub fn reserve_for_delete(t: &TorrentState) -> Reservation {
    let root = t.save_path.read().clone();
    reserve_off_runtime(&root.join(t.meta.common_root().unwrap_or_default()))
}

/// `reserve`, whose wait sleeps the thread, without taking a worker of the
/// runtime with it: the API's delete handlers call this from async code, and a
/// batch of deletes waiting on an add would otherwise hold every worker and
/// stop the whole API for up to `RESERVE_PATIENCE`.
fn reserve_off_runtime(root: &Path) -> Reservation {
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(|| reserve(root))
        }
        _ => reserve(root),
    }
}

// ---------------------------------------------------------------------------
// Finding the claimants
// ---------------------------------------------------------------------------

/// Whether two torrents hold the same bytes under the same names.
fn identical(a: &[u8], b: &[u8]) -> bool {
    if !crate::dedup::same_content(a, b) {
        return false;
    }
    match (crate::dedup::layout(a), crate::dedup::layout(b)) {
        (Some(x), Some(y)) => x.files == y.files && x.multi_file == y.multi_file,
        _ => false,
    }
}

/// The torrents of every engine that name one of `mine` (absolute paths
/// hanging off `save_path`, first component `top`), with whether each holds
/// the very same bytes as `bytes`. `skip` leaves out the torrent being
/// checked and anything else the caller says is not a claimant.
pub fn claimants(
    state: &AppState,
    bytes: &[u8],
    save_path: &Path,
    top: Option<&std::ffi::OsStr>,
    mine: &[(PathBuf, u64)],
    skip: &(dyn Fn(&TorrentState) -> bool + Sync),
) -> Vec<Claimant> {
    let keys: HashSet<PathBuf> = mine.iter().map(|(p, _)| path_key(p)).collect();
    let hits = crate::jobsrun::scan_claims(state, save_path, top, &keys, skip);
    claimants_from(state, bytes, hits)
}

/// The claimants of the torrents `hits` found, each with whether it holds the
/// very same bytes as `bytes`.
#[allow(clippy::type_complexity)]
fn claimants_from(
    state: &AppState,
    bytes: &[u8],
    hits: Vec<(Arc<TorrentState>, Vec<(PathBuf, u64)>)>,
) -> Vec<Claimant> {
    let mut out: Vec<Claimant> = Vec::with_capacity(hits.len());
    for (other, files) in hits {
        let hash = typhon_engine::torrent::hex_encode(&other.meta.info_hash);
        if let Some(c) = out.iter_mut().find(|c| c.info_hash == hash) {
            // The same hash in a second engine: one claimant, its files once.
            for f in files {
                if !c.files.contains(&f) {
                    c.files.push(f);
                }
            }
            continue;
        }
        let blob = {
            let store = state.store.lock().unwrap_or_else(|e| e.into_inner());
            store.torrent_blob(&hash).ok().flatten()
        };
        // No metainfo to compare: assume the worst. Treating it as identical
        // would share a path on a guess.
        let same = blob.map(|b| identical(bytes, &b)).unwrap_or(false);
        out.push(Claimant {
            info_hash: hash,
            identical: same,
            files,
        });
    }
    out
}

/// Files of an incoming torrent present on disk, named by no torrent, with
/// another name somewhere (a hardlink count above one).
///
/// A download that rewrote them would rewrite that other name too. With a
/// single link the file is only ever this path, and a re-add finding its own
/// data is the ordinary case: nothing to protect.
pub fn foreign_links(mine: &[(PathBuf, PathBuf, u64)], claimed: &HashSet<PathBuf>) -> Vec<PathBuf> {
    mine.iter()
        .filter(|(abs, _, _)| !claimed.contains(&path_key(abs)))
        .filter(|(abs, _, _)| abs.is_file() && crate::jobs::link_count(abs) > 1)
        .map(|(_, rel, _)| rel.clone())
        .collect()
}

// ---------------------------------------------------------------------------
// The proof
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn read_at(f: &std::fs::File, buf: &mut [u8], off: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    f.read_exact_at(buf, off)
}

#[cfg(windows)]
fn read_at(f: &std::fs::File, buf: &mut [u8], mut off: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    let mut done = 0usize;
    while done < buf.len() {
        let n = f.seek_read(&mut buf[done..], off)?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        done += n;
        off += n as u64;
    }
    Ok(())
}

/// Which of `candidates` (paths relative to the torrent root, as in
/// `meta.files`) hold exactly the bytes this torrent describes, read from
/// under `src_root`.
///
/// A file is proven when EVERY piece overlapping it verifies. A piece that
/// also covers a file outside `candidates` cannot be read from here and
/// counts as failed: the file it shares stays unproven and is downloaded,
/// which costs bytes and never correctness. Zero-length files hold nothing to
/// hash and are proven when present.
///
/// `verify(piece, data)` is the torrent's own check (SHA-1 for v1, the merkle
/// root for v2); None -- no hash table -- fails the piece.
#[cfg(test)]
pub fn prove(
    meta: &TorrentMeta,
    src_root: &Path,
    candidates: &HashSet<PathBuf>,
    verify: &(dyn Fn(u32, &[u8]) -> Option<bool> + Sync),
) -> HashSet<PathBuf> {
    prove_from(meta, src_root, candidates, false, verify)
}

/// `prove`, with `beside`: the files of the torrent that are not candidates
/// are read from `src_root` too, to complete a piece a candidate shares with
/// them. Only for a proof in place, where `src_root` is the torrent's own
/// root and those files are where the torrent will read them: a piece that
/// verifies proves every byte of it, the neighbour's included, and nothing is
/// written. Without it a video whose last piece holds the first bytes of its
/// `.nfo` could never be proven, however right both files were.
#[cfg(test)]
pub fn prove_from(
    meta: &TorrentMeta,
    src_root: &Path,
    candidates: &HashSet<PathBuf>,
    beside: bool,
    verify: &(dyn Fn(u32, &[u8]) -> Option<bool> + Sync),
) -> HashSet<PathBuf> {
    prove_detail(meta, src_root, candidates, beside, verify).0
}

/// `prove_from`, and with it the candidates that are not proven but whose
/// INTERIOR is: at least one piece lies wholly inside the file and every such
/// piece verifies. Only the pieces it shares with a neighbour -- the first and
/// the last -- are missing or wrong, and those are the ones a download writes
/// through the byte comparison of `TorrentState::guard_files`, which never
/// touches a byte of a file it cannot prove. A file with no piece of its own
/// (smaller than a piece) has no interior to vouch for it.
#[cfg(test)]
pub fn prove_detail(
    meta: &TorrentMeta,
    src_root: &Path,
    candidates: &HashSet<PathBuf>,
    beside: bool,
    verify: &(dyn Fn(u32, &[u8]) -> Option<bool> + Sync),
) -> (HashSet<PathBuf>, HashSet<PathBuf>) {
    let (proven, interior, _) = prove_pieces(meta, src_root, candidates, beside, verify);
    (proven, interior)
}

/// `prove_detail`, and with it every piece that was read from `src_root`
/// and verified: what the recheck after the proof need not read again
/// (`TorrentManager::recheck_knowing`).
pub fn prove_pieces(
    meta: &TorrentMeta,
    src_root: &Path,
    candidates: &HashSet<PathBuf>,
    beside: bool,
    verify: &(dyn Fn(u32, &[u8]) -> Option<bool> + Sync),
) -> (HashSet<PathBuf>, HashSet<PathBuf>, HashSet<u32>) {
    let plen = meta.piece_length as u64;
    let mut wanted: HashMap<PathBuf, (u32, u32)> = HashMap::new();
    let mut proven: HashSet<PathBuf> = HashSet::new();
    for (i, f) in meta.files.iter().enumerate() {
        let path = meta.disk_rel(i);
        if !candidates.contains(&path) {
            continue;
        }
        if f.length == 0 {
            if src_root.join(&path).is_file() {
                proven.insert(path);
            }
            continue;
        }
        if plen == 0 {
            continue;
        }
        let first = (f.offset / plen) as u32;
        let last = ((f.offset + f.length - 1) / plen) as u32;
        wanted.insert(path, (first, last));
    }
    let mut pieces: Vec<u32> = wanted.values().flat_map(|&(a, b)| a..=b).collect();
    pieces.sort_unstable();
    pieces.dedup();

    // Whether piece `p` reads whole from `src_root` and verifies. Each reader
    // keeps its own open files, and its own buffer from piece to piece.
    let piece_ok =
        |p: u32, open: &mut HashMap<PathBuf, Option<std::fs::File>>, data: &mut Vec<u8>| -> bool {
            let size = meta.piece_size(p);
            data.clear();
            data.reserve(size as usize);
            for op in meta.map_block(p, 0, size) {
                if op.pad {
                    data.resize(data.len() + op.length as usize, 0);
                    continue;
                }
                if !beside && !candidates.contains(&op.path) {
                    return false;
                }
                let file = open
                    .entry(op.path.clone())
                    .or_insert_with(|| std::fs::File::open(src_root.join(&op.path)).ok());
                let Some(file) = file.as_ref() else {
                    return false;
                };
                let at = data.len();
                data.resize(at + op.length as usize, 0);
                if read_at(file, &mut data[at..], op.file_offset).is_err() {
                    return false;
                }
            }
            verify(p, data) == Some(true)
        };
    // As many pieces in flight as a recheck of that disk has, taken in
    // order. One at a time left the disk idle between a read and the next:
    // the proof of a shared file ran at a fraction of the recheck after it.
    let disk = typhon_engine::torrent::disk_key(src_root);
    let width = typhon_engine::torrent::recheck_width_for(&disk).clamp(1, pieces.len().max(1));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let good: std::sync::Mutex<HashSet<u32>> = std::sync::Mutex::new(HashSet::new());
    std::thread::scope(|s| {
        for _ in 0..width {
            s.spawn(|| {
                let mut open: HashMap<PathBuf, Option<std::fs::File>> = HashMap::new();
                let mut data: Vec<u8> = Vec::new();
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(&p) = pieces.get(i) else { break };
                    if piece_ok(p, &mut open, &mut data) {
                        good.lock().unwrap_or_else(|e| e.into_inner()).insert(p);
                    }
                }
            });
        }
    });
    let good = good.into_inner().unwrap_or_else(|e| e.into_inner());
    let mut interior_ok: HashSet<PathBuf> = HashSet::new();
    for (path, (a, b)) in wanted {
        if (a..=b).all(|p| good.contains(&p)) {
            proven.insert(path);
            continue;
        }
        let Some(f) = meta
            .files
            .iter()
            .enumerate()
            .find(|(i, _)| meta.disk_rel(*i) == path)
            .map(|(_, f)| f)
        else {
            continue;
        };
        let (start, end) = (f.offset, f.offset + f.length);
        let mut own = (a..=b).filter(|p| {
            let at = *p as u64 * plen;
            at >= start && at + meta.piece_size(*p) as u64 <= end
        });
        let first_own = own.next();
        if first_own.is_some_and(|p| good.contains(&p)) && own.all(|p| good.contains(&p)) {
            interior_ok.insert(path);
        }
    }
    (proven, interior_ok, good)
}

/// Whether a file proven by its interior only is accepted. The comparison that
/// makes it safe tells a shared file by its link count, which only Unix gives
/// the engine; elsewhere a file that is not wholly proven keeps the old rule
/// (held in place, downloaded again when isolated), so that a restart, which
/// forgets what the proof job set, can never leave one to be written blind.
const INTERIOR_ONLY_OK: bool = cfg!(unix);

/// `interior` as the platform accepts it.
fn accepted_interior(interior: HashSet<PathBuf>, allowed: bool) -> HashSet<PathBuf> {
    if allowed {
        interior
    } else {
        HashSet::new()
    }
}

/// `prove_pieces` against a torrent the engine holds.
///
/// Checked against the SHA-1 table of `metainfo` -- the bytes the caller
/// already has in hand -- rather than through the engine, which loads its own
/// copy from the store and keeps it for the torrent's life. Only a v2-only
/// torrent, which has no SHA-1 table, goes through the engine's merkle check.
pub fn prove_torrent_detail(
    t: &TorrentState,
    metainfo: Option<&[u8]>,
    src_root: &Path,
    candidates: &HashSet<PathBuf>,
    beside: bool,
) -> (HashSet<PathBuf>, HashSet<PathBuf>, HashSet<u32>) {
    let table = metainfo.and_then(crate::dedup::pieces);
    let check = |p: u32, d: &[u8]| -> Option<bool> {
        match table {
            Some(tab) => {
                use sha1::{Digest, Sha1};
                let want = tab.get(p as usize * 20..p as usize * 20 + 20)?;
                Some(Sha1::digest(d).as_slice() == want)
            }
            None => t.verify_piece(p, d),
        }
    };
    prove_pieces(&t.meta, src_root, candidates, beside, &check)
}

/// The pieces of `good` that lie wholly in `files` (padding aside), sorted:
/// of what a proof read elsewhere, what the torrent's own files now hold,
/// since those are links to the very files it read.
fn pieces_within(meta: &TorrentMeta, good: &HashSet<u32>, files: &HashSet<PathBuf>) -> Vec<u32> {
    let mut v: Vec<u32> = good
        .iter()
        .copied()
        .filter(|&p| {
            meta.map_block(p, 0, meta.piece_size(p))
                .iter()
                .all(|op| op.pad || files.contains(&op.path))
        })
        .collect();
    v.sort_unstable();
    v
}

// ---------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------

/// One thing this module did, or let through, for the anomaly route.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Event {
    pub at: i64,
    pub engine: String,
    pub info_hash: String,
    pub name: String,
    /// `isolated`, `refused`, `shared` (legacy mode let it through),
    /// `held` (a proof failed: paused, nothing written), `proven`.
    pub action: String,
    pub detail: String,
}

const EVENTS_KEPT: usize = 500;

fn events() -> &'static Mutex<VecDeque<Event>> {
    static E: OnceLock<Mutex<VecDeque<Event>>> = OnceLock::new();
    E.get_or_init(|| Mutex::new(VecDeque::new()))
}

/// Log it and keep it for the anomaly route. In memory: a restart forgets the
/// list, the log line stays.
pub fn record(engine: &str, info_hash: &str, name: &str, action: &str, detail: String) {
    tracing::warn!(engine, hash = %info_hash, name, action, "path collision: {detail}");
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let mut g = events().lock().unwrap_or_else(|e| e.into_inner());
    if g.len() >= EVENTS_KEPT {
        g.pop_front();
    }
    g.push_back(Event {
        at,
        engine: engine.to_string(),
        info_hash: info_hash.to_string(),
        name: name.to_string(),
        action: action.to_string(),
        detail,
    });
}

/// What `record` kept, oldest first.
pub fn recent() -> Vec<Event> {
    events()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .cloned()
        .collect()
}

// ---------------------------------------------------------------------------
// The add
// ---------------------------------------------------------------------------

/// What `check_add` settled for an incoming torrent.
#[derive(Debug)]
pub struct AddPlan {
    /// Where it goes: the asked save path, or its own folder.
    pub save_path: String,
    /// Added paused whatever the caller asked, until `finish` has run.
    pub hold: bool,
    /// Isolated: files to prove from the original location and link in.
    pub isolate_from: Option<(PathBuf, HashSet<PathBuf>)>,
    /// Isolated: the files (below the root) no other torrent names. Those that
    /// are already on disk at their original path are proven with the others,
    /// and linked in only if they are.
    pub free: HashSet<PathBuf>,
    /// Where it asked, held until these files are proven in place.
    pub prove_in_place: Option<HashSet<PathBuf>>,
    pub note: Option<String>,
    /// Held until the engine holds the torrent: dropped at the end of the add.
    /// Never read; owning it is the point.
    pub _reservation: Reservation,
}

/// Check an incoming torrent against every torrent already held, before the
/// store or the engine hear of it.
// Every argument is a distinct input the caller already holds; a parameter struct would only move the list.
#[allow(clippy::too_many_arguments)]
pub fn check_add(
    state: &AppState,
    bytes: &[u8],
    meta: &TorrentMeta,
    hash: &str,
    engine_id: &str,
    save_path: &str,
    seed_mode: bool,
    mode: Mode,
) -> Result<AddPlan, String> {
    let save = Path::new(save_path);
    let top = meta.common_root();
    let reservation = reserve(&save.join(top.clone().unwrap_or_default()));

    let all = files_of(meta, save);
    let mine: Vec<(PathBuf, u64)> = all.iter().map(|(a, _, l)| (a.clone(), *l)).collect();
    let ih = meta.info_hash;
    // Its own copies in other engines read the same bytes by definition.
    let skip = move |o: &TorrentState| o.meta.info_hash == ih;
    let found = claimants(state, bytes, save, top.as_deref(), &mine, &skip);
    let ov = overlap(&mine, &found);
    let claimed: HashSet<PathBuf> = found
        .iter()
        .flat_map(|c| c.files.iter().map(|(p, _)| path_key(p)))
        .collect();
    let foreign = if ov.is_clear() {
        foreign_links(&all, &claimed)
    } else {
        Vec::new()
    };

    let mut plan = AddPlan {
        save_path: save_path.to_string(),
        hold: false,
        isolate_from: None,
        free: HashSet::new(),
        prove_in_place: None,
        note: None,
        _reservation: reservation,
    };
    let rel_of: HashMap<PathBuf, PathBuf> = all
        .iter()
        .map(|(a, r, _)| (path_key(a), r.clone()))
        .collect();
    match decide(&ov, &foreign, mode, seed_mode) {
        Decision::Proceed if ov.is_clear() => {}
        // skip_checking over same-size files of another torrent: a cross-seed
        // cut into other pieces, the usual case (thousands in a library that
        // uploads what it already seeds). Logged, not an anomaly: the caller
        // vouched for the bytes, and a size conflict never gets here.
        Decision::Proceed if seed_mode => {
            tracing::info!(
                engine = engine_id,
                hash,
                files = ov.unproven.len(),
                "path claim: skip_checking over files another torrent holds at the same size"
            );
        }
        Decision::Proceed => {
            record(engine_id, hash, &meta.name, "shared", format!(
                "legacy mode: {} file(s) named by {} other torrent(s) with other bytes, {} of another size; \
                 a recheck may overwrite them",
                ov.conflicts.len() + ov.unproven.len(),
                ov.with.len(),
                ov.conflicts.len()
            ));
        }
        Decision::ProveInPlace(rel) => {
            plan.hold = true;
            plan.note = Some(format!(
                "held until {} hardlinked file(s) are proven",
                rel.len()
            ));
            plan.prove_in_place = Some(rel.into_iter().collect());
        }
        Decision::Refuse(why) => {
            record(engine_id, hash, &meta.name, "refused", why.clone());
            return Err(why);
        }
        Decision::Isolate => {
            let to = isolated_save_path(save_path, &meta.name, hash);
            // The files worth proving are the ones another torrent holds at
            // the right size; a size conflict is a different file by
            // definition.
            let candidates: HashSet<PathBuf> = ov
                .unproven
                .iter()
                .filter_map(|p| rel_of.get(&path_key(p)).cloned())
                .collect();
            // Isolation is for the files another torrent holds; one nobody
            // names is this torrent's to reuse once proven, or it would
            // download a film that is already on the disk.
            plan.free = all
                .iter()
                .filter(|(a, _, _)| !claimed.contains(&path_key(a)))
                .map(|(_, r, _)| r.clone())
                .collect();
            record(
                engine_id,
                hash,
                &meta.name,
                "isolated",
                format!(
                    "{} file(s) already another torrent's ({} of another size), placed in {}",
                    ov.conflicts.len() + ov.unproven.len(),
                    ov.conflicts.len(),
                    to.display()
                ),
            );
            plan.save_path = to.to_string_lossy().into_owned();
            plan.hold = true;
            plan.note = Some(format!("isolated in {}", to.display()));
            plan.isolate_from = Some((root_of(meta, save), candidates));
        }
    }
    Ok(plan)
}

/// After the engine holds an isolated or held torrent: prove, link, recheck,
/// and release it if the caller wanted it running.
///
/// Runs on a thread of its own -- it reads gigabytes -- with the runtime
/// handle the engine's recheck needs. Under test it runs inline, so a test
/// sees the outcome when the add returns.
pub fn finish(
    state: &AppState,
    engine_id: &str,
    hash: &str,
    bytes: &[u8],
    plan: &AddPlan,
    resume: bool,
) {
    // Created held by the add (`add_torrent_bytes_held`): taken over here.
    let hold = crate::store::hex20(hash)
        .and_then(|ih| {
            state
                .engines
                .get(engine_id)
                .and_then(|e| e.manager.get(&ih))
        })
        .map(|t| t.adopt_proof_hold());
    let job = Job {
        follow: Follow::new(hash, hold.as_ref().map(|h| h.torrent())),
        _hold: hold,
        metainfo: Some(bytes.to_vec()),
        state: state.clone(),
        engine_id: engine_id.to_string(),
        hash: hash.to_string(),
        isolate_from: plan.isolate_from.clone(),
        free: plan.free.clone(),
        prove_in_place: plan.prove_in_place.clone(),
        resume,
        rt: tokio::runtime::Handle::try_current().ok(),
    };
    if inline_under_test() {
        job.run();
    } else {
        job.spawn_capped("pathclaim-proof");
    }
}

/// Under test a job runs inline, so a test sees the outcome when the add
/// returns, unless the test asked for the real threaded path on this thread.
fn inline_under_test() -> bool {
    #[cfg(test)]
    {
        !THREADED.with(|t| t.get())
    }
    #[cfg(not(test))]
    {
        false
    }
}

#[cfg(test)]
thread_local! {
    static THREADED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
/// Proofs reading right now, the most there were at once, and how many ended.
#[cfg(test)]
static PROOFS_NOW: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
static PROOFS_MAX: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
static PROOFS_DONE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Held by a test that runs proofs on the real threaded path: they all move
/// the counters above, which one of them counts.
#[cfg(test)]
static THREADED_PROOFS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// What a test does at the moment a proof of this torrent has read its files
/// and not yet used what it read, keyed by info hash: once.
#[cfg(test)]
type AfterRead = Mutex<HashMap<String, Box<dyn FnOnce() + Send>>>;
#[cfg(test)]
fn after_reads() -> &'static AfterRead {
    static A: OnceLock<AfterRead> = OnceLock::new();
    A.get_or_init(Default::default)
}
#[cfg(test)]
fn after_read(hash: &str) {
    let hook = after_reads()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(hash);
    if let Some(f) = hook {
        f();
    }
}

/// Hardlink `from` at `to`, creating its folders. Never replaces a file that
/// is already there; a failed link (another filesystem, permissions) leaves
/// the file to download.
fn link_into(from: &Path, to: &Path) -> bool {
    if to.exists() {
        return false;
    }
    if let Some(parent) = to.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::hard_link(from, to) {
        Ok(()) => true,
        Err(e) => {
            tracing::debug!(from = %from.display(), to = %to.display(), error = %e, "path claim: link failed, the file is fetched");
            false
        }
    }
}

/// Where a proof of torrent `hash` reads when it is proven in place: its own
/// root. `None` when the torrent is gone.
fn read_root_of(state: &AppState, engine_id: &str, hash: &str) -> Option<PathBuf> {
    let engine = state.engines.get(engine_id)?;
    let t = engine.manager.get(&crate::store::hex20(hash)?)?;
    let save_path = t.save_path.read().clone();
    Some(root_of(&t.meta, &save_path))
}

// ---------------------------------------------------------------------------
// A proof follows its torrent across an engine move
// ---------------------------------------------------------------------------

use typhon_engine::torrent::meta::ProofHold;

/// Where a move hands a proof its hold on the copy that adopted the torrent,
/// and which copy the proof is on. By copy, not by info hash: the same
/// torrent can be in two engines, each with its own proof, and a move of one
/// copy must not take the other's.
#[derive(Default)]
struct Slot {
    hold: Mutex<Option<ProofHold>>,
    on: Mutex<std::sync::Weak<TorrentState>>,
}

/// The proofs alive, by torrent. An entry is dropped with its job
/// (`Follow`'s `Drop`).
type Following = Mutex<HashMap<[u8; 20], Vec<std::sync::Weak<Slot>>>>;

fn following() -> &'static Following {
    static F: OnceLock<Following> = OnceLock::new();
    F.get_or_init(Default::default)
}

/// A job's entry in `following`.
struct Follow {
    ih: Option<[u8; 20]>,
    slot: Arc<Slot>,
}

impl Follow {
    /// The entry of a proof of `hash`, on the copy `on`.
    fn new(hash: &str, on: Option<&Arc<TorrentState>>) -> Self {
        let slot: Arc<Slot> = Arc::default();
        if let Some(t) = on {
            *slot.on.lock().unwrap_or_else(|e| e.into_inner()) = Arc::downgrade(t);
        }
        let ih = crate::store::hex20(hash);
        if let Some(ih) = ih {
            let mut f = following().lock().unwrap_or_else(|e| e.into_inner());
            let v = f.entry(ih).or_default();
            v.retain(|w| w.strong_count() > 0);
            v.push(Arc::downgrade(&slot));
        }
        Self { ih, slot }
    }

    /// The hold a move handed over since the last look, if any.
    fn take(&self) -> Option<ProofHold> {
        self.slot
            .hold
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    /// The job has done its last step, whichever way it ends: it leaves
    /// `following`, unless a move handed it a hold meanwhile, which is
    /// returned. Under the lock `hand_over` takes, so a move finds either this
    /// job still there to follow it, or no job at all, and then checks the
    /// copy itself. Called by the normal end (`recheck_and_release`) and, for
    /// every other way out, by `Job`'s `Drop`.
    fn close(&mut self) -> Option<ProofHold> {
        let ih = self.ih?;
        let mut f = following().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(h) = self.take() {
            return Some(h);
        }
        if let Some(v) = f.get_mut(&ih) {
            let me = Arc::as_ptr(&self.slot);
            v.retain(|w| w.strong_count() > 0 && w.as_ptr() != me);
            if v.is_empty() {
                f.remove(&ih);
            }
        }
        self.ih = None;
        None
    }
}

impl Drop for Follow {
    fn drop(&mut self) {
        let Some(ih) = self.ih else { return };
        let mut f = following().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(v) = f.get_mut(&ih) {
            let me = Arc::as_ptr(&self.slot);
            v.retain(|w| w.strong_count() > 0 && w.as_ptr() != me);
            if v.is_empty() {
                f.remove(&ih);
            }
        }
    }
}

/// Hand every proof of the copy `from` still alive a hold on `to`, the copy an
/// engine move has just made of it, so that the proof runs and ends there: it
/// proves, links, guards, rechecks and releases the torrent where it now lives.
///
/// A proof is tied to the copy it was planned on. Moved before its turn --
/// a proof can wait hours behind a selection recheck -- the torrent was gone
/// from that engine when the turn came, the proof did nothing, and the copy
/// that landed stayed stopped at 0 %, never checked and never started. The
/// copy holds the hold from now, so it reads as a check waiting for its
/// turn, not as stopped, and a stop asked of it calls the proof off.
///
/// Called by a move between engines after the target adopted the torrent
/// and before the source lets it go, and by its rollback with the copy put
/// back. Returns how many proofs were handed over.
pub fn hand_over(from: &Arc<TorrentState>, to: &Arc<TorrentState>) -> usize {
    let ih = from.info_hash;
    let mut f = following().lock().unwrap_or_else(|e| e.into_inner());
    let Some(v) = f.get_mut(&ih) else { return 0 };
    v.retain(|w| w.strong_count() > 0);
    let mut n = 0;
    for slot in v.iter().filter_map(|w| w.upgrade()) {
        let mut on = slot.on.lock().unwrap_or_else(|e| e.into_inner());
        if !on.upgrade().is_some_and(|t| Arc::ptr_eq(&t, from)) {
            continue;
        }
        // On `to` from now: a second move, before the proof has looked,
        // finds it there.
        *on = Arc::downgrade(to);
        // A hold handed earlier and not taken yet is replaced, and ends.
        *slot.hold.lock().unwrap_or_else(|e| e.into_inner()) = Some(to.hold_for_proof());
        n += 1;
    }
    if v.is_empty() {
        f.remove(&ih);
    }
    n
}

/// Every way out of a job closes it (`Follow::close`). A move that handed a
/// hold over to a proof leaving early -- the torrent not found where the
/// proof looked, a stop on the copy it left -- left the copy that landed
/// stopped at 0 % with nobody to check it: it is proven again where it
/// landed, unless a stop asked of that copy has called this off.
impl Drop for Job {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        let Some(hold) = self.follow.close() else {
            return;
        };
        if hold.cancelled() {
            return;
        }
        let Some(ih) = crate::store::hex20(&self.hash) else {
            return;
        };
        self.adopt(hold);
        self.prove_again_where_it_landed(&ih);
    }
}

struct Job {
    metainfo: Option<Vec<u8>>,
    state: AppState,
    engine_id: String,
    hash: String,
    isolate_from: Option<(PathBuf, HashSet<PathBuf>)>,
    free: HashSet<PathBuf>,
    prove_in_place: Option<HashSet<PathBuf>>,
    resume: bool,
    rt: Option<tokio::runtime::Handle>,
    /// The torrent reads as checking for as long as the job lives, and no
    /// longer: dropped with it on every way out, a panic included. `None`
    /// when the torrent is gone. Replaced when a move hands over the hold
    /// on the copy it made (`follow`).
    _hold: Option<ProofHold>,
    /// Where such a hold arrives (`hand_over`).
    follow: Follow,
}

impl Job {
    /// `run`, once a slot of the recheck limit is free.
    ///
    /// A proof reads every file it shares back from disk, as a recheck does;
    /// a bulk add (cross-seed injection, a client import) used to start one
    /// such read per torrent at once. The slot is the recheck semaphore's own,
    /// so proofs and rechecks together stay within `recheck_torrents` when it
    /// caps them, and within one per disk always.
    /// No deadlock: `run` only *starts* the recheck (`manager.recheck` spawns
    /// a task and returns), it never waits for it, so the slot is back before
    /// that task needs one. The wait is on this thread, off the runtime, and
    /// the torrent reads as checking meanwhile (`_hold`).
    ///
    /// The wait is a task, not a thread. One thread parked per proof waiting
    /// for its turn put a selection recheck of 19 000 torrents at hundreds of
    /// threads and climbing; a waiting task costs next to nothing. Only the
    /// proof itself, which reads files, runs on the blocking pool, so there
    /// are as many such threads as proofs reading -- one per disk at most.
    /// Without a runtime (a caller outside one), it runs at once on a thread
    /// of its own, uncapped, as before.
    fn spawn_capped(self, name: &str) {
        match self.rt.clone() {
            Some(rt) => {
                rt.spawn(self.run_queued());
            }
            None => {
                let _ = std::thread::Builder::new()
                    .name(name.to_string())
                    .spawn(move || self.run());
            }
        }
    }

    /// Wait for the disk, then for a slot of the limit, then prove.
    async fn run_queued(mut self) {
        self.follow();
        // The torrent shows waiting for its check, not checking, until the
        // proof has its turn.
        let mut waiting = self._hold.as_ref().map(|h| h.waiting());
        // Where it reads, off the runtime: a stat on a slow drive blocks.
        let key = {
            let job_state = (
                self.state.clone(),
                self.engine_id.clone(),
                self.hash.clone(),
            );
            let isolate = self.isolate_from.as_ref().map(|(r, _)| r.clone());
            tokio::task::spawn_blocking(move || {
                let root = match isolate {
                    Some(r) => Some(r),
                    None => read_root_of(&job_state.0, &job_state.1, &job_state.2),
                };
                root.map(|r| typhon_engine::torrent::disk_key(&r))
            })
            .await
            .ok()
            .flatten()
        };
        let Some(key) = key else {
            return; // the torrent is gone: `run` would do nothing either
        };
        // The disk first, as a recheck takes it: two proofs, or a proof and
        // a recheck, reading one hard drive at once made it seek between
        // them for every read. Taken before the slot of the limit, so a proof
        // waiting for a busy disk does not hold a slot another disk could use.
        let disk = match typhon_engine::torrent::try_disk_slot(&key) {
            Some(p) => p,
            None => {
                tracing::debug!(
                    engine = %self.engine_id,
                    hash = %self.hash,
                    "path claim: proof waiting for its disk, another check is reading it"
                );
                typhon_engine::torrent::disk_slot(&key).await
            }
        };
        // Moved meanwhile: the copy that adopted it is the one waiting now.
        if self.follow() {
            waiting = self._hold.as_ref().map(|h| h.waiting());
        }
        if self.cancelled() {
            return;
        }
        let slot = match typhon_engine::torrent::try_recheck_slot() {
            Some(p) => p,
            None => {
                tracing::info!(
                    engine = %self.engine_id,
                    hash = %self.hash,
                    "path claim: proof waiting for its turn, as many files are being read as \
                     checks may run at once"
                );
                typhon_engine::torrent::recheck_slot().await
            }
        };
        if self.cancelled() {
            return;
        }
        drop(waiting);
        let _ = tokio::task::spawn_blocking(move || {
            let _turn = (disk, slot);
            #[cfg(test)]
            {
                use std::sync::atomic::Ordering::SeqCst;
                let now = PROOFS_NOW.fetch_add(1, SeqCst) + 1;
                PROOFS_MAX.fetch_max(now, SeqCst);
                // Long enough for every proof the test started to overlap.
                std::thread::sleep(Duration::from_millis(200));
                self.run();
                PROOFS_NOW.fetch_sub(1, SeqCst);
                PROOFS_DONE.fetch_add(1, SeqCst);
            }
            #[cfg(not(test))]
            self.run();
        })
        .await;
    }

    /// A stop the user asked for has called this proof off since it was
    /// planned (`TorrentManager::cancel_check`). The torrent stays as the stop
    /// left it: nothing proven, linked, rechecked or started.
    fn cancelled(&mut self) -> bool {
        // A stop asked of the copy a move made is the one to obey.
        self.follow();
        let off = self._hold.as_ref().is_some_and(|h| h.cancelled());
        if off {
            tracing::info!(
                engine = %self.engine_id,
                hash = %self.hash,
                "path claim: proof called off by a stop"
            );
        }
        off
    }

    /// Take over the hold a move handed this proof, if one came, and follow
    /// the torrent to the engine that holds that copy. True when it did.
    fn follow(&mut self) -> bool {
        match self.follow.take() {
            Some(hold) => {
                self.adopt(hold);
                true
            }
            None => false,
        }
    }

    /// Hold the copy `hold` is on, and work on the engine that holds it.
    fn adopt(&mut self, hold: ProofHold) {
        let t = hold.torrent().clone();
        if let Some(e) = self.state.engines.engines().iter().find(|e| {
            e.manager
                .get(&t.info_hash)
                .is_some_and(|held| Arc::ptr_eq(&held, &t))
        }) {
            self.engine_id = e.id.clone();
        }
        tracing::info!(
            engine = %self.engine_id,
            hash = %self.hash,
            "path claim: proof follows its torrent to the engine that adopted it"
        );
        self._hold = Some(hold);
    }

    /// The copy this proof's torrent now is, proven again there by a proof
    /// of its own (`guarded_recheck`): for a move that came after this one
    /// had guarded the files of the copy it left.
    fn prove_again_where_it_landed(&mut self, ih: &[u8; 20]) {
        let Some(t) = self
            .state
            .engines
            .get(&self.engine_id)
            .and_then(|e| e.manager.get(ih))
        else {
            return;
        };
        // Ours ends first, or the new proof takes this one for itself.
        self._hold = None;
        let _ = guarded_recheck_then(&self.state, &self.engine_id, &t, self.resume);
    }

    /// After a move during the read: the copy to finish on,
    /// when that copy reads its files where the proof read them. When it does
    /// not, what was proven is about files that are no longer its own: the
    /// proof gives way to a new one, planned on the copy (`guarded_recheck`).
    fn moved_to(&mut self, root: &Path) -> Option<Arc<TorrentState>> {
        let ih = crate::store::hex20(&self.hash)?;
        let manager = self.state.engines.get(&self.engine_id)?.manager.clone();
        let t = manager.get(&ih)?;
        if root_of(&t.meta, &t.save_path.read().clone()) == root {
            return Some(t);
        }
        tracing::warn!(
            engine = %self.engine_id,
            hash = %self.hash,
            "path claim: torrent moved to other files while proven; proving it again there"
        );
        // Ours ends first, or the new proof takes this one for itself.
        self._hold = None;
        let _ = guarded_recheck_then(&self.state, &self.engine_id, &t, self.resume);
        None
    }

    fn run(mut self) {
        if self.cancelled() {
            return;
        }
        let Some(manager) = self
            .state
            .engines
            .get(&self.engine_id)
            .map(|e| e.manager.clone())
        else {
            return;
        };
        let Some(ih) = crate::store::hex20(&self.hash) else {
            return;
        };
        let Some(mut t) = manager.get(&ih) else {
            return;
        };
        let name = t.meta.name.clone();
        let root = root_of(&t.meta, &t.save_path.read().clone());

        if let Some((src_root, candidates)) = self.isolate_from.clone() {
            let (src_root, candidates) = (&src_root, &candidates);
            // A file no torrent names is a candidate too, once it is a file
            // this torrent could really own: regular (a symlink or a folder is
            // not something to link), of the size it declares (another release
            // or a truncated copy is not its file), and with no other name (a
            // library copy, whose inode a download would rewrite or grow).
            let declared: HashMap<PathBuf, u64> = files_of(&t.meta, &root)
                .into_iter()
                .map(|(_, rel, len)| (rel, len))
                .collect();
            let free_set = self.free.clone();
            let mut free: Vec<&PathBuf> = free_set.iter().collect();
            free.sort();
            let mut own: Vec<(PathBuf, &PathBuf)> = Vec::new();
            for rel in free {
                let from = src_root.join(rel);
                let regular_of_declared_size = std::fs::symlink_metadata(&from)
                    .map(|m| {
                        m.file_type().is_file()
                            && Some(&m.len()) == declared.get(rel).as_ref().copied()
                    })
                    .unwrap_or(false);
                if regular_of_declared_size && crate::jobs::link_count(&from) <= 1 {
                    own.push((from, rel));
                }
            }
            // One proof, one read, for both kinds: the files another torrent
            // names at the same size and the free ones, linked on the same
            // terms. One whose interior fails (a leftover of zeros, a
            // truncated copy completed with zeros) is not linked: it is
            // downloaded into B's own folder and the original is never
            // written. The permit of the proof is the one `run_queued` took
            // for the whole job.
            let mut to_prove: HashSet<PathBuf> = candidates.clone();
            to_prove.extend(own.iter().map(|(_, rel)| (*rel).clone()));
            let (proven, interior, good) =
                prove_torrent_detail(&t, self.metainfo.as_deref(), src_root, &to_prove, false);
            #[cfg(test)]
            after_read(&self.hash);
            let interior = accepted_interior(interior, INTERIOR_ONLY_OK);
            // Moved while it read: what follows is the adopting copy's.
            if self.follow() {
                match self.moved_to(&root) {
                    Some(moved) => t = moved,
                    None => return,
                }
            }
            // A file only its interior proves is linked too, although its
            // edge pieces (shared with a file this torrent does not have,
            // another .nfo there) are not proven: they are written through the
            // byte comparison, which never changes a byte of the linked file,
            // so the disk cost stays that of the files that really differ.
            // An edge piece the linked file does not hold refuses the piece
            // and parks B for a colliding file; a free one is given up instead
            // and downloaded (`FreeLinks`, below).
            let is_proven = |rel: &PathBuf| proven.contains(rel) || interior.contains(rel);
            let mut linked = 0usize;
            let mut shared: HashSet<PathBuf> = HashSet::new();
            for rel in proven.iter().chain(&interior) {
                if candidates.contains(rel) && link_into(&src_root.join(rel), &root.join(rel)) {
                    linked += 1;
                    shared.insert(rel.clone());
                }
            }
            // Free files proven: linked after the proof, so a restart during
            // it leaves nothing; and not if a torrent named the path since the
            // plan was made -- the proof may have waited a long time for its
            // slot, and a torrent added meanwhile does not see this one.
            let mut free_linked = 0usize;
            let mut free_links: HashSet<PathBuf> = HashSet::new();
            let own_total = own.len();
            let own: Vec<(PathBuf, &PathBuf)> =
                own.into_iter().filter(|(_, rel)| is_proven(rel)).collect();
            if !own.is_empty() {
                let mine: Vec<(PathBuf, u64)> = own.iter().map(|(f, _)| (f.clone(), 0)).collect();
                let me = t.meta.info_hash;
                let skip = move |o: &TorrentState| o.meta.info_hash == me;
                let top = t.meta.common_root();
                let named: HashSet<PathBuf> =
                    claimants(&self.state, &[], src_root, top.as_deref(), &mine, &skip)
                        .iter()
                        .flat_map(|c| c.files.iter().map(|(p, _)| path_key(p)))
                        .collect();
                for (from, rel) in own {
                    if !named.contains(&path_key(&from)) && link_into(&from, &root.join(rel)) {
                        free_linked += 1;
                        shared.insert(rel.clone());
                        free_links.insert(rel.clone());
                    }
                }
            }
            // Guarded like the others; and, being nobody's but this
            // torrent's, given up rather than refused when a piece it fetches
            // shows that one is not its file after all (`FreeLinks`).
            t.set_free_links(root.clone(), free_links);
            // What the proof read and verified, through the links now in the
            // torrent's own folder: not read a second time by the recheck.
            let known = pieces_within(&t.meta, &good, &shared);
            t.guard_files(shared);
            if !candidates.is_empty() || own_total > 0 {
                record(
                    &self.engine_id,
                    &self.hash,
                    &name,
                    "proven",
                    format!(
                        "{} of {} same-size file(s) linked, every piece of their own verified, {} \
                         to download; {} of {} file(s) of its own on disk linked on the same proof, \
                         {} not, to download",
                        linked,
                        candidates.len(),
                        candidates.len() - linked,
                        free_linked,
                        own_total,
                        own_total - free_linked
                    ),
                );
            }
            self.recheck_and_release(&ih, known);
            return;
        }

        if let Some(files) = self.prove_in_place.clone() {
            let files = &files;
            let (proven, interior, good) =
                prove_torrent_detail(&t, self.metainfo.as_deref(), &root, files, true);
            #[cfg(test)]
            after_read(&self.hash);
            let interior = accepted_interior(interior, INTERIOR_ONLY_OK);
            if self.follow() {
                match self.moved_to(&root) {
                    Some(moved) => t = moved,
                    None => return,
                }
            }
            // A file whose every piece of its own verifies and whose only
            // missing pieces are the ones it shares with a neighbour is not a
            // reason to hold: those pieces are written through a byte
            // comparison that never changes a byte of a file it cannot prove.
            let bad: Vec<&PathBuf> = files
                .iter()
                .filter(|f| !proven.contains(*f) && !interior.contains(*f))
                .collect();
            // Held or released, nothing writes into these files but through
            // the comparison.
            t.guard_files(files.clone());
            if bad.is_empty() {
                // Read in place, from the torrent's own files: every piece
                // that verified is one the recheck need not read again.
                let mut known: Vec<u32> = good.into_iter().collect();
                known.sort_unstable();
                self.recheck_and_release(&ih, known);
            } else {
                let mut bad = bad;
                bad.sort();
                // Every file of the torrent that is not at its expected place,
                // not only the ones that are guarded: a video loose in the
                // parent folder is not named by anyone and is just as absent.
                let gone = t.files_not_on_disk();
                let mismatching: Vec<&&PathBuf> =
                    bad.iter().filter(|f| root.join(f).exists()).collect();
                let first = gone
                    .first()
                    .or(mismatching.first().map(|f| **f))
                    .map(|f| f.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_default();
                let msg = format!(
                    "{} file(s) are missing or cannot be proven to be this torrent's ({} not on \
                     disk, {} not matching; first: {first}); some are named by another torrent or \
                     hardlinked elsewhere, so it is held paused rather than overwrite them. Put \
                     the right bytes there or free the file from the other torrent or link, then \
                     recheck",
                    gone.len() + mismatching.len(),
                    gone.len(),
                    mismatching.len(),
                );
                t.mark_write_error(&msg);
                // A torrent already in error keeps its first message there;
                // a hold that is renewed after the user changed the disk must
                // say what is wrong now, not what was wrong before.
                if let Ok(mut said) = t.error_msg.lock() {
                    *said = msg.clone();
                }
                record(&self.engine_id, &self.hash, &name, "held", msg);
            }
        }
    }

    fn recheck_and_release(&mut self, ih: &[u8; 20], known: Vec<u32>) {
        let moved = self.follow();
        // Stopped while it proved: no recheck, and above all no start.
        if self.cancelled() {
            return;
        }
        let Some(manager) = self
            .state
            .engines
            .get(&self.engine_id)
            .map(|e| e.manager.clone())
        else {
            return;
        };
        if moved {
            // Moved after its files were guarded on the copy it left: the
            // copy that landed has no guard yet, and is proven again rather
            // than released unguarded.
            self.prove_again_where_it_landed(ih);
            return;
        }
        let _enter = self.rt.as_ref().map(|h| h.enter());
        if self.rt.is_some() {
            let _ = manager.recheck_knowing(ih, known);
        }
        if self.resume {
            {
                let store = self.state.store.lock().unwrap_or_else(|e| e.into_inner());
                crate::store::log_store(
                    "set_paused",
                    store.set_paused(&self.hash, &self.engine_id, false),
                );
            }
            let _ = manager.start_torrent(ih);
        }
        // Moved while it was released here: the check and the start went to
        // the copy that left. Its guard did too, so the copy that landed is
        // proven again.
        if let Some(hold) = self.follow.close() {
            self.adopt(hold);
            self.prove_again_where_it_landed(ih);
        }
    }
}

// ---------------------------------------------------------------------------
// Rechecks of torrents already held
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// The claim probe of the write path
// ---------------------------------------------------------------------------

/// How long the roots index is trusted before it is built again. Between two
/// builds the torrents placed since are read from the managers' own log.
const ROOTS_TTL: Duration = Duration::from_secs(60);

/// Where every torrent of the engines sits, to answer "does another torrent
/// name this file" without listing a folder of the store.
///
/// Two torrents can name one file only if their roots (the folder, or the file
/// for a single-file torrent, that every path starts with) lie on one chain:
/// equal, or one below the other, as a single episode saved in the folder of
/// its season pack. A single file has no descendants: its root is its own path.
/// A torrent whose files no longer share a folder has one root per top-level
/// name it uses, not its save path. So a torrent is found by
/// - the roots that are an ancestor of one of its own, itself included: every
///   torrent is indexed by its roots (`by_root`, sorted, searched by key);
/// - the torrents saved in one of its roots or below it: every torrent is also
///   indexed by its save path and by each folder above it (`by_dir`, sorted,
///   searched by key), so "saved in or below this root" is one search and no
///   save path is ever walked, however many the store holds (a million, almost
///   all distinct, in production).
///
/// Built on demand from what the engines hold in memory, one pass, and again
/// after `ROOTS_TTL`. Memory is about 12 bytes per root, 12 bytes per folder
/// of each save path (5 to 6 deep in production) and 21 bytes per torrent:
/// measured on the save paths of a store of 1.04 million torrents, see the
/// `roots_index_cost_at_production_scale` bench for the figures. Folders are
/// held by hash: a collision adds a candidate, which the check on its files
/// (`claim_of`) drops, and never hides one.
/// Between builds it is kept true by the managers' placement logs
/// (`TorrentManager::placed_since`): the few torrents added or moved since are
/// looked at directly, so a torrent injected a second ago is seen, and no
/// listing of the store is ever needed. A log that no longer reaches back
/// forces a build; one that still does not (65 536 placements during one build)
/// makes the probe look at every torrent in memory.
#[derive(Default)]
struct SharedRoots {
    built: Option<Instant>,
    /// `TorrentManager::placements` of each engine, read before the pass.
    marks: Vec<u64>,
    /// (engine, torrent) by slot.
    slots: Vec<(u8, [u8; 20])>,
    /// (root key, slot), sorted.
    by_root: Vec<Hit>,
    /// (key of the save path or of a folder above it, slot), sorted.
    by_dir: Vec<Hit>,
}

/// A key and the slot of a torrent, 12 bytes (a tuple would take 16).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(C, packed)]
struct Hit {
    key: u64,
    slot: u32,
}

/// The slots of `v` (sorted by key) that carry `key`.
fn slots_of(v: &[Hit], key: u64) -> impl Iterator<Item = u32> + '_ {
    let from = v.partition_point(|h| {
        let k = h.key;
        k < key
    });
    v[from..]
        .iter()
        .take_while(move |h| {
            let k = h.key;
            k == key
        })
        .map(|h| h.slot)
}

fn lower(p: &Path) -> PathBuf {
    PathBuf::from(path_key(p).to_string_lossy().to_lowercase())
}

/// The key of a path already lowercased by `lower`.
fn hash_lowered(p: &Path) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    p.hash(&mut h);
    h.finish()
}

fn path_hash(p: &Path) -> u64 {
    hash_lowered(&lower(p))
}

/// The roots of `t`: its folder (or file) below the save path, or for a torrent
/// whose files share none, each top-level name its files sit under.
fn roots_of_torrent(t: &TorrentState) -> Vec<PathBuf> {
    let save = t.save_path.read().clone();
    if let Some(top) = t.meta.common_root() {
        return vec![save.join(top)];
    }
    let mut tops: Vec<PathBuf> = t
        .meta
        .disk_rels()
        .iter()
        .filter_map(|r| r.components().next())
        .map(|c| save.join(c.as_os_str()))
        .collect();
    tops.sort();
    tops.dedup();
    if tops.is_empty() {
        tops.push(save);
    }
    tops
}

impl SharedRoots {
    fn build(state: &AppState) -> Self {
        let engines = state.engines.engines();
        let marks = engines.iter().map(|e| e.manager.placements()).collect();
        let expected = engines.iter().map(|e| e.manager.len()).sum();
        Self::from_rows(
            marks,
            expected,
            engines.iter().enumerate().flat_map(|(i, e)| {
                e.manager.all().into_iter().map(move |t| {
                    let save = t.save_path.read().clone();
                    (i as u8, t.info_hash, save, roots_of_torrent(&t))
                })
            }),
        )
    }

    /// The index over `rows`: (engine, torrent, save path, roots), one pass.
    fn from_rows(
        marks: Vec<u64>,
        expected: usize,
        rows: impl Iterator<Item = (u8, [u8; 20], PathBuf, Vec<PathBuf>)>,
    ) -> Self {
        let mut out = SharedRoots {
            marks,
            ..Default::default()
        };
        out.slots.reserve(expected);
        out.by_root.reserve(expected);
        out.by_dir.reserve(expected.saturating_mul(8));
        for (engine, ih, save, roots) in rows {
            let slot = out.slots.len() as u32;
            out.slots.push((engine, ih));
            for r in roots {
                out.by_root.push(Hit {
                    key: path_hash(&r),
                    slot,
                });
            }
            let save = lower(&save);
            for a in save.ancestors() {
                out.by_dir.push(Hit {
                    key: hash_lowered(a),
                    slot,
                });
            }
        }
        out.by_root.sort_unstable();
        out.by_dir.sort_unstable();
        out.slots.shrink_to_fit();
        out.by_root.shrink_to_fit();
        out.by_dir.shrink_to_fit();
        out.built = Some(Instant::now());
        out
    }

    /// The torrents of the index that may name a file of `t`.
    fn candidates(&self, state: &AppState, t: &TorrentState) -> Vec<Arc<TorrentState>> {
        let slots = self.slots_for(roots_of_torrent(t));
        let engines = state.engines.engines();
        slots
            .into_iter()
            .filter_map(|s| self.slots.get(s as usize))
            .filter_map(|(i, ih)| engines.get(*i as usize).and_then(|e| e.manager.get(ih)))
            .collect()
    }

    /// The slots of the torrents that lie on one chain with one of `roots`.
    fn slots_for(&self, roots: Vec<PathBuf>) -> Vec<u32> {
        let mut slots: Vec<u32> = Vec::new();
        for root in roots {
            let mine = lower(&root);
            for a in mine.ancestors() {
                slots.extend(slots_of(&self.by_root, hash_lowered(a)));
            }
            slots.extend(slots_of(&self.by_dir, hash_lowered(&mine)));
        }
        slots.sort_unstable();
        slots.dedup();
        slots
    }
}

/// The index, built again if it is older than `ROOTS_TTL` (or `force`).
fn current_index(
    state: &AppState,
    roots: &Mutex<Arc<SharedRoots>>,
    build: &Mutex<()>,
    force: bool,
) -> Arc<SharedRoots> {
    let ok = |g: &Arc<SharedRoots>| g.built.is_some_and(|b| b.elapsed() < ROOTS_TTL);
    let cur = roots.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if !force && ok(&cur) {
        return cur;
    }
    // One build at a time, and not under the lock the others read it through:
    // a storm of resumed torrents builds it once.
    let _one = build.lock().unwrap_or_else(|e| e.into_inner());
    let now = roots.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if !Arc::ptr_eq(&now, &cur) && ok(&now) {
        return now;
    }
    let built = Arc::new(SharedRoots::build(state));
    *roots.lock().unwrap_or_else(|e| e.into_inner()) = built.clone();
    built
}

/// The torrents that may name a file of `t`: those of the index and those the
/// managers placed since it was built.
fn claim_candidates(
    state: &AppState,
    t: &TorrentState,
    roots: &Mutex<Arc<SharedRoots>>,
    build: &Mutex<()>,
) -> Vec<Arc<TorrentState>> {
    let engines = state.engines.engines();
    let mut force = false;
    loop {
        let idx = current_index(state, roots, build, force);
        let mut out = idx.candidates(state, t);
        let mut complete = true;
        let mut seen: HashSet<[u8; 20]> = out.iter().map(|o| o.info_hash).collect();
        for (i, e) in engines.iter().enumerate() {
            match idx.marks.get(i).and_then(|m| e.manager.placed_since(*m)) {
                Some(placed) => {
                    for ih in placed {
                        if seen.insert(ih) {
                            out.extend(e.manager.get(&ih));
                        }
                    }
                }
                None => complete = false,
            }
        }
        if complete {
            out.retain(|o| o.info_hash != t.info_hash);
            return out;
        }
        if force {
            // The log fell behind even a build just made: every torrent in
            // memory is a candidate (the check on its files is in memory too).
            return engines
                .iter()
                .flat_map(|e| e.manager.all())
                .filter(|o| o.info_hash != t.info_hash)
                .collect();
        }
        force = true;
    }
}

/// `protected_files` through the index: no folder of the store is listed, and
/// the store is read only for the metainfo of `t` and of each claimant
/// (`.torrent` blobs, by primary key).
fn protected_files_indexed(
    state: &AppState,
    t: &TorrentState,
    roots: &Mutex<Arc<SharedRoots>>,
    build: &Mutex<()>,
) -> HashSet<PathBuf> {
    let hash = typhon_engine::torrent::hex_encode(&t.meta.info_hash);
    let Some(bytes) = ({
        let store = state.store.lock().unwrap_or_else(|e| e.into_inner());
        store.torrent_blob(&hash).ok().flatten()
    }) else {
        return HashSet::new();
    };
    let save = t.save_path.read().clone();
    let all = files_of(&t.meta, &save);
    let mine: Vec<(PathBuf, u64)> = all.iter().map(|(a, _, l)| (a.clone(), *l)).collect();
    let keys: HashSet<PathBuf> = mine.iter().map(|(p, _)| path_key(p)).collect();
    let top = t.meta.common_root();
    let ih = t.meta.info_hash;
    let skip = move |o: &TorrentState| o.meta.info_hash == ih;
    #[allow(clippy::type_complexity)]
    let hits: Vec<(Arc<TorrentState>, Vec<(PathBuf, u64)>)> =
        claim_candidates(state, t, roots, build)
            .into_iter()
            .filter_map(|o| {
                crate::jobsrun::claim_of(&o, &save, top.as_deref(), &keys, &skip).map(|h| (o, h))
            })
            .collect();
    let found = claimants_from(state, &bytes, hits);
    guarded_from(&all, &mine, &found, false)
}

/// Tell every engine's disk how to find the files other torrents name, so a
/// piece is compared with the disk before it is written into one -- whatever
/// the process has or has not proven since it started.
///
/// Cost of one answer: a lookup per ancestor folder in the index, a prefix test
/// against the distinct save paths, a look at the torrents placed since the
/// index was built, one metainfo read for the torrent and one for each torrent
/// found to share a file; no row of the store is listed, whatever the arrivals.
pub fn install_claim_probe(state: &AppState) {
    let roots = Arc::new(Mutex::new(Arc::new(SharedRoots::default())));
    let build = Arc::new(Mutex::new(()));
    for e in state.engines.engines() {
        let (st, roots, build) = (state.clone(), roots.clone(), build.clone());
        e.disk.set_claim_probe(Arc::new(move |ih| {
            st.engines
                .engines()
                .iter()
                .find_map(|e| e.manager.get(ih))
                .map(|t| protected_files_indexed(&st, &t, &roots, &build))
                .unwrap_or_default()
        }));
    }
}

/// The files of `t` (relative to its root) that another torrent names with
/// other bytes.
pub fn protected_files(state: &AppState, t: &TorrentState) -> HashSet<PathBuf> {
    guarded_files(state, t, false)
}

/// `protected_files`, plus -- with `links` -- the files on disk no torrent
/// names that have another name somewhere (an *arr library's hardlink): the
/// same set an add proves before it lets the torrent write.
fn guarded_files(state: &AppState, t: &TorrentState, links: bool) -> HashSet<PathBuf> {
    let hash = typhon_engine::torrent::hex_encode(&t.meta.info_hash);
    let Some(bytes) = ({
        let store = state.store.lock().unwrap_or_else(|e| e.into_inner());
        store.torrent_blob(&hash).ok().flatten()
    }) else {
        return HashSet::new();
    };
    let save = t.save_path.read().clone();
    let all = files_of(&t.meta, &save);
    let mine: Vec<(PathBuf, u64)> = all.iter().map(|(a, _, l)| (a.clone(), *l)).collect();
    let top = t.meta.common_root();
    let ih = t.meta.info_hash;
    let skip = move |o: &TorrentState| o.meta.info_hash == ih;
    let found = claimants(state, &bytes, &save, top.as_deref(), &mine, &skip);
    guarded_from(&all, &mine, &found, links)
}

/// `guarded_files` from the claimants already found.
fn guarded_from(
    all: &[(PathBuf, PathBuf, u64)],
    mine: &[(PathBuf, u64)],
    found: &[Claimant],
    links: bool,
) -> HashSet<PathBuf> {
    let ov = overlap(mine, found);
    let rel_of: HashMap<PathBuf, PathBuf> = all
        .iter()
        .map(|(a, r, _)| (path_key(a), r.clone()))
        .collect();
    let mut out: HashSet<PathBuf> = ov
        .conflicts
        .iter()
        .chain(&ov.unproven)
        .filter_map(|p| rel_of.get(&path_key(p)).cloned())
        .collect();
    if links {
        let claimed: HashSet<PathBuf> = found
            .iter()
            .flat_map(|c| c.files.iter().map(|(p, _)| path_key(p)))
            .collect();
        out.extend(foreign_links(all, &claimed));
    }
    out
}

/// Recheck a torrent without letting it fetch over a file another torrent
/// names with other bytes.
///
/// A recheck finds the pieces that do not verify and the download path
/// fetches them -- into whatever file the path names. When another torrent
/// names it too, that is the overwrite this module exists to stop, coming
/// back through the Verify button or an *arr's post-import check. So: with
/// no such file, the plain recheck. With one, the torrent is held, those
/// files are hashed first, and it is rechecked and released only if they all
/// verify; otherwise it stays paused in error, saying why, and writes nothing.
pub fn guarded_recheck(
    state: &AppState,
    engine_id: &str,
    t: &Arc<TorrentState>,
) -> Result<(), String> {
    let running = !t.is_paused.load(std::sync::atomic::Ordering::Relaxed);
    guarded_recheck_then(state, engine_id, t, running)
}

/// A check of one file of `t` (`TorrentManager::recheck_file`), guarded as
/// `guarded_recheck` is.
///
/// Held for proof: the proof checks the whole torrent when it ends, which is
/// this check too. Sharing files with another torrent that names them with
/// other bytes: the whole torrent goes through `guarded_recheck`, proof
/// first, since a piece the check clears is written again and that write
/// must not land on the other torrent's bytes.
pub fn guarded_recheck_file(
    state: &AppState,
    engine_id: &str,
    t: &Arc<TorrentState>,
    file: usize,
) -> Result<typhon_engine::torrent::FileCheck, String> {
    use typhon_engine::torrent::FileCheck;
    let Some(engine) = state.engines.get(engine_id) else {
        return Err(format!("no engine {engine_id}"));
    };
    if t.held_for_proof() {
        return Ok(FileCheck::Torrent);
    }
    if !t.is_seed_only() && !protected_files(state, t).is_empty() {
        guarded_recheck(state, engine_id, t)?;
        return Ok(FileCheck::Torrent);
    }
    engine.manager.recheck_file(&t.info_hash, file)
}

/// `guarded_recheck`, starting the torrent once it is checked and released
/// when `start` says so, whether it runs now or not.
///
/// For a torrent proven again after a move (`Job::prove_again_where_it_landed`):
/// the first proof stopped it, so "is it running" says nothing of what its
/// add asked, and a torrent the add wanted running landed stopped.
pub(crate) fn guarded_recheck_then(
    state: &AppState,
    engine_id: &str,
    t: &Arc<TorrentState>,
    start: bool,
) -> Result<(), String> {
    let Some(engine) = state.engines.get(engine_id) else {
        return Err(format!("no engine {engine_id}"));
    };
    // Held for proof: a job is hashing what this torrent shares and will check
    // it itself. A check asked now would read a folder that is not in place,
    // and could land its verdict after the real one. Nothing to do, and not a
    // refusal: the caller is told what it wants to hear, that a check is on.
    if t.held_for_proof() {
        return Ok(());
    }
    // A seed-only torrent never downloads and refuses every write, so a
    // recheck can only learn which pieces it holds: nothing to protect, as for
    // its Start. Held for a file that is a partial copy of its own, it could
    // never be rechecked, and so never seed what does verify.
    let protected = if t.is_seed_only() {
        HashSet::new()
    } else {
        protected_files(state, t)
    };
    let hash = typhon_engine::torrent::hex_encode(&t.info_hash);
    if protected.is_empty() {
        engine.manager.recheck(&t.info_hash)?;
        if start && t.is_paused.load(std::sync::atomic::Ordering::Relaxed) {
            {
                let store = state.store.lock().unwrap_or_else(|e| e.into_inner());
                crate::store::log_store("set_paused", store.set_paused(&hash, engine_id, false));
            }
            engine.manager.start_torrent(&t.info_hash)?;
        }
        return Ok(());
    }
    // Held before it is stopped, so there is no instant where it reads stopped.
    let hold = t.hold_for_proof();
    let was_running = !t.is_paused.load(std::sync::atomic::Ordering::Relaxed);
    if was_running {
        {
            let store = state.store.lock().unwrap_or_else(|e| e.into_inner());
            crate::store::log_store("set_paused", store.set_paused(&hash, engine_id, true));
        }
        let _ = engine.manager.stop_torrent(&t.info_hash);
    }
    let plan_files = protected;
    let metainfo = {
        let store = state.store.lock().unwrap_or_else(|e| e.into_inner());
        store.torrent_blob(&hash).ok().flatten()
    };
    let job = Job {
        follow: Follow::new(&hash, Some(t)),
        _hold: Some(hold),
        metainfo,
        state: state.clone(),
        engine_id: engine_id.to_string(),
        hash,
        isolate_from: None,
        free: HashSet::new(),
        prove_in_place: Some(plan_files),
        resume: start,
        rt: tokio::runtime::Handle::try_current().ok(),
    };
    if inline_under_test() {
        job.run();
    } else {
        job.spawn_capped("pathclaim-recheck");
    }
    Ok(())
}

/// Start a torrent without letting it download over a file another torrent
/// names, or one with another name on disk.
///
/// An add proves those files before it releases the torrent, and holds it
/// paused meanwhile -- but the proof lived in memory: after a restart, or on a
/// torrent left paused in error because the proof failed, Start went straight
/// to the engine and the download wrote into the other torrent's file. Start
/// now asks the same question an add does. A torrent that holds everything
/// writes nothing and starts at once; so does one with nothing to protect.
pub fn guarded_start(
    state: &AppState,
    engine_id: &str,
    t: &Arc<TorrentState>,
) -> Result<(), String> {
    let Some(engine) = state.engines.get(engine_id) else {
        return Err(format!("no engine {engine_id}"));
    };
    // A seed-only torrent never downloads and refuses every write (`disk`), so
    // there is nothing to protect: whatever pieces it lacks, it only serves.
    if t.seed_mode || t.is_seed_only() || crate::workers::holds_everything(t) {
        return engine.manager.start_torrent(&t.info_hash);
    }
    let guarded = guarded_files(state, t, true);
    if guarded.is_empty() {
        return engine.manager.start_torrent(&t.info_hash);
    }
    let hash = typhon_engine::torrent::hex_encode(&t.info_hash);
    let hold = t.hold_for_proof();
    // Paused until proven, in the store as in the engine: the job releases it.
    {
        let store = state.store.lock().unwrap_or_else(|e| e.into_inner());
        crate::store::log_store("set_paused", store.set_paused(&hash, engine_id, true));
    }
    let _ = engine.manager.stop_torrent(&t.info_hash);
    let metainfo = {
        let store = state.store.lock().unwrap_or_else(|e| e.into_inner());
        store.torrent_blob(&hash).ok().flatten()
    };
    let job = Job {
        follow: Follow::new(&hash, Some(t)),
        _hold: Some(hold),
        metainfo,
        state: state.clone(),
        engine_id: engine_id.to_string(),
        hash,
        isolate_from: None,
        free: HashSet::new(),
        prove_in_place: Some(guarded),
        resume: true,
        rt: tokio::runtime::Handle::try_current().ok(),
    };
    if cfg!(test) {
        job.run();
    } else {
        std::thread::Builder::new()
            .name("pathclaim-start".into())
            .spawn(move || job.run())
            .map_err(|e| format!("cannot start the check: {e}"))?;
    }
    Ok(())
}

/// Lift a torrent's seed-only bar. `guarded_start` lets a seed-only torrent
/// start without a proof, because it writes nothing; lifting the bar on one
/// that is running would hand it to the download path with that proof never
/// made. So a running torrent that could still download is stopped BEFORE the
/// flag goes, and goes back through `guarded_start`: it runs again at once if
/// there is nothing to protect, and stays stopped, saying why, if the proof
/// fails. A stopped torrent, a seed and a seed-mode torrent only lose the flag.
pub fn clear_seed_only(
    state: &AppState,
    engine_id: &str,
    t: &Arc<TorrentState>,
) -> Result<(), String> {
    let Some(engine) = state.engines.get(engine_id) else {
        return Err(format!("no engine {engine_id}"));
    };
    let guard_needed = t.is_seed_only()
        && !t.is_paused.load(std::sync::atomic::Ordering::Relaxed)
        && !t.seed_mode
        && !crate::workers::holds_everything(t);
    if guard_needed {
        let _ = engine.manager.stop_torrent(&t.info_hash);
    }
    if let Err(e) = engine.manager.set_seed_only(&t.info_hash, false) {
        // Not lifted: back as it was, running and seed-only.
        if guard_needed {
            let _ = engine.manager.start_torrent(&t.info_hash);
        }
        return Err(e);
    }
    if guard_needed {
        guarded_start(state, engine_id, t)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claimant(hash: &str, identical: bool, files: &[(&str, u64)]) -> Claimant {
        Claimant {
            info_hash: hash.to_string(),
            identical,
            files: files.iter().map(|(p, l)| (PathBuf::from(p), *l)).collect(),
        }
    }

    fn mine(files: &[(&str, u64)]) -> Vec<(PathBuf, u64)> {
        files.iter().map(|(p, l)| (PathBuf::from(p), *l)).collect()
    }

    #[test]
    fn nobody_naming_the_paths_is_clear() {
        let ov = overlap(
            &mine(&[("/d/P/a.mkv", 10)]),
            &[claimant("x", false, &[("/d/Q/a.mkv", 10)])],
        );
        assert!(ov.is_clear());
        assert!(ov.with.is_empty());
    }

    #[test]
    fn an_identical_torrent_is_not_in_the_way() {
        // Cross-seeding the same bytes under the same names is the point.
        let ov = overlap(
            &mine(&[("/d/P/a.mkv", 10)]),
            &[claimant("x", true, &[("/d/P/a.mkv", 10)])],
        );
        assert!(ov.is_clear());
    }

    #[test]
    fn another_size_is_a_conflict_and_the_same_size_is_unproven() {
        // The production case: the same folder and file names, an encode of
        // another size in all but one episode.
        let ov = overlap(
            &mine(&[
                ("/d/S02/E01.mkv", 2_000_000_000),
                ("/d/S02/E04.mkv", 1_600_000_000),
            ]),
            &[claimant(
                "other",
                false,
                &[
                    ("/d/S02/E01.mkv", 1_500_000_000),
                    ("/d/S02/E04.mkv", 1_600_000_000),
                ],
            )],
        );
        assert_eq!(ov.conflicts, vec![PathBuf::from("/d/S02/E01.mkv")]);
        assert_eq!(ov.unproven, vec![PathBuf::from("/d/S02/E04.mkv")]);
        assert_eq!(ov.with, vec!["other".to_string()]);
    }

    /// On Windows `S02/E01.mkv` and `s02/e01.mkv` are one file: another
    /// torrent spelling it in other case still conflicts, and the answer
    /// names the file as this torrent writes it, capitals kept.
    #[cfg(windows)]
    #[test]
    fn a_name_in_other_case_conflicts_and_keeps_this_torrents_spelling() {
        let ov = overlap(
            &mine(&[("/d/S02/E01.mkv", 1_000)]),
            &[claimant("other", false, &[("/d/s02/e01.MKV", 2_000)])],
        );
        assert_eq!(ov.conflicts, vec![PathBuf::from("/d/S02/E01.mkv")]);
    }

    #[test]
    fn a_size_disagreement_wins_over_an_agreement() {
        // One claimant agrees on the size, another does not: the file holds
        // one of them at most, so it is a conflict.
        let ov = overlap(
            &mine(&[("/d/P/a.nfo", 7225)]),
            &[
                claimant("a", false, &[("/d/P/a.nfo", 7225)]),
                claimant("b", false, &[("/d/P/a.nfo", 18793)]),
            ],
        );
        assert_eq!(ov.conflicts, vec![PathBuf::from("/d/P/a.nfo")]);
        assert!(ov.unproven.is_empty());
        assert_eq!(ov.with.len(), 2);
    }

    #[test]
    fn the_decision_follows_the_mode() {
        let conflict = Overlap {
            conflicts: vec!["/d/P/a".into()],
            unproven: vec![],
            with: vec!["x".into()],
        };
        assert_eq!(
            decide(&conflict, &[], Mode::Isolate, false),
            Decision::Isolate
        );
        assert!(matches!(
            decide(&conflict, &[], Mode::Refuse, false),
            Decision::Refuse(_)
        ));
        assert_eq!(
            decide(&conflict, &[], Mode::Legacy, false),
            Decision::Proceed
        );
    }

    #[test]
    fn skip_checking_vouches_for_bytes_not_for_sizes() {
        let same_size = Overlap {
            conflicts: vec![],
            unproven: vec!["/d/P/a".into()],
            with: vec!["x".into()],
        };
        assert_eq!(
            decide(&same_size, &[], Mode::Isolate, true),
            Decision::Proceed
        );
        assert_eq!(
            decide(&same_size, &[], Mode::Isolate, false),
            Decision::Isolate
        );
        let other_size = Overlap {
            conflicts: vec!["/d/P/a".into()],
            unproven: vec![],
            with: vec!["x".into()],
        };
        assert_eq!(
            decide(&other_size, &[], Mode::Isolate, true),
            Decision::Isolate
        );
    }

    #[test]
    fn hardlinked_files_nobody_claims_are_proven_before_a_download() {
        let clear = Overlap::default();
        assert_eq!(decide(&clear, &[], Mode::Isolate, false), Decision::Proceed);
        assert_eq!(
            decide(&clear, &["a.mkv".into()], Mode::Isolate, false),
            Decision::ProveInPlace(vec!["a.mkv".into()])
        );
        assert_eq!(
            decide(&clear, &["a.mkv".into()], Mode::Isolate, true),
            Decision::Proceed
        );
    }

    #[test]
    fn the_isolated_folder_says_which_release_it_is() {
        assert_eq!(
            isolated_save_path("/data/tv", "Show S02 GROUP", "0a1b2c3d4e5f6071"),
            PathBuf::from("/data/tv/Show S02 GROUP [0a1b2c3d]")
        );
        // A single file gets a folder named after it.
        assert_eq!(
            isolated_save_path("/data/movies", "Film.mkv", "9f8e7d6c5b"),
            PathBuf::from("/data/movies/Film.mkv [9f8e7d6c]")
        );
    }

    /// A delete waiting on an add's hold does not take a worker of the runtime
    /// with it: with a single worker, another task still runs while the hold
    /// is kept. No duration decides it: the other task's signal must come
    /// before the hold is released.
    #[test]
    fn a_delete_waiting_on_a_hold_leaves_the_runtime_free() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let dir = std::env::temp_dir().join(format!("pathclaim-offrt-{}", std::process::id()));
        let held = reserve(&dir);
        let (tx, rx) = std::sync::mpsc::channel::<&str>();
        let waiting = {
            let (dir, tx) = (dir.clone(), tx.clone());
            rt.spawn(async move {
                tx.send("waiting").unwrap();
                drop(reserve_off_runtime(&dir));
            })
        };
        assert_eq!(rx.recv().unwrap(), "waiting");
        // The only worker is inside the delete's wait: this task runs only if
        // the wait gave the worker up.
        let _other = rt.spawn(async move {
            let _ = tx.send("other ran");
        });
        // Bounds a failure only; success does not wait on it.
        let seen = rx.recv_timeout(Duration::from_secs(10));
        drop(held);
        rt.block_on(waiting).unwrap();
        assert_eq!(
            seen.ok(),
            Some("other ran"),
            "another task could not run while the delete waited on the hold"
        );
    }

    /// A delete with files and the add of its cross-seed meet: the add holds
    /// the folder while it checks and registers the torrent, and the delete
    /// computes the files to spare only once the add is done -- so it sees the
    /// cross-seed and keeps the file it reads. Computed before, it spared
    /// nothing and the file went from under the new torrent.
    #[tokio::test(flavor = "multi_thread")]
    async fn g6_a_delete_waits_for_an_add_on_its_folder_and_spares_what_it_reads() {
        let s = verify_cfg("g6-delete-vs-add");
        let dir = s.dir.join("d");
        std::fs::create_dir_all(dir.join("P")).unwrap();
        let book = dir.join("P").join("x.nfo");
        std::fs::write(&book, b"the first notes!").unwrap();
        let a = add(
            &s,
            &torrent_over("P", &[("x.nfo", b"the first notes!")], 16384),
            &dir,
            true,
            true,
        )
        .unwrap();
        let mut twin = torrent_over("P", &[("x.nfo", b"the first notes!")], 16384);
        let end = twin.len() - 2;
        twin.splice(end..end, b"7:privatei1e".iter().copied());
        wire_one(&s, &twin);

        // The add of the twin is in its window: it holds the folder.
        let in_its_window = reserve(&dir.join("P"));
        let deleted = std::thread::scope(|scope| {
            let delete = scope.spawn(|| {
                crate::api::remove_one_torrent(&s.state, &a, &["hoard".to_string()], "", true)
            });
            std::thread::sleep(Duration::from_millis(400));
            // ... and finishes: the row and the engine hold the twin, then the
            // folder is let go.
            let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(&twin).unwrap();
            let b = typhon_engine::torrent::hex_encode(&meta.info_hash);
            s.state
                .store
                .lock()
                .unwrap()
                .insert_torrent(
                    &b,
                    "hoard",
                    &twin,
                    &dir.to_string_lossy(),
                    "",
                    0.0,
                    true,
                    "",
                )
                .unwrap();
            s.state
                .engines
                .get("hoard")
                .unwrap()
                .manager
                .add_torrent_bytes(&twin, &dir.to_string_lossy(), true, true)
                .unwrap();
            drop(in_its_window);
            delete.join().unwrap()
        });
        assert_eq!(deleted, Ok(1));
        assert!(book.exists(), "the file the cross-seed reads was deleted");
        assert_eq!(std::fs::read(&book).unwrap(), b"the first notes!");
    }

    #[test]
    fn a_second_add_on_the_same_branch_waits_for_the_first() {
        let root = std::env::temp_dir().join(format!("pathclaim-reserve-{}", std::process::id()));
        let first = reserve(&root.join("Pack"));
        let t0 = Instant::now();
        let waiter = std::thread::spawn({
            let p = root.join("Pack").join("a.mkv");
            move || {
                let _r = reserve(&p);
                Instant::now()
            }
        });
        std::thread::sleep(Duration::from_millis(150));
        // An unrelated path does not wait.
        let _other = reserve(&root.join("Other"));
        assert!(t0.elapsed() < Duration::from_millis(1000));
        drop(first);
        let got = waiter.join().unwrap();
        assert!(
            got.duration_since(t0) >= Duration::from_millis(150),
            "the second add did not wait"
        );
    }

    /// A multi-file torrent with real SHA-1 pieces over `files`' contents.
    fn torrent_over(name: &str, files: &[(&str, &[u8])], piece_len: usize) -> Vec<u8> {
        use sha1::{Digest, Sha1};
        let stream: Vec<u8> = files.iter().flat_map(|(_, d)| d.iter().copied()).collect();
        let mut pieces = Vec::new();
        for chunk in stream.chunks(piece_len) {
            pieces.extend_from_slice(&Sha1::digest(chunk));
        }
        let mut v = Vec::new();
        v.extend_from_slice(b"d4:infod5:filesl");
        for (path, data) in files {
            v.extend_from_slice(
                format!("d6:lengthi{}e4:pathl{}:{path}ee", data.len(), path.len()).as_bytes(),
            );
        }
        v.extend_from_slice(
            format!(
                "e4:name{}:{name}12:piece lengthi{piece_len}e6:pieces{}:",
                name.len(),
                pieces.len()
            )
            .as_bytes(),
        );
        v.extend_from_slice(&pieces);
        v.extend_from_slice(b"ee");
        v
    }

    fn sha1_verify(bytes: &[u8]) -> impl Fn(u32, &[u8]) -> Option<bool> + '_ {
        move |p, d| {
            use sha1::{Digest, Sha1};
            let table = crate::dedup::pieces(bytes)?;
            let want = table.get(p as usize * 20..p as usize * 20 + 20)?;
            Some(Sha1::digest(d).as_slice() == want)
        }
    }

    #[test]
    fn a_same_size_impostor_is_not_proven_nor_the_file_sharing_its_piece() {
        // The .nfo case: the video is the same bytes, the .nfo has the same
        // length and other contents, and the two meet inside one piece.
        let dir = std::env::temp_dir().join(format!("pathclaim-prove-{}", std::process::id()));
        let src = dir.join("Pack");
        std::fs::create_dir_all(&src).unwrap();
        let video: Vec<u8> = (0..40_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(src.join("a.mkv"), &video).unwrap();
        std::fs::write(src.join("a.nfo"), b"team NFO, version one").unwrap();

        let want = torrent_over(
            "Pack",
            &[("a.mkv", &video), ("a.nfo", b"team NFO, version two")],
            16384,
        );
        let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(&want).unwrap();
        // Paths start at the save path (`dir`), folder included.
        let candidates: HashSet<PathBuf> = ["Pack/a.mkv", "Pack/a.nfo"]
            .iter()
            .map(PathBuf::from)
            .collect();
        let proven = prove(&meta, &dir, &candidates, &sha1_verify(&want));

        // a.mkv's last piece also covers a.nfo, which fails: a.mkv stays
        // unproven too. Downloading costs bytes; linking a file whose last
        // piece did not verify would cost correctness.
        assert!(
            !proven.contains(&PathBuf::from("Pack/a.nfo")),
            "a same-size impostor was proven"
        );
        assert!(
            !proven.contains(&PathBuf::from("Pack/a.mkv")),
            "a file whose last piece failed was proven"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_whose_pieces_are_its_own_is_proven() {
        let dir = std::env::temp_dir().join(format!("pathclaim-own-{}", std::process::id()));
        let src = dir.join("Pack");
        std::fs::create_dir_all(&src).unwrap();
        let video: Vec<u8> = (0..32_768u32).map(|i| (i % 253) as u8).collect();
        std::fs::write(src.join("a.mkv"), &video).unwrap();
        std::fs::write(src.join("b.nfo"), b"old notes 16 B..").unwrap();

        // a.mkv ends exactly on a piece boundary: its pieces are its own.
        let want = torrent_over(
            "Pack",
            &[("a.mkv", &video), ("b.nfo", b"new notes 16 B..")],
            16384,
        );
        let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(&want).unwrap();
        let candidates: HashSet<PathBuf> = ["Pack/a.mkv", "Pack/b.nfo"]
            .iter()
            .map(PathBuf::from)
            .collect();
        let proven = prove(&meta, &dir, &candidates, &sha1_verify(&want));
        assert!(proven.contains(&PathBuf::from("Pack/a.mkv")));
        assert!(!proven.contains(&PathBuf::from("Pack/b.nfo")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `torrent_over` with an extra key in the info dict, so two torrents of
    /// the same files get two info hashes (a tracker's `source` tag does
    /// exactly this).
    fn salted(name: &str, files: &[(&str, &[u8])], piece_len: usize, salt: &str) -> Vec<u8> {
        let mut v = torrent_over(name, files, piece_len);
        let tail = b"ee".len();
        let at = v.len() - tail;
        v.splice(
            at..at,
            format!("6:x-salt{}:{salt}", salt.len()).into_bytes(),
        );
        v
    }

    fn add(
        s: &crate::api::testing::TestState,
        bytes: &[u8],
        save: &Path,
        paused: bool,
        seed: bool,
    ) -> Result<String, String> {
        crate::api::add_torrent_bytes(
            &s.state,
            bytes,
            "",
            &save.to_string_lossy(),
            "",
            paused,
            seed,
            "hoard",
        )
        .map(|r| r.0)
    }

    fn engine_save_path(s: &crate::api::testing::TestState, hash: &str) -> PathBuf {
        let e = s.state.engines.get("hoard").expect("hoard engine");
        let t = e
            .manager
            .get(&crate::store::hex20(hash).unwrap())
            .expect("held");
        let p = t.save_path.read().clone();
        p
    }

    async fn api_call(
        s: &crate::api::testing::TestState,
        method: &str,
        uri: String,
        form: &str,
    ) -> (axum::http::StatusCode, serde_json::Value) {
        use tower::ServiceExt;
        let req = axum::http::Request::builder()
            .method(method)
            .uri(uri)
            .header("X-API-Key", "k-held")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(axum::body::Body::from(form.to_string()))
            .unwrap();
        let resp = crate::api::router(s.state.clone())
            .oneshot(req)
            .await
            .unwrap();
        let status = resp.status();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null),
        )
    }

    /// A torrent held while its files are proven is not "stopped at 0 %": a
    /// client reading that would verify it over a folder not yet in place,
    /// and the emptier verdict could land last. It reads as checking, and a
    /// verification asked meanwhile is a success that does nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_torrent_held_for_proof_reads_as_checking_and_verify_does_nothing() {
        use std::sync::atomic::Ordering::SeqCst;
        let s = crate::api::testing::state_from(
            "pathclaim-held-verify",
            "[daemon]\napi_key = \"k-held\"\n",
        );
        let dir = s.dir.join("d");
        std::fs::create_dir_all(&dir).unwrap();
        let data = [9u8; 20_000];
        let h = add(
            &s,
            &torrent_over("Solo", &[("a.bin", &data)], 16384),
            &dir,
            true,
            false,
        )
        .unwrap();
        let mgr = s.state.engines.get("hoard").unwrap().manager.clone();
        let t = mgr.get(&crate::store::hex20(&h).unwrap()).unwrap();
        let detail = format!("/api/hoard/torrents/{h}");

        let (_, d) = api_call(&s, "GET", detail.clone(), "").await;
        assert_ne!(d["state"], "checking_files", "not held yet: {d}");

        let hold = t.hold_for_proof();
        let status_before = t.status.load(SeqCst);
        let (_, d) = api_call(&s, "GET", detail.clone(), "").await;
        assert_eq!(d["state"], "checking_files", "held: {d}");
        assert_eq!(
            typhon_engine::rpc::dispatch::torrent_core(&t).state,
            "checking_files"
        );

        // The real handler: same success as ever, no check started.
        let (code, body) = api_call(&s, "POST", format!("{detail}/verify"), "").await;
        assert_eq!(code, axum::http::StatusCode::OK, "{body}");
        assert!(
            !t.rechecking.load(SeqCst),
            "a verification was started over a held torrent"
        );
        assert_eq!(t.status.load(SeqCst), status_before);
        // And the qBittorrent shim's bulk recheck, which answers 200 either way.
        let (code, _) = api_call(
            &s,
            "POST",
            "/api/v2/torrents/recheck".into(),
            &format!("hashes={h}"),
        )
        .await;
        assert_eq!(code, axum::http::StatusCode::OK);
        assert!(!t.rechecking.load(SeqCst));

        drop(hold);
        assert!(!t.held_for_proof());
        let (_, d) = api_call(&s, "GET", detail, "").await;
        assert_ne!(d["state"], "checking_files", "released: {d}");
    }

    /// Held from the instant it exists: no reader sees the torrent between its
    /// add and the start of the proof as simply stopped.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_torrent_added_for_proof_is_never_seen_stopped() {
        let s = crate::api::testing::state("pathclaim-held-window");
        let mgr = s.state.engines.get("hoard").unwrap().manager.clone();
        let bytes = torrent_over("W", &[("w.bin", &[1u8; 20_000])], 16384);
        let dir = s.dir.join("d");
        std::fs::create_dir_all(&dir).unwrap();
        let (ih, _) = mgr
            .add_torrent_bytes_held(&bytes, &dir.to_string_lossy(), true, false)
            .unwrap();
        let t = mgr.get(&ih).unwrap();
        // Read straight after the add returns, before any job has run.
        assert_eq!(
            typhon_engine::rpc::dispatch::torrent_core(&t).state,
            "checking_files"
        );
        let hold = t.adopt_proof_hold();
        assert!(t.held_for_proof());
        drop(hold);
        assert!(!t.held_for_proof());
        assert_ne!(
            typhon_engine::rpc::dispatch::torrent_core(&t).state,
            "checking_files"
        );
    }

    /// Every way the proof ends lifts the hold: a torrent must not stay held
    /// for good. The failure path (files that cannot be proven) and the
    /// isolating add both run the real job.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_hold_is_lifted_when_the_proof_fails_or_succeeds() {
        let s = crate::api::testing::state_from(
            "pathclaim-held-lifted",
            "[dedup]\npath_collision = \"legacy\"\n",
        );
        let dir = s.dir.join("d");
        std::fs::create_dir_all(dir.join("P")).unwrap();
        std::fs::write(dir.join("P").join("x.nfo"), b"the first notes!").unwrap();
        add(
            &s,
            &torrent_over("P", &[("x.nfo", b"the first notes!")], 16384),
            &dir,
            true,
            true,
        )
        .unwrap();
        let b = add(
            &s,
            &torrent_over("P", &[("x.nfo", b"other notes, 16B")], 16384),
            &dir,
            true,
            true,
        )
        .unwrap();
        let mgr = s.state.engines.get("hoard").unwrap().manager.clone();
        let t = mgr.get(&crate::store::hex20(&b).unwrap()).unwrap();
        mgr.start_torrent(&t.info_hash).unwrap();
        // Failure: the job ends in "held" with the file unproven.
        guarded_recheck(&s.state, "hoard", &t).unwrap();
        assert!(recent()
            .iter()
            .any(|e| e.info_hash == b && e.action == "held"));
        assert!(!t.held_for_proof(), "still held after a failed proof");

        // Success: an isolating add, held from creation, released by the job.
        let s2 = crate::api::testing::state("pathclaim-held-lifted-iso");
        let video: Vec<u8> = (0..32_768u32).map(|i| (i % 251) as u8).collect();
        let dir2 = s2.dir.join("d2");
        std::fs::create_dir_all(dir2.join("Film")).unwrap();
        std::fs::write(dir2.join("Film").join("a.mkv"), &video).unwrap();
        add(
            &s2,
            &torrent_over("Film", &[("a.mkv", &video)], 16384),
            &dir2,
            false,
            true,
        )
        .unwrap();
        let a = add(
            &s2,
            &torrent_over(
                "Film",
                &[("a.mkv", &video), ("a.nfo", b"release notes...")],
                16384,
            ),
            &dir2,
            false,
            false,
        )
        .unwrap();
        let m2 = s2.state.engines.get("hoard").unwrap().manager.clone();
        let ta = m2.get(&crate::store::hex20(&a).unwrap()).unwrap();
        assert_ne!(
            ta.save_path.read().clone(),
            dir2,
            "the add was isolated, so a job ran"
        );
        assert!(!ta.held_for_proof(), "still held after the proof");
    }

    /// Start and Recheck on an engine this node does not host say which one
    /// they could not find, and touch nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn start_and_recheck_name_the_engine_they_cannot_find() {
        use std::sync::atomic::Ordering::SeqCst;
        let s = crate::api::testing::state("pathclaim-no-engine");
        let dir = s.dir.join("d");
        std::fs::create_dir_all(&dir).unwrap();
        let h = add(
            &s,
            &torrent_over("Solo", &[("a.bin", &[3u8; 20_000])], 16384),
            &dir,
            true,
            true,
        )
        .unwrap();
        let mgr = s.state.engines.get("hoard").unwrap().manager.clone();
        let t = mgr.get(&crate::store::hex20(&h).unwrap()).unwrap();

        assert_eq!(
            guarded_start(&s.state, "ghost", &t),
            Err("no engine ghost".to_string())
        );
        assert_eq!(
            guarded_recheck(&s.state, "ghost", &t),
            Err("no engine ghost".to_string())
        );
        assert!(t.is_paused.load(SeqCst), "it was not started");
        assert!(!t.rechecking.load(SeqCst), "nor rechecked");
    }

    /// A torrent whose files nobody else names starts at once, and so does a
    /// cross-seed over the very same bytes: there is nothing to prove.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_start_with_nothing_shared_or_only_identical_bytes_goes_straight_through() {
        use std::sync::atomic::Ordering::SeqCst;
        let s = crate::api::testing::state_from(
            "pathclaim-start-clear",
            "[dedup]\npath_collision = \"legacy\"\n",
        );
        let dir = s.dir.join("d");
        std::fs::create_dir_all(dir.join("P")).unwrap();
        std::fs::write(dir.join("P").join("x.nfo"), b"the first notes!").unwrap();
        let mgr = s.state.engines.get("hoard").unwrap().manager.clone();
        let solo = add(
            &s,
            &torrent_over("Q", &[("y.nfo", b"sixteen bytes!!!")], 16384),
            &dir,
            true,
            true,
        )
        .unwrap();
        let t = mgr.get(&crate::store::hex20(&solo).unwrap()).unwrap();
        assert!(t.is_paused.load(SeqCst));
        guarded_start(&s.state, "hoard", &t).unwrap();
        assert!(!t.is_paused.load(SeqCst), "started");
        assert!(
            !recent().iter().any(|e| e.info_hash == solo),
            "no proof was run for it"
        );

        let first = add(
            &s,
            &torrent_over("P", &[("x.nfo", b"the first notes!")], 16384),
            &dir,
            true,
            true,
        )
        .unwrap();
        // The same bytes in a torrent of another info hash (a private flag):
        // a cross-seed.
        let mut twin = torrent_over("P", &[("x.nfo", b"the first notes!")], 16384);
        let end = twin.len() - 2;
        twin.splice(end..end, b"7:privatei1e".iter().copied());
        let second = add(&s, &twin, &dir, true, true).unwrap();
        assert_ne!(first, second, "two torrents");
        let t2 = mgr.get(&crate::store::hex20(&second).unwrap()).unwrap();
        guarded_start(&s.state, "hoard", &t2).unwrap();
        assert!(!t2.is_paused.load(SeqCst), "identical bytes start at once");
        assert!(!recent().iter().any(|e| e.info_hash == second));
    }

    /// A seed-only torrent writes nothing, so a Start has nothing to prove:
    /// it starts at once even over a file another torrent names with other
    /// bytes, and no proof is run for it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_start_of_a_seed_only_torrent_runs_no_proof() {
        use std::sync::atomic::Ordering::SeqCst;
        let s = crate::api::testing::state_from(
            "pathclaim-start-seed-only",
            "[dedup]\npath_collision = \"legacy\"\n",
        );
        let dir = s.dir.join("d");
        std::fs::create_dir_all(dir.join("S")).unwrap();
        std::fs::write(dir.join("S").join("s.nfo"), b"held first notes").unwrap();
        add(
            &s,
            &torrent_over("S", &[("s.nfo", b"held first notes")], 16384),
            &dir,
            true,
            true,
        )
        .unwrap();
        let b = add(
            &s,
            &torrent_over("S", &[("s.nfo", b"held other notes")], 16384),
            &dir,
            true,
            false,
        )
        .unwrap();
        let mgr = s.state.engines.get("hoard").unwrap().manager.clone();
        let t = mgr.get(&crate::store::hex20(&b).unwrap()).unwrap();
        t.seed_only.store(true, SeqCst);
        // The add noted what it shares; only what Start adds counts.
        let before = recent().iter().filter(|e| e.info_hash == b).count();

        guarded_start(&s.state, "hoard", &t).unwrap();

        assert!(!t.is_paused.load(SeqCst), "started");
        assert_eq!(
            recent().iter().filter(|e| e.info_hash == b).count(),
            before,
            "no proof was run for it: {:?}",
            recent()
        );
    }

    /// A recheck of a seed-only torrent runs no proof either: over a file
    /// another torrent names with other bytes (or a partial copy of its own) it
    /// is a plain recheck, not a hold.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_recheck_of_a_seed_only_torrent_runs_no_proof() {
        use std::sync::atomic::Ordering::SeqCst;
        let s = crate::api::testing::state_from(
            "pathclaim-recheck-seed-only",
            "[dedup]\npath_collision = \"legacy\"\n",
        );
        let dir = s.dir.join("d");
        std::fs::create_dir_all(dir.join("R")).unwrap();
        std::fs::write(dir.join("R").join("r.nfo"), b"held first notes").unwrap();
        add(
            &s,
            &torrent_over("R", &[("r.nfo", b"held first notes")], 16384),
            &dir,
            true,
            true,
        )
        .unwrap();
        let b = add(
            &s,
            &torrent_over("R", &[("r.nfo", b"held other notes")], 16384),
            &dir,
            true,
            false,
        )
        .unwrap();
        let mgr = s.state.engines.get("hoard").unwrap().manager.clone();
        let t = mgr.get(&crate::store::hex20(&b).unwrap()).unwrap();
        t.seed_only.store(true, SeqCst);
        let before = recent().iter().filter(|e| e.info_hash == b).count();

        guarded_recheck(&s.state, "hoard", &t).unwrap();

        assert_eq!(
            recent().iter().filter(|e| e.info_hash == b).count(),
            before,
            "no proof was run for it: {:?}",
            recent()
        );
    }

    /// The seed-only exemption must not outlive the flag: lifting it on a
    /// running torrent over a file another torrent names with other bytes goes
    /// back through the proof, which fails, so the torrent is left stopped and
    /// the file is not written.
    #[tokio::test(flavor = "multi_thread")]
    async fn lifting_seed_only_on_a_running_torrent_goes_back_through_the_proof() {
        use std::sync::atomic::Ordering::SeqCst;
        let s = crate::api::testing::state_from(
            "pathclaim-seed-only-lifted",
            "[dedup]\npath_collision = \"legacy\"\n",
        );
        let dir = s.dir.join("d");
        std::fs::create_dir_all(dir.join("L")).unwrap();
        std::fs::write(dir.join("L").join("l.nfo"), b"held first notes").unwrap();
        add(
            &s,
            &torrent_over("L", &[("l.nfo", b"held first notes")], 16384),
            &dir,
            true,
            true,
        )
        .unwrap();
        let b = add(
            &s,
            &torrent_over("L", &[("l.nfo", b"held other notes")], 16384),
            &dir,
            true,
            false,
        )
        .unwrap();
        let mgr = s.state.engines.get("hoard").unwrap().manager.clone();
        let t = mgr.get(&crate::store::hex20(&b).unwrap()).unwrap();
        mgr.set_seed_only(&t.info_hash, true).unwrap();
        guarded_start(&s.state, "hoard", &t).unwrap();
        assert!(!t.is_paused.load(SeqCst), "seed-only runs with no proof");
        let before = recent().iter().filter(|e| e.info_hash == b).count();

        clear_seed_only(&s.state, "hoard", &t).unwrap();

        assert!(!t.is_seed_only(), "the flag is lifted");
        assert!(
            t.is_paused.load(SeqCst),
            "the proof failed: it stays stopped"
        );
        assert!(
            recent().iter().filter(|e| e.info_hash == b).count() > before
                && recent()
                    .iter()
                    .any(|e| e.info_hash == b && e.action == "held"),
            "{:?}",
            recent()
        );
        assert_eq!(
            std::fs::read(dir.join("L").join("l.nfo")).unwrap(),
            b"held first notes",
            "the other torrent's file is untouched"
        );
    }

    /// ⭐ Start on a torrent whose file another torrent names with other
    /// bytes does not start it: the proof runs first, fails, and the torrent
    /// stays stopped, saying why. The file is not written.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_start_over_a_file_with_other_bytes_is_held_and_writes_nothing() {
        use std::sync::atomic::Ordering::SeqCst;
        let s = crate::api::testing::state_from(
            "pathclaim-start-held",
            "[dedup]\npath_collision = \"legacy\"\n",
        );
        let dir = s.dir.join("d");
        std::fs::create_dir_all(dir.join("H")).unwrap();
        std::fs::write(dir.join("H").join("h.nfo"), b"held first notes").unwrap();
        add(
            &s,
            &torrent_over("H", &[("h.nfo", b"held first notes")], 16384),
            &dir,
            true,
            true,
        )
        .unwrap();
        let b = add(
            &s,
            &torrent_over("H", &[("h.nfo", b"held other notes")], 16384),
            &dir,
            true,
            // Not vouched for: a torrent added in seed mode starts at once.
            false,
        )
        .unwrap();
        let mgr = s.state.engines.get("hoard").unwrap().manager.clone();
        let t = mgr.get(&crate::store::hex20(&b).unwrap()).unwrap();

        guarded_start(&s.state, "hoard", &t).unwrap();

        assert!(t.is_paused.load(SeqCst), "it was not started");
        assert!(
            recent()
                .iter()
                .any(|e| e.info_hash == b && e.action == "held"),
            "{:?}",
            recent()
        );
        assert!(!t.held_for_proof(), "the hold is lifted once it has ruled");
        assert_eq!(
            std::fs::read(dir.join("H").join("h.nfo")).unwrap(),
            b"held first notes",
            "the other torrent's file is as it was"
        );
        let store = s.state.store.lock().unwrap();
        assert!(
            store.paused_hashes("hoard").unwrap().contains(&b),
            "stopped in the store too"
        );
    }

    /// A torrent added in seed mode is vouched for by whoever added it: Start
    /// goes straight through, whatever another torrent names the same file.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_start_of_a_torrent_vouched_for_goes_straight_through_whatever_it_shares() {
        use std::sync::atomic::Ordering::SeqCst;
        let s = crate::api::testing::state_from(
            "pathclaim-start-vouched",
            "[dedup]\npath_collision = \"legacy\"\n",
        );
        let dir = s.dir.join("d");
        std::fs::create_dir_all(dir.join("V")).unwrap();
        std::fs::write(dir.join("V").join("v.nfo"), b"vouch first notes").unwrap();
        add(
            &s,
            &torrent_over("V", &[("v.nfo", b"vouch first notes")], 16384),
            &dir,
            true,
            true,
        )
        .unwrap();
        let b = add(
            &s,
            &torrent_over("V", &[("v.nfo", b"vouch other notes")], 16384),
            &dir,
            true,
            true,
        )
        .unwrap();
        let mgr = s.state.engines.get("hoard").unwrap().manager.clone();
        let t = mgr.get(&crate::store::hex20(&b).unwrap()).unwrap();
        assert!(t.seed_mode && t.is_paused.load(SeqCst));
        // Vouched for, and not complete as far as its status says: the voucher
        // is what lets it through, not what it has.
        t.status.store(
            typhon_engine::torrent::meta::TorrentStatus::Downloading as u8,
            SeqCst,
        );
        assert!(!crate::workers::holds_everything(&t));

        guarded_start(&s.state, "hoard", &t).unwrap();

        assert!(!t.is_paused.load(SeqCst), "started at once");
        assert!(
            !recent()
                .iter()
                .any(|e| e.info_hash == b && e.action == "held"),
            "no proof was asked for"
        );

        // The same for a torrent that was not vouched for but holds every byte
        // (it finished downloading): nothing to fetch, so nothing to overwrite.
        // Straight into the engine: the API's add would start a recheck of its own.
        let (ihc, _) = mgr
            .add_torrent_bytes(
                &torrent_over("V", &[("v.nfo", b"vouch third note!")], 16384),
                &dir.to_string_lossy(),
                true,
                false,
            )
            .unwrap();
        let c = typhon_engine::torrent::hex_encode(&ihc);
        let tc = mgr.get(&ihc).unwrap();
        assert!(!tc.seed_mode);
        tc.status.store(
            typhon_engine::torrent::meta::TorrentStatus::Seeding as u8,
            SeqCst,
        );
        guarded_start(&s.state, "hoard", &tc).unwrap();
        assert!(
            !tc.is_paused.load(SeqCst),
            "a complete torrent starts at once"
        );
        assert!(
            !recent()
                .iter()
                .any(|e| e.info_hash == c && e.action == "held"),
            "and asks for no proof"
        );
    }

    /// A Start asked while a job is already proving this torrent's files is,
    /// like a Recheck asked then, nothing to do: the job will release it. Today
    /// `guarded_start` does not look at the hold and runs a second proof over
    /// the same files at the same time.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "bug: guarded_start ignores held_for_proof and starts a second proof job while one is running (guarded_recheck returns early)"]
    async fn a_start_asked_while_a_proof_runs_starts_no_second_proof() {
        use std::sync::atomic::Ordering::SeqCst;
        let s = crate::api::testing::state_from(
            "pathclaim-start-during-proof",
            "[dedup]\npath_collision = \"legacy\"\n",
        );
        let dir = s.dir.join("d");
        std::fs::create_dir_all(dir.join("W")).unwrap();
        std::fs::write(dir.join("W").join("w.nfo"), b"wait first notes!").unwrap();
        add(
            &s,
            &torrent_over("W", &[("w.nfo", b"wait first notes!")], 16384),
            &dir,
            true,
            true,
        )
        .unwrap();
        let b = add(
            &s,
            &torrent_over("W", &[("w.nfo", b"wait other notes!")], 16384),
            &dir,
            true,
            false,
        )
        .unwrap();
        let mgr = s.state.engines.get("hoard").unwrap().manager.clone();
        let t = mgr.get(&crate::store::hex20(&b).unwrap()).unwrap();
        let _proof_in_progress = t.hold_for_proof();

        guarded_start(&s.state, "hoard", &t).unwrap();

        assert!(
            !recent().iter().any(|e| e.info_hash == b),
            "a second proof ran: {:?}",
            recent()
                .iter()
                .filter(|e| e.info_hash == b)
                .collect::<Vec<_>>()
        );
        assert!(t.is_paused.load(SeqCst), "and it was not started");
        assert!(t.held_for_proof(), "the proof in progress still holds it");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_second_release_under_the_same_name_gets_its_own_folder() {
        // The production case: one folder name, one file name, two encodes.
        let s = crate::api::testing::state("pathclaim-isolate");
        let dir = s.dir.join("tv");
        std::fs::create_dir_all(dir.join("Pack")).unwrap();
        let first: Vec<u8> = (0..40_000u32).map(|i| (i % 241) as u8).collect();
        std::fs::write(dir.join("Pack").join("E01.mkv"), &first).unwrap();
        let a = add(
            &s,
            &torrent_over("Pack", &[("E01.mkv", &first)], 16384),
            &dir,
            true,
            true,
        )
        .unwrap();

        let second: Vec<u8> = (0..30_000u32).map(|i| (i % 239) as u8).collect();
        let b = add(
            &s,
            &torrent_over("Pack", &[("E01.mkv", &second)], 16384),
            &dir,
            false,
            false,
        )
        .unwrap();

        assert_eq!(engine_save_path(&s, &a), dir);
        assert_eq!(
            engine_save_path(&s, &b),
            dir.join(format!("Pack [{}]", &b[..8]))
        );
        assert_eq!(
            std::fs::read(dir.join("Pack").join("E01.mkv")).unwrap(),
            first,
            "the first release was touched"
        );
        assert!(recent()
            .iter()
            .any(|e| e.info_hash == b && e.action == "isolated"));
    }

    /// A bulk add of releases sharing one folder started one full read per
    /// torrent at once. The real threaded path runs here (the test asks for it
    /// on this thread; inline is the default under test): five adds, four
    /// proofs, all on one disk. Never more proofs may read that disk at once
    /// than the disk allows. That is 1 on a hard drive, where two proofs made
    /// the disk seek between them for every read, and 4 on an SSD, which the
    /// kernel reports on Linux, so the expected maximum is read from the disk.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_bulk_add_runs_no_more_proofs_than_the_recheck_limit() {
        let _alone = THREADED_PROOFS.lock().await;
        use std::sync::atomic::Ordering::SeqCst;
        let s = crate::api::testing::state("pathclaim-cap");
        let dir = s.dir.join("movies");
        std::fs::create_dir_all(dir.join("Film")).unwrap();
        let video: Vec<u8> = (0..32_768u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(dir.join("Film").join("a.mkv"), &video).unwrap();
        std::fs::write(dir.join("Film").join("a.nfo"), b"notes v0........").unwrap();
        PROOFS_NOW.store(0, SeqCst);
        PROOFS_MAX.store(0, SeqCst);
        PROOFS_DONE.store(0, SeqCst);
        let held_a = typhon_engine::torrent::recheck_slot().await;
        let held_b = typhon_engine::torrent::recheck_slot().await;
        THREADED.with(|t| t.set(true));
        for i in 0..5 {
            let nfo = format!("notes v{i}........");
            add(
                &s,
                &torrent_over(
                    "Film",
                    &[("a.mkv", &video), ("a.nfo", nfo.as_bytes())],
                    16384,
                ),
                &dir,
                true,
                false,
            )
            .unwrap();
        }
        THREADED.with(|t| t.set(false));
        for _ in 0..400 {
            if PROOFS_DONE.load(SeqCst) >= 4 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        drop((held_a, held_b));
        assert_eq!(PROOFS_DONE.load(SeqCst), 4, "the proofs did not all run");
        let max = PROOFS_MAX.load(SeqCst);
        let limit = typhon_engine::torrent::disk_count(&typhon_engine::torrent::disk_key(&dir));
        assert!(
            (1..=limit).contains(&max),
            "{max} proofs were reading one disk at once, the limit per disk is {limit}"
        );
    }

    /// ⭐ A torrent moved to another engine while its proof waited for its
    /// turn (a client adding to one engine and moving it to the other right
    /// away, behind a selection recheck) landed stopped at 0 %: its proof,
    /// tied to the engine it left, found nothing there when the turn came, and
    /// the copy that landed was never proven, checked or started. The proof
    /// now follows it: the copy reads as waiting for its check from the move
    /// on, and the proof links, checks and starts it where it landed.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_torrent_moved_while_its_proof_waits_is_proven_where_it_lands() {
        let _alone = THREADED_PROOFS.lock().await;
        use std::sync::atomic::Ordering::SeqCst;
        const KEY: &str = "0123456789abcdef0123456789abcdef";
        let s = crate::api::testing::state_from(
            "pathclaim-follow",
            &format!("[daemon]\napi_key = \"{KEY}\"\n"),
        );
        let dir = s.dir.join("movies");
        std::fs::create_dir_all(dir.join("Film")).unwrap();
        let video: Vec<u8> = (0..32_768u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(dir.join("Film").join("a.mkv"), &video).unwrap();
        std::fs::write(dir.join("Film").join("a.nfo"), b"team notes v1...").unwrap();
        add(
            &s,
            &torrent_over(
                "Film",
                &[("a.mkv", &video), ("a.nfo", b"team notes v1...")],
                16384,
            ),
            &dir,
            true,
            true,
        )
        .unwrap();

        // Its disk is busy: B's proof waits for its turn.
        let key = typhon_engine::torrent::disk_key(&dir);
        let mut busy = Vec::new();
        for _ in 0..typhon_engine::torrent::disk_count(&key) {
            busy.push(typhon_engine::torrent::disk_slot(&key).await);
        }
        THREADED.with(|t| t.set(true));
        let b = add(
            &s,
            &torrent_over(
                "Film",
                &[("a.mkv", &video), ("a.nfo", b"follower notes!!")],
                16384,
            ),
            &dir,
            false,
            false,
        )
        .unwrap();
        THREADED.with(|t| t.set(false));
        let ih = crate::store::hex20(&b).unwrap();
        let hoard = s.state.engines.get("hoard").unwrap().manager.clone();
        assert!(hoard.get(&ih).unwrap().held_for_proof(), "its proof waits");

        let resp = crate::api::post_torrent_engine(
            axum::extract::State(s.state.clone()),
            axum::extract::Path(b.clone()),
            axum::extract::RawQuery(None),
            crate::api::testing::keyed(KEY),
            r#"{"engine":"race"}"#.to_string(),
        )
        .await;
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        assert!(hoard.get(&ih).is_none(), "hoard let it go");
        let race = s.state.engines.get("race").unwrap().manager.clone();
        let landed = race.get(&ih).expect("race holds it");
        assert!(
            landed.held_for_proof(),
            "the copy that landed waits for the proof, it is not just stopped"
        );

        drop(busy);
        for _ in 0..400 {
            if !landed.held_for_proof() && !landed.rechecking.load(SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(!landed.held_for_proof(), "the proof ran");
        assert!(!landed.rechecking.load(SeqCst), "and the check after it");
        assert_eq!(
            landed.picker.get().unwrap().lock().unwrap().num_have(),
            2,
            "the video was linked and checked on race: only the .nfo is to fetch"
        );
        assert!(
            !landed.is_paused.load(SeqCst),
            "started, as the add asked, on race"
        );
        assert!(recent()
            .iter()
            .any(|e| e.info_hash == b && e.action == "proven" && e.engine == "race"));
    }

    /// A torrent stopped while its proof waits for its turn stayed under
    /// Checking and offered Start: the stop did nothing visible, and the
    /// proof went on to link, check and start it once the disk was free. The
    /// stop calls the proof off: the torrent reads as stopped at once, and
    /// when the turn comes the proof leaves without touching it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_torrent_stopped_while_its_proof_waits_reads_stopped_and_stays_so() {
        let _alone = THREADED_PROOFS.lock().await;
        use std::sync::atomic::Ordering::SeqCst;
        PROOFS_NOW.store(0, SeqCst);
        PROOFS_DONE.store(0, SeqCst);
        let s = crate::api::testing::state("pathclaim-stop-queued");
        let dir = s.dir.join("movies");
        std::fs::create_dir_all(dir.join("Film")).unwrap();
        let video: Vec<u8> = (0..32_768u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(dir.join("Film").join("a.mkv"), &video).unwrap();
        std::fs::write(dir.join("Film").join("a.nfo"), b"team notes v1...").unwrap();
        add(
            &s,
            &torrent_over(
                "Film",
                &[("a.mkv", &video), ("a.nfo", b"team notes v1...")],
                16384,
            ),
            &dir,
            true,
            true,
        )
        .unwrap();

        // Its disk is busy: B's proof waits for its turn.
        let key = typhon_engine::torrent::disk_key(&dir);
        let mut busy = Vec::new();
        for _ in 0..typhon_engine::torrent::disk_count(&key) {
            busy.push(typhon_engine::torrent::disk_slot(&key).await);
        }
        THREADED.with(|t| t.set(true));
        let b = add(
            &s,
            &torrent_over(
                "Film",
                &[("a.mkv", &video), ("a.nfo", b"stopped notes!!!")],
                16384,
            ),
            &dir,
            false,
            false,
        )
        .unwrap();
        THREADED.with(|t| t.set(false));
        let ih = crate::store::hex20(&b).unwrap();
        let hoard = s.state.engines.get("hoard").unwrap().manager.clone();
        let t = hoard.get(&ih).unwrap();
        assert!(t.held_for_proof(), "its proof waits");
        assert_eq!(
            typhon_engine::rpc::dispatch::torrent_core(&t).state,
            "checking_files",
            "it reads as checking while it waits"
        );

        crate::api::apply_pause_to_engine(&s.state, "hoard", &b, true);
        assert!(!t.held_for_proof(), "the stop called the proof off");
        assert_ne!(
            typhon_engine::rpc::dispatch::torrent_core(&t).state,
            "checking_files",
            "a stopped torrent does not stay under Checking"
        );
        assert!(t.is_paused.load(SeqCst));

        // The disk is free: the job gets its turn, sees the stop and leaves.
        drop(busy);
        for _ in 0..200 {
            if !t.waiting_for_check() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(!t.waiting_for_check(), "the job never left the queue");
        // A proof that wrongly went on takes 200 ms under test (`run_queued`).
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(
            (PROOFS_NOW.load(SeqCst), PROOFS_DONE.load(SeqCst)),
            (0, 0),
            "the proof ran after the stop"
        );
        assert!(
            t.is_paused.load(SeqCst) && !t.rechecking.load(SeqCst),
            "the stopped torrent was started or checked"
        );
        assert!(!recent()
            .iter()
            .any(|e| e.info_hash == b && e.action == "proven"));
    }

    /// Move `hash` from hoard to race the way the move route does, landing
    /// at `save_path` when given, at the moment its proof has read its files.
    fn move_after_the_read(
        s: &crate::api::testing::TestState,
        hash: &str,
        save_path: Option<PathBuf>,
    ) {
        let state = s.state.clone();
        let h = hash.to_string();
        after_reads().lock().unwrap().insert(
            hash.to_string(),
            Box::new(move || {
                let ih = crate::store::hex20(&h).unwrap();
                let src = state.engines.get("hoard").unwrap().manager.clone();
                let dst = state.engines.get("race").unwrap().manager.clone();
                let mut rd = src.export_state(&ih).expect("exported");
                if let Some(p) = &save_path {
                    rd.save_path = p.to_string_lossy().into_owned();
                }
                let blob = state
                    .store
                    .lock()
                    .unwrap()
                    .torrent_blob(&h)
                    .unwrap()
                    .unwrap();
                dst.import_state_bytes(&rd, &blob).expect("adopted");
                assert_eq!(
                    hand_over(&src.get(&ih).unwrap(), &dst.get(&ih).unwrap()),
                    1,
                    "the proof follows"
                );
                src.remove_torrent(&ih, true).expect("released");
                state
                    .store
                    .lock()
                    .unwrap()
                    .set_session(&h, "hoard", "race")
                    .unwrap();
            }),
        );
    }

    /// The cross-seed of `a_torrent_moved_while_its_proof_waits_...`, moved
    /// while its proof reads, to `save_path` when given. Returns its hash and
    /// the copy race holds once it is done.
    async fn moved_while_proven(
        tag: &str,
        save_path: Option<&str>,
    ) -> (crate::api::testing::TestState, String, Arc<TorrentState>) {
        use std::sync::atomic::Ordering::SeqCst;
        // An .nfo of the same size and its own words: a torrent of this test
        // alone, so no other test's proof meets the hook set for it.
        let own = format!("{:<16.16}", tag);
        let s = crate::api::testing::state(tag);
        let dir = s.dir.join("movies");
        std::fs::create_dir_all(dir.join("Film")).unwrap();
        let video: Vec<u8> = (0..32_768u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(dir.join("Film").join("a.mkv"), &video).unwrap();
        std::fs::write(dir.join("Film").join("a.nfo"), b"team notes v1...").unwrap();
        add(
            &s,
            &torrent_over(
                "Film",
                &[("a.mkv", &video), ("a.nfo", b"team notes v1...")],
                16384,
            ),
            &dir,
            true,
            true,
        )
        .unwrap();
        let bytes = torrent_over(
            "Film",
            &[("a.mkv", &video), ("a.nfo", own.as_bytes())],
            16384,
        );
        let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(&bytes).unwrap();
        let hash = typhon_engine::torrent::hex_encode(&meta.info_hash);
        move_after_the_read(&s, &hash, save_path.map(|p| s.dir.join(p)));
        // Asked to run once proven; proven inline, under test.
        let b = add(&s, &bytes, &dir, false, false).unwrap();
        assert_eq!(b, hash);
        let ih = crate::store::hex20(&b).unwrap();
        assert!(s
            .state
            .engines
            .get("hoard")
            .unwrap()
            .manager
            .get(&ih)
            .is_none());
        let landed = s
            .state
            .engines
            .get("race")
            .unwrap()
            .manager
            .get(&ih)
            .expect("race holds it");
        for _ in 0..400 {
            if !landed.held_for_proof() && !landed.rechecking.load(SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(!landed.held_for_proof(), "the proof ended");
        assert!(
            !landed.rechecking.load(SeqCst),
            "and so did the check after it"
        );
        (s, b, landed)
    }

    /// Moved while its proof reads, its files where they were: the proof
    /// finishes on the copy that landed, which is linked, checked and started
    /// there.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_torrent_moved_while_its_proof_reads_is_finished_where_it_lands() {
        use std::sync::atomic::Ordering::SeqCst;
        let (_s, b, landed) = moved_while_proven("pathclaim-midread", None).await;
        assert_eq!(
            landed.picker.get().unwrap().lock().unwrap().num_have(),
            2,
            "the video was linked and checked on race"
        );
        assert!(!landed.is_paused.load(SeqCst), "started, as the add asked");
        assert!(recent()
            .iter()
            .any(|e| e.info_hash == b && e.action == "proven" && e.engine == "race"));
    }

    /// Moved while its proof reads, to other files: what the proof read is
    /// not this copy's, so it is proven again where it landed -- and started
    /// once checked, as its add asked, though the first proof had stopped it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_torrent_proven_again_after_a_move_still_starts_as_its_add_asked() {
        use std::sync::atomic::Ordering::SeqCst;
        let (_s, _b, landed) = moved_while_proven("pathclaim-reproof", Some("elsewhere")).await;
        assert!(
            !landed.is_paused.load(SeqCst),
            "the add asked it to run: it runs, not stopped waiting for a Start"
        );
    }

    /// A move can hand its hold to a proof that then leaves without its last
    /// step: here it never runs at all, the torrent gone from the engine it
    /// looked in. The hold was dropped with it and the copy that landed sat
    /// stopped at 0 %. Every way out of a job now closes it: the copy is
    /// proven and checked where it landed, and started, as its add asked.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_hold_handed_to_a_proof_that_ends_early_is_not_lost() {
        use std::sync::atomic::Ordering::SeqCst;
        let s = crate::api::testing::state("pathclaim-early");
        let dir = s.dir.join("movies");
        std::fs::create_dir_all(dir.join("Early")).unwrap();
        let video: Vec<u8> = (0..32_768u32).map(|i| (i % 239) as u8).collect();
        std::fs::write(dir.join("Early").join("e.mkv"), &video).unwrap();
        let bytes = torrent_over("Early", &[("e.mkv", &video)], 16384);
        let b = add(&s, &bytes, &dir, true, true).unwrap();
        let ih = crate::store::hex20(&b).unwrap();
        let hoard = s.state.engines.get("hoard").unwrap().manager.clone();
        let race = s.state.engines.get("race").unwrap().manager.clone();
        let t = hoard.get(&ih).unwrap();
        let job = Job {
            follow: Follow::new(&b, Some(&t)),
            _hold: Some(t.hold_for_proof()),
            metainfo: Some(bytes.clone()),
            state: s.state.clone(),
            engine_id: "hoard".into(),
            hash: b.clone(),
            isolate_from: None,
            free: HashSet::new(),
            prove_in_place: Some(HashSet::new()),
            resume: true,
            rt: tokio::runtime::Handle::try_current().ok(),
        };

        // Moved the way the move route does it.
        let rd = hoard.export_state(&ih).unwrap();
        race.import_state_bytes(&rd, &bytes).unwrap();
        let landed = race.get(&ih).unwrap();
        assert_eq!(hand_over(&t, &landed), 1);
        hoard.remove_torrent(&ih, true).unwrap();
        s.state
            .store
            .lock()
            .unwrap()
            .set_session(&b, "hoard", "race")
            .unwrap();
        drop(t);
        // Leaves without running: nothing of its torrent in hoard.
        drop(job);
        assert!(
            landed.rechecking.load(SeqCst),
            "the copy that landed is checked, not left stopped at 0 %"
        );

        for _ in 0..400 {
            if !landed.held_for_proof() && !landed.rechecking.load(SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(!landed.rechecking.load(SeqCst), "the check ended");
        assert!(
            !landed.is_paused.load(SeqCst),
            "and started, as its add asked"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_same_size_file_is_linked_only_once_proven() {
        // Same video, an .nfo of the same length with other words in it.
        let s = crate::api::testing::state("pathclaim-link");
        let dir = s.dir.join("movies");
        std::fs::create_dir_all(dir.join("Film")).unwrap();
        let video: Vec<u8> = (0..32_768u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(dir.join("Film").join("a.mkv"), &video).unwrap();
        std::fs::write(dir.join("Film").join("a.nfo"), b"team notes v1...").unwrap();
        add(
            &s,
            &torrent_over(
                "Film",
                &[("a.mkv", &video), ("a.nfo", b"team notes v1...")],
                16384,
            ),
            &dir,
            true,
            true,
        )
        .unwrap();

        let b = add(
            &s,
            &torrent_over(
                "Film",
                &[("a.mkv", &video), ("a.nfo", b"uploader notes!!")],
                16384,
            ),
            &dir,
            true,
            false,
        )
        .unwrap();
        let root = dir.join(format!("Film [{}]", &b[..8])).join("Film");
        assert!(
            root.join("a.mkv").exists(),
            "the proven video was not linked: {:?}",
            recent()
                .iter()
                .filter(|e| e.info_hash == b)
                .collect::<Vec<_>>()
        );
        assert!(!root.join("a.nfo").exists(), "an unproven .nfo was linked");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let x = std::fs::metadata(dir.join("Film").join("a.mkv")).unwrap();
            let y = std::fs::metadata(root.join("a.mkv")).unwrap();
            assert_eq!(x.ino(), y.ino(), "linked, not copied");
        }
        assert_eq!(
            std::fs::read(dir.join("Film").join("a.nfo")).unwrap(),
            b"team notes v1..."
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn refuse_mode_refuses_and_says_why() {
        let s = crate::api::testing::state_from(
            "pathclaim-refuse",
            "[dedup]\npath_collision = \"refuse\"\n",
        );
        let dir = s.dir.join("d");
        std::fs::create_dir_all(dir.join("P")).unwrap();
        std::fs::write(dir.join("P").join("x.bin"), [1u8; 100]).unwrap();
        add(
            &s,
            &torrent_over("P", &[("x.bin", &[1u8; 100])], 16384),
            &dir,
            true,
            true,
        )
        .unwrap();
        let err = add(
            &s,
            &torrent_over("P", &[("x.bin", &[2u8; 120])], 16384),
            &dir,
            false,
            false,
        )
        .unwrap_err();
        assert!(err.contains("already another torrent's"), "{err}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_same_bytes_from_another_tracker_share_the_path() {
        // Cross-seeding: identical pieces and files, another info hash.
        let s = crate::api::testing::state("pathclaim-xseed");
        let dir = s.dir.join("d");
        std::fs::create_dir_all(dir.join("P")).unwrap();
        let data = [7u8; 5000];
        std::fs::write(dir.join("P").join("x.bin"), data).unwrap();
        add(
            &s,
            &salted("P", &[("x.bin", &data)], 16384, "one"),
            &dir,
            true,
            true,
        )
        .unwrap();
        let b = add(
            &s,
            &salted("P", &[("x.bin", &data)], 16384, "two"),
            &dir,
            true,
            true,
        )
        .unwrap();
        assert_eq!(engine_save_path(&s, &b), dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_recheck_never_fetches_over_a_file_another_torrent_holds() {
        // The state production is already in: two torrents sharing a path
        // with different bytes (legacy mode reproduces it). Verify on the
        // second must hold it, not fetch over the first one's file.
        let s = crate::api::testing::state_from(
            "pathclaim-guard",
            "[dedup]\npath_collision = \"legacy\"\n",
        );
        let dir = s.dir.join("d");
        std::fs::create_dir_all(dir.join("P")).unwrap();
        std::fs::write(dir.join("P").join("x.nfo"), b"the first notes!").unwrap();
        add(
            &s,
            &torrent_over("P", &[("x.nfo", b"the first notes!")], 16384),
            &dir,
            true,
            true,
        )
        .unwrap();
        let b = add(
            &s,
            &torrent_over("P", &[("x.nfo", b"other notes, 16B")], 16384),
            &dir,
            true,
            true,
        )
        .unwrap();
        assert_eq!(engine_save_path(&s, &b), dir, "legacy mode shares the path");

        let mgr = s.state.engines.get("hoard").unwrap().manager.clone();
        let ih = crate::store::hex20(&b).unwrap();
        mgr.start_torrent(&ih).unwrap();
        let t = mgr.get(&ih).unwrap();
        assert!(!t.is_paused.load(std::sync::atomic::Ordering::Relaxed));
        guarded_recheck(&s.state, "hoard", &t).unwrap();
        assert!(
            t.is_paused.load(std::sync::atomic::Ordering::Relaxed),
            "it was let loose"
        );
        assert_eq!(
            t.status.load(std::sync::atomic::Ordering::Relaxed),
            typhon_engine::torrent::meta::TorrentStatus::Error as u8,
            "held without saying why"
        );
        assert!(recent()
            .iter()
            .any(|e| e.info_hash == b && e.action == "held"));
        assert_eq!(
            std::fs::read(dir.join("P").join("x.nfo")).unwrap(),
            b"the first notes!"
        );
    }

    /// A torrent placed beside another one's files says so in its detail, with
    /// the folder it was asked for: a file it misses, put back by hand next to
    /// the other copy, is never read, and nothing told the user where it goes.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_detail_of_an_isolated_torrent_names_the_folder_it_was_asked_for() {
        use tower::ServiceExt;
        let s = crate::api::testing::state_from(
            "pathclaim-isolated-detail",
            "[daemon]\napi_key = \"k-isolated\"\n",
        );
        let dir = s.dir.join("d");
        std::fs::create_dir_all(dir.join("Film")).unwrap();
        let video: Vec<u8> = (0..32_768u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(dir.join("Film").join("a.mkv"), &video).unwrap();
        // Another tracker's copy seeds the video from the folder; this one
        // also has an .nfo nobody holds.
        let b = add(
            &s,
            &torrent_over("Film", &[("a.mkv", &video)], 16384),
            &dir,
            false,
            true,
        )
        .unwrap();
        let a = add(
            &s,
            &torrent_over(
                "Film",
                &[("a.mkv", &video), ("a.nfo", b"release notes...")],
                16384,
            ),
            &dir,
            false,
            false,
        )
        .unwrap();
        let detail = |hash: String| {
            let state = s.state.clone();
            async move {
                let req = axum::http::Request::builder()
                    .uri(format!("/api/hoard/torrents/{hash}"))
                    .header("X-API-Key", "k-isolated")
                    .body(axum::body::Body::empty())
                    .unwrap();
                let resp = crate::api::router(state).oneshot(req).await.unwrap();
                assert_eq!(resp.status(), axum::http::StatusCode::OK);
                let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
                    .await
                    .unwrap();
                serde_json::from_slice::<serde_json::Value>(&body).unwrap()
            }
        };
        let d = detail(a.clone()).await;
        assert_eq!(
            d["save_path"].as_str().map(PathBuf::from),
            Some(dir.join(format!("Film [{}]", &a[..8]))),
            "placed beside the other copy"
        );
        assert_eq!(
            d["isolated_from"].as_str().map(PathBuf::from),
            Some(dir.clone()),
            "and says where it was asked for: {d}"
        );
        assert!(
            detail(b).await["isolated_from"].is_null(),
            "a torrent where it was put says nothing"
        );
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_linked_from_the_library_is_proven_before_a_download() {
        // Nobody's torrent, but a second name in the *arr library: a
        // download over it would rewrite the library copy too.
        let s = crate::api::testing::state("pathclaim-foreign");
        let dir = s.dir.join("d");
        let lib = s.dir.join("library");
        std::fs::create_dir_all(dir.join("P")).unwrap();
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::write(dir.join("P").join("ep.mkv"), [3u8; 20_000]).unwrap();
        std::fs::hard_link(dir.join("P").join("ep.mkv"), lib.join("ep.mkv")).unwrap();

        // Other bytes at that path: held, nothing written.
        let other = add(
            &s,
            &torrent_over("P", &[("ep.mkv", &[4u8; 20_000])], 16384),
            &dir,
            false,
            false,
        )
        .unwrap();
        assert_eq!(
            engine_save_path(&s, &other),
            dir,
            "proven in place, not isolated"
        );
        let t = s
            .state
            .engines
            .get("hoard")
            .unwrap()
            .manager
            .get(&crate::store::hex20(&other).unwrap())
            .unwrap();
        assert!(
            t.is_paused.load(std::sync::atomic::Ordering::Relaxed),
            "asked to run, must stay held"
        );
        assert!(recent()
            .iter()
            .any(|e| e.info_hash == other && e.action == "held"));
        assert_eq!(
            std::fs::read(lib.join("ep.mkv")).unwrap(),
            vec![3u8; 20_000]
        );

        // Start, as after a restart forgot the proof: asked again, still held.
        crate::api::apply_pause_to_engine(&s.state, "hoard", &other, false);
        assert!(
            t.is_paused.load(std::sync::atomic::Ordering::Relaxed),
            "Start let it write over the library"
        );
        assert_eq!(
            std::fs::read(lib.join("ep.mkv")).unwrap(),
            vec![3u8; 20_000]
        );
    }

    /// Every turn of the disk under `dir`, held: a check asked meanwhile
    /// waits in the queue until they are dropped.
    async fn hold_disk(dir: &Path) -> Vec<tokio::sync::OwnedSemaphorePermit> {
        let key = typhon_engine::torrent::disk_key(dir);
        let mut turns = Vec::new();
        for _ in 0..typhon_engine::torrent::disk_count(&key) {
            turns.push(typhon_engine::torrent::disk_slot(&key).await);
        }
        turns
    }

    /// While the verdict of a check is awaited -- queued behind a busy disk --
    /// the torrent downloads nothing: it is not a download, asks for no
    /// piece, and has fetched no byte. Then, the disk free, it is a seed.
    async fn assert_nothing_downloaded_until_verdict(
        t: &Arc<TorrentState>,
        turns: Vec<tokio::sync::OwnedSemaphorePermit>,
    ) {
        use std::sync::atomic::Ordering::SeqCst;
        use typhon_engine::torrent::meta::TorrentStatus;
        for _ in 0..4 {
            assert!(t.rechecking.load(SeqCst), "the check is queued");
            assert!(!t.is_paused.load(SeqCst), "asked to run, not held");
            assert_ne!(
                status_of(t),
                TorrentStatus::Downloading as u8,
                "it downloads while its check waits"
            );
            assert_eq!(status_of(t), TorrentStatus::Checking as u8);
            assert_eq!(t.total_downloaded.load(SeqCst), 0);
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        drop(turns);
        settled(t).await;
        assert_eq!(status_of(t), TorrentStatus::Seeding as u8);
        assert_eq!(t.total_downloaded.load(SeqCst), 0);
        assert!(missing(t).is_empty(), "the check found it all on disk");
    }

    /// ⭐ Files in the *arr library (a second name, nlink 2) that nobody
    /// else's torrent names are proven before the torrent runs, which holds
    /// it stopped; the proof ends, the check is asked and the torrent
    /// started. With the disk busy the check waits, and the start used to make
    /// the held, never-verified torrent a download that fetched all of it
    /// while the check waited (1.3 TB on 50 torrents whose data was there).
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_hardlinked_torrent_does_not_download_while_its_check_waits_for_the_disk() {
        let s = crate::api::testing::state("pathclaim-linkq");
        let dir = s.dir.join("d");
        let lib = s.dir.join("library");
        std::fs::create_dir_all(dir.join("P")).unwrap();
        std::fs::create_dir_all(&lib).unwrap();
        let data: Vec<u8> = (0..40_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(dir.join("P").join("ep.mkv"), &data).unwrap();
        std::fs::hard_link(dir.join("P").join("ep.mkv"), lib.join("ep.mkv")).unwrap();
        assert_eq!(
            std::os::unix::fs::MetadataExt::nlink(
                &std::fs::metadata(dir.join("P").join("ep.mkv")).unwrap()
            ),
            2
        );
        let bytes = torrent_over("P", &[("ep.mkv", &data)], 16384);
        wire_one(&s, &bytes);
        let turns = hold_disk(&dir).await;
        let hash = add(&s, &bytes, &dir, false, false).unwrap();
        let t = held(&s, &hash);
        assert_eq!(engine_save_path(&s, &hash), dir, "proven in place");
        assert_nothing_downloaded_until_verdict(&t, turns).await;
        assert_eq!(std::fs::read(lib.join("ep.mkv")).unwrap(), data);
    }

    /// The same, with no hardlink: a check simply queued behind a busy disk
    /// does not let the started torrent download before its verdict.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_torrent_does_not_download_while_its_check_waits_for_the_disk() {
        let s = crate::api::testing::state("pathclaim-plainq");
        let dir = s.dir.join("d");
        std::fs::create_dir_all(dir.join("P")).unwrap();
        let data: Vec<u8> = (0..40_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(dir.join("P").join("ep.mkv"), &data).unwrap();
        let bytes = torrent_over("P", &[("ep.mkv", &data)], 16384);
        wire_one(&s, &bytes);
        let turns = hold_disk(&dir).await;
        let hash = add(&s, &bytes, &dir, false, false).unwrap();
        let t = held(&s, &hash);
        assert_nothing_downloaded_until_verdict(&t, turns).await;
    }

    /// A single-file torrent (`length` in the info dict, no `files`).
    fn single_over(name: &str, data: &[u8], salt: &str) -> Vec<u8> {
        use sha1::{Digest, Sha1};
        let mut pieces = Vec::new();
        for chunk in data.chunks(16384) {
            pieces.extend_from_slice(&Sha1::digest(chunk));
        }
        let mut v = Vec::new();
        v.extend_from_slice(
            format!(
                "d4:infod6:lengthi{}e4:name{}:{name}12:piece lengthi16384e6:pieces{}:",
                data.len(),
                name.len(),
                pieces.len()
            )
            .as_bytes(),
        );
        v.extend_from_slice(&pieces);
        v.extend_from_slice(format!("6:x-salt{}:{salt}ee", salt.len()).as_bytes());
        v
    }

    /// The store lookup must find exactly what walking every torrent finds,
    /// on the shapes that make it non-trivial: a torrent rooted above ours,
    /// one rooted inside it, a sibling under the same name, one two levels
    /// deep, an unrelated one, one whose store row spells its root rather than
    /// its save path (the Internet Archive layout) -- and after a move.
    #[tokio::test(flavor = "multi_thread")]
    // A one-off shape; naming it would add an alias that nothing else uses.
    #[allow(clippy::type_complexity)]
    async fn the_store_lookup_finds_what_the_full_walk_finds() {
        let s = crate::api::testing::state_from(
            "pathclaim-index",
            "[dedup]\npath_collision = \"legacy\"\n",
        );
        let t = s.dir.join("t");
        let lib = t.join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        let fixtures: Vec<(Vec<u8>, PathBuf)> = vec![
            (
                torrent_over(
                    "Pack",
                    &[("a.mkv", &[1u8; 300]), ("sub/b.nfo", &[2u8; 30])],
                    16384,
                ),
                lib.clone(),
            ),
            (
                salted("lib", &[("Pack/a.mkv", &[1u8; 300])], 16384, "above"),
                t.clone(),
            ),
            (
                single_over("a.mkv", &[3u8; 400], "inside"),
                lib.join("Pack"),
            ),
            (
                single_over("b.nfo", &[4u8; 30], "deep"),
                lib.join("Pack").join("sub"),
            ),
            (
                salted("Pack", &[("c.txt", &[5u8; 10])], 16384, "sibling"),
                lib.clone(),
            ),
            (
                salted("Other", &[("a.mkv", &[6u8; 300])], 16384, "unrelated"),
                lib.clone(),
            ),
            (
                salted("lib", &[("Pack/sub/b.nfo", &[7u8; 30])], 16384, "ia"),
                t.clone(),
            ),
        ];
        let mut hashes = Vec::new();
        for (bytes, save) in &fixtures {
            hashes.push(add(&s, bytes, save, true, true).unwrap());
        }
        // The Internet Archive layout: the store row names the item's own
        // folder, the engine its parent.
        {
            let store = s.state.store.lock().unwrap();
            store
                .set_save_path(&hashes[6], &t.join("lib").to_string_lossy())
                .unwrap();
        }
        let mgr = s.state.engines.get("hoard").unwrap().manager.clone();

        let compare = |label: &str| {
            for h in &hashes {
                let me = mgr.get(&crate::store::hex20(h).unwrap()).unwrap();
                let save = me.save_path.read().clone();
                let mine: HashSet<PathBuf> = files_of(&me.meta, &save)
                    .into_iter()
                    .map(|(a, _, _)| path_key(&a))
                    .collect();
                let top = if me.meta.multi_file {
                    Path::new(&me.meta.name)
                        .components()
                        .next()
                        .map(|c| c.as_os_str().to_os_string())
                } else {
                    me.meta.files[0]
                        .path
                        .components()
                        .next()
                        .map(|c| c.as_os_str().to_os_string())
                };
                let ih = me.meta.info_hash;
                let skip = move |o: &TorrentState| o.meta.info_hash == ih;
                let norm = |v: Vec<(Arc<TorrentState>, Vec<(PathBuf, u64)>)>| {
                    let mut v: Vec<(String, Vec<(PathBuf, u64)>)> = v
                        .into_iter()
                        .map(|(t, mut f)| {
                            f.sort();
                            (typhon_engine::torrent::hex_encode(&t.meta.info_hash), f)
                        })
                        .collect();
                    v.sort();
                    v
                };
                let fast = norm(crate::jobsrun::scan_claims(
                    &s.state,
                    &save,
                    top.as_deref(),
                    &mine,
                    &skip,
                ));
                let full = norm(crate::jobsrun::scan_claims_full(
                    &s.state,
                    &save,
                    top.as_deref(),
                    &mine,
                    &skip,
                ));
                assert_eq!(
                    fast,
                    full,
                    "{label}: lookup and walk disagree for {}",
                    &h[..8]
                );
            }
        };
        compare("as added");
        // The case the test exists for must be in the data: above, inside and
        // deep each share a file with the pack.
        let pack = mgr.get(&crate::store::hex20(&hashes[0]).unwrap()).unwrap();
        let mine: HashSet<PathBuf> = files_of(&pack.meta, &lib)
            .into_iter()
            .map(|(a, _, _)| path_key(&a))
            .collect();
        let ih = pack.meta.info_hash;
        let found = crate::jobsrun::scan_claims(
            &s.state,
            &lib,
            Some(std::ffi::OsStr::new("Pack")),
            &mine,
            &move |o: &TorrentState| o.meta.info_hash == ih,
        );
        assert_eq!(
            found.len(),
            4,
            "above, inside, deep, and the item whose store row spells its root"
        );

        // Moved, as a move does it: the engine and the store row together.
        let moved = &hashes[5];
        mgr.set_save_path(&crate::store::hex20(moved).unwrap(), &t.to_string_lossy())
            .unwrap();
        s.state
            .store
            .lock()
            .unwrap()
            .set_save_path(moved, &t.to_string_lossy())
            .unwrap();
        compare("after a move");
    }

    #[test]
    fn a_missing_source_proves_nothing() {
        let dir = std::env::temp_dir().join(format!("pathclaim-missing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let want = torrent_over("Pack", &[("a.mkv", &[1u8; 100])], 16384);
        let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(&want).unwrap();
        let candidates: HashSet<PathBuf> = [PathBuf::from("Pack/a.mkv")].into_iter().collect();
        assert!(prove(&meta, &dir, &candidates, &sha1_verify(&want)).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- a hold the user has dealt with ------------------------------------

    type Blobs = Arc<Mutex<HashMap<String, Vec<u8>>>>;

    /// Let the engine of `s` read the .torrent of each torrent added so far,
    /// so a recheck really verifies pieces.
    fn wire_blobs(s: &crate::api::testing::TestState) -> Blobs {
        let blobs: Blobs = Arc::new(Mutex::new(HashMap::new()));
        let b = blobs.clone();
        s.state
            .engines
            .get("hoard")
            .unwrap()
            .manager
            .set_blob_source(Arc::new(move |h: &str| b.lock().unwrap().get(h).cloned()));
        blobs
    }

    fn learn(blobs: &Blobs, hash: &str, bytes: &[u8]) {
        blobs
            .lock()
            .unwrap()
            .insert(hash.to_string(), bytes.to_vec());
    }

    fn held(s: &crate::api::testing::TestState, hash: &str) -> Arc<TorrentState> {
        s.state
            .engines
            .get("hoard")
            .unwrap()
            .manager
            .get(&crate::store::hex20(hash).unwrap())
            .unwrap()
    }

    /// The Verify button: the route, as the UI calls it.
    async fn press_verify(s: &crate::api::testing::TestState, hash: &str) {
        use tower::ServiceExt;
        // The add started a recheck of its own; let it finish, or its verdict
        // lands after the hold and the test measures the wrong thing.
        let t = held(s, hash);
        for _ in 0..200 {
            if !t.rechecking.load(std::sync::atomic::Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let req = axum::http::Request::builder()
            .method("POST")
            .uri(format!("/api/hoard/torrents/{hash}/verify"))
            .header("X-API-Key", "k-verify")
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = crate::api::router(s.state.clone())
            .oneshot(req)
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        for _ in 0..200 {
            tokio::time::sleep(Duration::from_millis(25)).await;
            if !t.rechecking.load(std::sync::atomic::Ordering::SeqCst) {
                break;
            }
        }
    }

    fn status_of(t: &TorrentState) -> u8 {
        t.status.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn is_error(t: &TorrentState) -> bool {
        status_of(t) == typhon_engine::torrent::meta::TorrentStatus::Error as u8
    }

    fn why(t: &TorrentState) -> String {
        t.error_msg.lock().unwrap().clone()
    }

    fn is_paused(t: &TorrentState) -> bool {
        t.is_paused.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn verify_cfg(name: &str) -> crate::api::testing::TestState {
        crate::api::testing::state_from(
            name,
            "[daemon]\napi_key = \"k-verify\"\n[dedup]\npath_collision = \"legacy\"\n",
        )
    }

    /// Another torrent names the video of this folder; this one has a small
    /// .nfo besides, and the video does not end on a piece boundary: its last
    /// piece holds the first bytes of the .nfo. The video on disk has a byte
    /// wrong inside its first piece: nothing proves it is this torrent's, so
    /// the torrent is held. (With every piece of its own right it would not
    /// be: see `a_piece_over_a_shared_video_writes_only_the_missing_file`.)
    async fn video_and_nfo(
        name: &str,
    ) -> (crate::api::testing::TestState, PathBuf, String, Vec<u8>) {
        let s = verify_cfg(name);
        let dir = s.dir.join("d");
        std::fs::create_dir_all(dir.join("Film")).unwrap();
        let video: Vec<u8> = (0..40_000u32).map(|i| (i % 251) as u8).collect();
        let mut damaged = video.clone();
        damaged[100] ^= 0xff;
        std::fs::write(dir.join("Film").join("a.mkv"), &damaged).unwrap();
        let blobs = wire_blobs(&s);
        let ta = torrent_over("Film", &[("a.mkv", &damaged)], 16384);
        let a = add(&s, &ta, &dir, true, true).unwrap();
        learn(&blobs, &a, &ta);
        let tb = torrent_over(
            "Film",
            &[("a.mkv", &video), ("a.nfo", b"release notes...")],
            16384,
        );
        let b = add(&s, &tb, &dir, false, false).unwrap();
        learn(&blobs, &b, &tb);
        (s, dir, b, video)
    }

    /// The Verify button on a held torrent whose video is right and whose
    /// .nfo the user has just put back: the torrent must come out of its hold.
    /// The proof used to refuse every piece that touched a file it was not
    /// proving, so a video sharing its last piece with the .nfo could never be
    /// proven -- whatever the user did to the disk.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_held_torrent_is_released_once_the_disk_is_right() {
        let (s, dir, b, video) = video_and_nfo("pathclaim-fixed-nfo").await;
        let t = held(&s, &b);
        let nfo = dir.join("Film").join("a.nfo");

        // The video is damaged and the .nfo is not there: a fetch would
        // rewrite the video the other torrent holds.
        press_verify(&s, &b).await;
        assert!(is_error(&t), "no .nfo, nothing proves the video");
        assert!(is_paused(&t));

        // A .nfo of the same size with other words: still held.
        std::fs::write(&nfo, b"other words....!").unwrap();
        press_verify(&s, &b).await;
        assert!(is_error(&t), "a wrong .nfo released the torrent");
        assert!(is_paused(&t));

        // The right ones: the whole torrent verifies and the hold is lifted.
        std::fs::write(dir.join("Film").join("a.mkv"), &video).unwrap();
        std::fs::write(&nfo, b"release notes...").unwrap();
        press_verify(&s, &b).await;
        assert!(
            !is_error(&t),
            "still held with the right bytes on disk: {}",
            why(&t)
        );
        assert!(why(&t).is_empty());
        assert!(crate::workers::holds_everything(&t), "not complete");
        assert_eq!(
            std::fs::read(dir.join("Film").join("a.mkv")).unwrap(),
            video
        );
    }

    /// A held torrent says why it is held: a file that is gone is not a file
    /// with other bytes, and the user fixes them differently.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_hold_says_what_is_wrong_with_the_files() {
        let (s, dir, b, _) = video_and_nfo("pathclaim-hold-reason").await;
        let t = held(&s, &b);
        std::fs::write(dir.join("Film").join("a.nfo"), b"other words....!").unwrap();
        press_verify(&s, &b).await;
        assert!(is_error(&t));
        let msg = why(&t);
        assert!(msg.contains("0 not on disk, 1 not matching"), "{msg}");
        assert!(msg.contains("Film/a.mkv"), "{msg}");
        assert!(
            msg.contains("held paused rather than overwrite them"),
            "{msg}"
        );

        std::fs::remove_file(dir.join("Film").join("a.nfo")).unwrap();
        std::fs::remove_file(dir.join("Film").join("a.mkv")).unwrap();
        press_verify(&s, &b).await;
        let msg = why(&t);
        assert!(is_error(&t));
        assert!(msg.contains("2 not on disk, 0 not matching"), "{msg}");
    }
    // ---- pieces that touch a file the torrent may not write ---------------

    /// What a file looks like to whoever else holds it: inode, modification
    /// time (ns) and contents.
    #[cfg(unix)]
    fn stamp(p: &Path) -> (u64, i64, i64, Vec<u8>) {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::metadata(p).unwrap();
        (
            m.ino(),
            m.mtime(),
            m.mtime_nsec(),
            std::fs::read(p).unwrap(),
        )
    }

    /// Back-date a file, so that any write to it moves its mtime.
    #[cfg(unix)]
    fn age(p: &Path) {
        let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
        f.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000))
            .unwrap();
    }

    /// Wait for the recheck an add starts to be over.
    async fn settled(t: &Arc<TorrentState>) {
        for _ in 0..400 {
            tokio::time::sleep(Duration::from_millis(25)).await;
            if !t.rechecking.load(std::sync::atomic::Ordering::SeqCst)
                && status_of(t) != typhon_engine::torrent::meta::TorrentStatus::Checking as u8
            {
                return;
            }
        }
        panic!("the recheck never ended");
    }

    /// The pieces the torrent does not hold, as numbers.
    fn missing(t: &TorrentState) -> Vec<u32> {
        let p = t.picker.get().unwrap().lock().unwrap();
        (0..t.meta.num_pieces())
            .filter(|i| !p.has_piece(*i))
            .collect()
    }

    /// Deliver each missing piece the way a peer does, from `stream` (every
    /// file of the torrent end to end). How many were delivered, and how many
    /// of them were owned.
    async fn fetch_missing(
        s: &crate::api::testing::TestState,
        t: &Arc<TorrentState>,
        stream: &[u8],
    ) -> (usize, usize) {
        let disk = s.state.engines.get("hoard").unwrap().manager.disk().clone();
        let plen = t.meta.piece_length as usize;
        let (mut sent, mut owned) = (0, 0);
        for p in missing(t) {
            let (a, b) = (
                p as usize * plen,
                ((p as usize + 1) * plen).min(stream.len()),
            );
            sent += 1;
            if typhon_engine::peer::download::commit_piece(t, &disk, p, stream[a..b].to_vec()).await
            {
                owned += 1;
            }
        }
        (sent, owned)
    }

    /// Let the engine read the .torrent of the one torrent a test adds.
    fn wire_one(s: &crate::api::testing::TestState, bytes: &[u8]) {
        let blob = bytes.to_vec();
        s.state
            .engines
            .get("hoard")
            .unwrap()
            .manager
            .set_blob_source(Arc::new(move |_: &str| Some(blob.clone())));
    }

    /// One video whose last piece holds the first bytes of its `.nfo`, the
    /// video hardlinked in a library, the `.nfo` nowhere. The video's bytes on
    /// disk are `on_disk`; the torrent describes `video`.
    #[cfg(unix)]
    async fn shared_video_missing_nfo(
        name: &str,
        video: &[u8],
        on_disk: &[u8],
    ) -> (
        crate::api::testing::TestState,
        PathBuf,
        PathBuf,
        Arc<TorrentState>,
        Vec<u8>,
    ) {
        let s = crate::api::testing::state(name);
        let dir = s.dir.join("d");
        let lib = s.dir.join("library");
        std::fs::create_dir_all(dir.join("Film")).unwrap();
        std::fs::create_dir_all(&lib).unwrap();
        let mkv = dir.join("Film").join("a.mkv");
        std::fs::write(&mkv, on_disk).unwrap();
        std::fs::hard_link(&mkv, lib.join("a.mkv")).unwrap();
        age(&mkv);
        let nfo = b"release notes...";
        let bytes = torrent_over("Film", &[("a.mkv", video), ("a.nfo", nfo)], 16384);
        wire_one(&s, &bytes);
        let hash = add(&s, &bytes, &dir, false, false).unwrap();
        let t = held(&s, &hash);
        settled(&t).await;
        let stream: Vec<u8> = video.iter().chain(nfo.iter()).copied().collect();
        (s, dir, lib, t, stream)
    }

    /// The video is right and shared, the last piece also holds the missing
    /// `.nfo`: the torrent fetches that piece, writes the `.nfo`, and does not
    /// write a byte of the video -- not even the same ones.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_piece_over_a_shared_video_writes_only_the_missing_file() {
        let video: Vec<u8> = (0..40_000u32).map(|i| (i % 251) as u8).collect();
        let (s, dir, lib, t, stream) =
            shared_video_missing_nfo("pathclaim-same", &video, &video).await;
        let before = stamp(&dir.join("Film").join("a.mkv"));
        assert!(
            !is_error(&t),
            "held although its only missing piece is an edge one: {}",
            why(&t)
        );
        assert_eq!(missing(&t), vec![2], "the video's own pieces verified");

        let (sent, owned) = fetch_missing(&s, &t, &stream).await;
        assert_eq!((sent, owned), (1, 1), "the edge piece was refused");
        assert!(!is_error(&t), "{}", why(&t));
        assert!(crate::workers::holds_everything(&t), "not complete");
        assert_eq!(
            std::fs::read(dir.join("Film").join("a.nfo")).unwrap(),
            b"release notes..."
        );
        assert_eq!(
            stamp(&dir.join("Film").join("a.mkv")),
            before,
            "the shared video was written to"
        );
        assert_eq!(
            stamp(&lib.join("a.mkv")),
            before,
            "and so was its other name"
        );
    }

    /// The same, but the video on disk differs from the torrent's in the very
    /// bytes the edge piece covers: every piece of its own verifies, the edge
    /// one cannot be written without changing the shared file. Refused, the
    /// file untouched byte for byte, the torrent in error.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_piece_that_would_change_a_shared_video_is_refused() {
        let video: Vec<u8> = (0..40_000u32).map(|i| (i % 251) as u8).collect();
        let mut other = video.clone();
        other[39_999] ^= 0xff;
        let (s, dir, lib, t, stream) =
            shared_video_missing_nfo("pathclaim-differs", &video, &other).await;
        let before = stamp(&dir.join("Film").join("a.mkv"));
        assert_eq!(before.3, other);

        let (sent, owned) = fetch_missing(&s, &t, &stream).await;
        assert_eq!((sent, owned), (1, 0), "the piece was accepted");
        assert!(is_error(&t), "no error");
        assert!(why(&t).contains("refused to overwrite"), "{}", why(&t));
        assert_eq!(
            stamp(&dir.join("Film").join("a.mkv")),
            before,
            "the shared video changed"
        );
        assert_eq!(stamp(&lib.join("a.mkv")), before);
        assert!(
            !dir.join("Film").join("a.nfo").exists(),
            "half a piece was written"
        );
    }

    /// The production case in small: a pack of episodes, each a video hardlinked
    /// in a library and an `.nfo` that is nowhere, a `.nfo` for the release
    /// besides; the pieces hold a video's tail, its `.nfo` and the next
    /// video's head. Held for good before; now it downloads what is missing and
    /// reaches 100 % without touching a video.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_pack_of_shared_videos_with_missing_nfos_completes() {
        let s = crate::api::testing::state("pathclaim-pack");
        let dir = s.dir.join("d");
        let lib = s.dir.join("library");
        std::fs::create_dir_all(&lib).unwrap();
        let nfo = |n: u8| -> Vec<u8> { (0..300u32).map(|i| (i as u8) ^ n).collect() };
        let video = |n: u8| -> Vec<u8> {
            (0..20_000u32)
                .map(|i| ((i * 7 + n as u32 * 31) % 251) as u8)
                .collect()
        };
        let mut files: Vec<(String, Vec<u8>)> = vec![("rel.nfo".into(), nfo(0))];
        for ep in 1..=3u8 {
            files.push((format!("ep{ep}/ep{ep}.mkv"), video(ep)));
            files.push((format!("ep{ep}/ep{ep}.nfo"), nfo(ep)));
        }
        let mut stamps = Vec::new();
        for ep in 1..=3u8 {
            let mkv = dir
                .join("Rel")
                .join(format!("ep{ep}"))
                .join(format!("ep{ep}.mkv"));
            std::fs::create_dir_all(mkv.parent().unwrap()).unwrap();
            std::fs::write(&mkv, video(ep)).unwrap();
            std::fs::hard_link(&mkv, lib.join(format!("ep{ep}.mkv"))).unwrap();
            age(&mkv);
            stamps.push((mkv.clone(), stamp(&mkv)));
        }
        let refs: Vec<(&str, &[u8])> = files
            .iter()
            .map(|(p, d)| (p.as_str(), d.as_slice()))
            .collect();
        let bytes = torrent_over("Rel", &refs, 4096);
        wire_one(&s, &bytes);
        let hash = add(&s, &bytes, &dir, false, false).unwrap();
        let t = held(&s, &hash);
        settled(&t).await;
        assert!(!is_error(&t), "held for good: {}", why(&t));
        assert!(!missing(&t).is_empty(), "the .nfo files are not there");

        let stream: Vec<u8> = files.iter().flat_map(|(_, d)| d.iter().copied()).collect();
        let (sent, owned) = fetch_missing(&s, &t, &stream).await;
        assert_eq!(sent, owned, "a piece was refused: {}", why(&t));
        assert!(missing(&t).is_empty());
        assert!(crate::workers::holds_everything(&t), "not at 100 %");
        assert!(!is_error(&t), "{}", why(&t));
        for (p, d) in &files {
            if p.ends_with(".nfo") {
                assert_eq!(&std::fs::read(dir.join("Rel").join(p)).unwrap(), d, "{p}");
            }
        }
        for (mkv, before) in stamps {
            assert_eq!(stamp(&mkv), before, "{mkv:?} was written to");
        }
    }
    /// The owner's scenario: torrent A in place with `movie1.mkv` and its
    /// `movie1.nfo`; torrent B under the same folder and file names with
    /// another `.nfo` (other bytes, other size) in a piece shared with the
    /// video. B gets a folder of its own, the video linked in (the same
    /// inode), downloads its own `.nfo`, completes -- and A is not touched.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn an_isolated_torrent_links_the_video_and_fetches_its_own_nfo() {
        let s = crate::api::testing::state("pathclaim-owner");
        let dir = s.dir.join("save");
        std::fs::create_dir_all(dir.join("movie1")).unwrap();
        let video: Vec<u8> = (0..40_000u32).map(|i| (i % 251) as u8).collect();
        let nfo1 = b"first release notes, 36 bytes...".to_vec();
        let nfo2 = b"another team's notes, a different length and other bytes".to_vec();
        let (mkv, nfo) = (dir.join("movie1/movie1.mkv"), dir.join("movie1/movie1.nfo"));
        std::fs::write(&mkv, &video).unwrap();
        std::fs::write(&nfo, &nfo1).unwrap();
        age(&mkv);
        age(&nfo);
        let a = add(
            &s,
            &torrent_over(
                "movie1",
                &[("movie1.mkv", &video), ("movie1.nfo", &nfo1)],
                16384,
            ),
            &dir,
            true,
            true,
        )
        .unwrap();
        let (mkv_before, nfo_before) = (stamp(&mkv), stamp(&nfo));

        let bytes_b = torrent_over(
            "movie1",
            &[("movie1.mkv", &video), ("movie1.nfo", &nfo2)],
            16384,
        );
        wire_one(&s, &bytes_b);
        let b = add(&s, &bytes_b, &dir, false, false).unwrap();
        let t = held(&s, &b);
        settled(&t).await;

        let own = dir.join(format!("movie1 [{}]", &b[..8]));
        assert_eq!(engine_save_path(&s, &b), own, "not isolated");
        assert_eq!(engine_save_path(&s, &a), dir);
        let linked = stamp(&own.join("movie1/movie1.mkv"));
        assert_eq!(linked.0, mkv_before.0, "the video was copied, not linked");
        assert!(!own.join("movie1/movie1.nfo").exists());
        assert!(!is_error(&t), "{}", why(&t));
        assert_eq!(missing(&t), vec![2], "only the shared piece is left");

        let stream: Vec<u8> = video.iter().chain(nfo2.iter()).copied().collect();
        let (sent, owned) = fetch_missing(&s, &t, &stream).await;
        assert_eq!((sent, owned), (1, 1), "{}", why(&t));
        assert!(crate::workers::holds_everything(&t), "not at 100 %");
        assert_eq!(
            std::fs::read(own.join("movie1/movie1.nfo")).unwrap(),
            nfo2,
            "B's own .nfo"
        );
        assert_eq!(stamp(&mkv), mkv_before, "A's video moved");
        assert_eq!(stamp(&nfo), nfo_before, "A's .nfo moved");
        assert_eq!(nfo_before.3, nfo1);
        assert_eq!(
            stamp(&own.join("movie1/movie1.mkv")).3,
            video,
            "the linked video changed"
        );
    }
    /// Flat torrents in one folder (`movies/`), the way a library keeps them:
    /// A is `movieA.mkv` + `info.nfo`, complete; `movieB.mkv` sits there too,
    /// named by no torrent. B will be `movieB.mkv` + an `info.nfo` of the same
    /// size as A's, which isolates it.
    #[cfg(unix)]
    async fn flat_library(
        name: &str,
    ) -> (crate::api::testing::TestState, PathBuf, Vec<u8>, Vec<u8>) {
        let movie_b: Vec<u8> = (0..32_768u32).map(|i| (i % 251) as u8).collect();
        let (s, dir, nfo_a) = flat_library_over(name, &movie_b);
        (s, dir, movie_b, nfo_a)
    }

    /// `flat_library` with `movie_b` on the disk, of any size.
    #[cfg(unix)]
    fn flat_library_over(
        name: &str,
        movie_b: &[u8],
    ) -> (crate::api::testing::TestState, PathBuf, Vec<u8>) {
        let s = crate::api::testing::state(name);
        let dir = s.dir.join("movies");
        std::fs::create_dir_all(&dir).unwrap();
        let movie_a: Vec<u8> = (0..20_000u32).map(|i| (i % 241) as u8).collect();
        let nfo_a = b"release notes of the first one.".to_vec();
        std::fs::write(dir.join("movieA.mkv"), &movie_a).unwrap();
        std::fs::write(dir.join("info.nfo"), &nfo_a).unwrap();
        std::fs::write(dir.join("movieB.mkv"), movie_b).unwrap();
        let ta = torrent_over(
            "movies",
            &[("movieA.mkv", &movie_a), ("info.nfo", &nfo_a)],
            16384,
        );
        add(&s, &ta, &s.dir, true, true).unwrap();
        (s, dir, nfo_a)
    }

    /// B over `movieB.mkv` and `nfo`, added for real; the folder it got.
    #[cfg(unix)]
    async fn add_movie_b(
        s: &crate::api::testing::TestState,
        dir: &Path,
        movie_b: &[u8],
        nfo: &[u8],
    ) -> (Arc<TorrentState>, PathBuf) {
        let tb = torrent_over(
            "movies",
            &[("movieB.mkv", movie_b), ("info.nfo", nfo)],
            16384,
        );
        // Read before the add: it starts a check of its own.
        wire_one(s, &tb);
        let b = add(s, &tb, dir.parent().unwrap(), false, false).unwrap();
        let t = held(s, &b);
        settled(&t).await;
        let own_root = engine_save_path(s, &b);
        assert_ne!(own_root, dir.parent().unwrap(), "not isolated");
        assert_eq!(
            own_root,
            dir.parent().unwrap().join(format!("movies [{}]", &b[..8]))
        );
        (t, own_root.join("movies"))
    }

    /// The measured case: the film B names is on the disk and no torrent has
    /// it, but B is isolated because of an `.nfo` it shares with A by name and
    /// size. The film is B's to reuse: linked into its folder, so only the
    /// `.nfo` is left to download.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn an_isolated_torrent_reuses_a_file_on_disk_that_nobody_names() {
        use std::os::unix::fs::MetadataExt;
        let (s, dir, movie_b, nfo_a) = flat_library("pathclaim-free-reuse").await;
        let other_nfo: Vec<u8> = nfo_a.iter().map(|c| c ^ 0x20).collect();
        let (t, own) = add_movie_b(&s, &dir, &movie_b, &other_nfo).await;
        let linked = own.join("movieB.mkv");
        assert_eq!(
            std::fs::metadata(&linked)
                .expect("movieB.mkv not linked")
                .ino(),
            std::fs::metadata(dir.join("movieB.mkv")).unwrap().ino(),
            "copied, not linked"
        );
        assert!(!own.join("info.nfo").exists(), "A's .nfo came along");
        assert!(!is_error(&t), "{}", why(&t));
        assert_eq!(missing(&t), vec![2], "only the .nfo is left");
        assert!(recent().iter().any(|e| e.action == "proven"
            && e.detail.contains(
                "1 of 1 file(s) of its own on disk linked on the same proof, 0 not, to download"
            )));
        assert_eq!(std::fs::read(dir.join("info.nfo")).unwrap(), nfo_a);
    }

    /// Same, the `.nfo` being the very same bytes as A's: proven, linked, and
    /// B is complete with nothing to download.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn an_isolated_torrent_with_every_file_on_disk_is_complete() {
        let (s, dir, movie_b, nfo_a) = flat_library("pathclaim-free-complete").await;
        let (t, own) = add_movie_b(&s, &dir, &movie_b, &nfo_a).await;
        assert!(own.join("movieB.mkv").exists());
        assert!(own.join("info.nfo").exists());
        assert!(!is_error(&t), "{}", why(&t));
        assert!(missing(&t).is_empty(), "{:?}", missing(&t));
    }

    /// A file at its original path that another torrent names, whatever size
    /// that one expects, is not B's to take: no link.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_another_torrent_names_at_another_size_is_not_linked() {
        let (s, dir, movie_b, nfo_a) = flat_library("pathclaim-free-claimed").await;
        let tc = torrent_over(
            "movies",
            &[("movieB.mkv", b"a much shorter file".as_slice())],
            16384,
        );
        add(&s, &tc, &s.dir, true, true).unwrap();
        let other_nfo: Vec<u8> = nfo_a.iter().map(|c| c ^ 0x20).collect();
        let (t, own) = add_movie_b(&s, &dir, &movie_b, &other_nfo).await;
        assert!(
            std::fs::symlink_metadata(own.join("movieB.mkv")).is_err(),
            "a file another torrent names was linked"
        );
        assert_eq!(missing(&t), vec![0, 1, 2]);
    }

    /// A symbolic link at the original path is not a file to link.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_symlink_at_the_original_path_is_not_linked() {
        let (s, dir, movie_b, nfo_a) = flat_library("pathclaim-free-symlink").await;
        let real = s.dir.join("elsewhere.mkv");
        std::fs::write(&real, &movie_b).unwrap();
        std::fs::remove_file(dir.join("movieB.mkv")).unwrap();
        std::os::unix::fs::symlink(&real, dir.join("movieB.mkv")).unwrap();
        let other_nfo: Vec<u8> = nfo_a.iter().map(|c| c ^ 0x20).collect();
        let (t, own) = add_movie_b(&s, &dir, &movie_b, &other_nfo).await;
        assert!(
            std::fs::symlink_metadata(own.join("movieB.mkv")).is_err(),
            "a symlink was linked"
        );
        assert_eq!(missing(&t), vec![0, 1, 2]);
    }

    /// A file nobody names whose size is not the one B declares (another
    /// release, a truncated copy) is not B's file: no link, the original left
    /// as it was, and B downloads the whole film into its own folder.
    #[cfg(unix)]
    async fn a_free_file_of_another_size_is_not_linked(name: &str, on_disk: Vec<u8>) {
        let (s, dir, movie_b, nfo_a) = flat_library(name).await;
        let original = dir.join("movieB.mkv");
        std::fs::write(&original, &on_disk).unwrap();
        age(&original);
        let before = stamp(&original);
        let other_nfo: Vec<u8> = nfo_a.iter().map(|c| c ^ 0x20).collect();
        let (t, own) = add_movie_b(&s, &dir, &movie_b, &other_nfo).await;
        assert!(
            std::fs::symlink_metadata(own.join("movieB.mkv")).is_err(),
            "a file of another size was linked"
        );
        assert_eq!(missing(&t), vec![0, 1, 2]);
        assert_eq!(stamp(&original), before, "the original changed");
        let stream: Vec<u8> = movie_b.iter().chain(other_nfo.iter()).copied().collect();
        let (sent, owned) = fetch_missing(&s, &t, &stream).await;
        assert_eq!((sent, owned), (3, 3), "{}", why(&t));
        assert_eq!(std::fs::read(own.join("movieB.mkv")).unwrap(), movie_b);
        assert_eq!(
            stamp(&original),
            before,
            "the download reached the original"
        );
        assert!(missing(&t).is_empty());
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_shorter_free_file_is_not_linked() {
        let short: Vec<u8> = (0..20_000u32).map(|i| (i % 251) as u8).collect();
        a_free_file_of_another_size_is_not_linked("pathclaim-free-short", short).await;
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_longer_free_file_is_not_linked() {
        let long: Vec<u8> = (0..40_000u32).map(|i| (i % 251) as u8).collect();
        a_free_file_of_another_size_is_not_linked("pathclaim-free-long", long).await;
    }

    /// A free file of the right size that is not proven (`on_disk`) is not
    /// linked: B downloads it into its own folder and finishes, and the
    /// original stays as it was, inode and bytes.
    #[cfg(unix)]
    async fn an_unproven_free_file_is_downloaded_not_linked(name: &str, on_disk: Vec<u8>) {
        let (s, dir, movie_b, nfo_a) = flat_library(name).await;
        let original = dir.join("movieB.mkv");
        std::fs::write(&original, &on_disk).unwrap();
        age(&original);
        let before = stamp(&original);
        let other_nfo: Vec<u8> = nfo_a.iter().map(|c| c ^ 0x20).collect();
        let (t, own) = add_movie_b(&s, &dir, &movie_b, &other_nfo).await;
        assert!(
            std::fs::symlink_metadata(own.join("movieB.mkv")).is_err(),
            "an unproven free file was linked"
        );
        assert_eq!(missing(&t), vec![0, 1, 2], "{}", why(&t));

        let stream: Vec<u8> = movie_b.iter().chain(other_nfo.iter()).copied().collect();
        let (sent, owned) = fetch_missing(&s, &t, &stream).await;
        assert_eq!((sent, owned), (3, 3), "{}", why(&t));
        assert!(!is_error(&t), "{}", why(&t));
        assert!(missing(&t).is_empty());
        assert_eq!(std::fs::read(own.join("movieB.mkv")).unwrap(), movie_b);
        assert_eq!(stamp(&original), before, "the original was rewritten");
        assert_eq!(std::fs::read(&original).unwrap(), on_disk);
    }

    /// One wrong piece out of the file: not linked, downloaded, B finishes.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_free_file_with_a_wrong_piece_is_downloaded_not_linked() {
        let movie_b: Vec<u8> = (0..32_768u32).map(|i| (i % 251) as u8).collect();
        let mut wrong = movie_b.clone();
        wrong[20_000] ^= 0xff;
        an_unproven_free_file_is_downloaded_not_linked("pathclaim-free-badpiece", wrong).await;
    }

    /// A preallocated leftover of a deleted torrent: the right size, zeros.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_preallocated_leftover_is_downloaded_not_linked() {
        an_unproven_free_file_is_downloaded_not_linked("pathclaim-free-zeros", vec![0u8; 32_768])
            .await;
    }

    /// A file nobody names but that has another name (a library copy imported
    /// as a hardlink) is not linked: a download into B's folder must not be
    /// able to touch that inode. Neither after the check nor after the right
    /// pieces arrive.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_free_file_with_another_name_is_not_linked() {
        let (s, dir, movie_b, nfo_a) = flat_library("pathclaim-free-multilink").await;
        let original = dir.join("movieB.mkv");
        let library = s.dir.join("library");
        std::fs::create_dir_all(&library).unwrap();
        let mut other: Vec<u8> = movie_b.iter().map(|b| b ^ 0x5a).collect();
        other[0] = 1;
        std::fs::write(&original, &other).unwrap();
        std::fs::hard_link(&original, library.join("film.mkv")).unwrap();
        age(&original);
        let before = stamp(&original);
        let other_nfo: Vec<u8> = nfo_a.iter().map(|c| c ^ 0x20).collect();
        let (t, own) = add_movie_b(&s, &dir, &movie_b, &other_nfo).await;
        assert!(
            std::fs::symlink_metadata(own.join("movieB.mkv")).is_err(),
            "a file with another name was linked"
        );
        assert_eq!(missing(&t), vec![0, 1, 2]);
        assert_eq!(stamp(&original), before);
        assert_eq!(stamp(&library.join("film.mkv")), before);
        let stream: Vec<u8> = movie_b.iter().chain(other_nfo.iter()).copied().collect();
        let (sent, owned) = fetch_missing(&s, &t, &stream).await;
        assert_eq!((sent, owned), (3, 3), "{}", why(&t));
        assert_eq!(std::fs::read(own.join("movieB.mkv")).unwrap(), movie_b);
        assert_eq!(stamp(&original), before, "the library copy changed");
        assert_eq!(stamp(&library.join("film.mkv")), before);
    }

    /// B's plan said movieB.mkv was nobody's; before its proof gets a slot,
    /// another torrent names that path. The link is not made.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_named_while_the_proof_waits_is_not_linked() {
        let _alone = THREADED_PROOFS.lock().await;
        let (s, dir, movie_b, nfo_a) = flat_library("pathclaim-free-window").await;
        let other_nfo: Vec<u8> = nfo_a.iter().map(|c| c ^ 0x20).collect();
        let tb = torrent_over(
            "movies",
            &[("movieB.mkv", &movie_b), ("info.nfo", &other_nfo)],
            16384,
        );
        wire_one(&s, &tb);
        let held_a = typhon_engine::torrent::recheck_slot().await;
        let held_b = typhon_engine::torrent::recheck_slot().await;
        THREADED.with(|t| t.set(true));
        let b = add(&s, &tb, &s.dir, false, false).unwrap();
        THREADED.with(|t| t.set(false));
        let tc = torrent_over(
            "movies",
            &[("movieB.mkv", b"a much shorter file".as_slice())],
            16384,
        );
        add(&s, &tc, &s.dir, true, true).unwrap();
        wire_one(&s, &tb);
        drop((held_a, held_b));
        tokio::time::sleep(Duration::from_millis(400)).await;
        let t = held(&s, &b);
        settled(&t).await;
        let own = engine_save_path(&s, &b).join("movies");
        assert_ne!(own, dir, "not isolated");
        assert!(
            std::fs::symlink_metadata(own.join("movieB.mkv")).is_err(),
            "a file named since the plan was linked"
        );
        assert_eq!(std::fs::read(dir.join("movieB.mkv")).unwrap(), movie_b);
    }

    /// B's film for the edge cases: 40 000 bytes over pieces of 16 384, so its
    /// last piece (2) also holds the first bytes of B's `info.nfo`, a file B
    /// does not have. Pieces 0 and 1 are the film's own.
    #[cfg(unix)]
    fn unaligned_movie_b() -> Vec<u8> {
        (0..40_000u32).map(|i| (i % 251) as u8 + 1).collect()
    }

    /// The `.nfo` of B: A's, other bytes, the same size (which isolates B).
    #[cfg(unix)]
    fn other_nfo_of(nfo_a: &[u8]) -> Vec<u8> {
        nfo_a.iter().map(|c| c ^ 0x20).collect()
    }

    /// An unaligned free film that is right: proven by its own pieces, linked,
    /// and the edge piece it shares with the `.nfo` writes the `.nfo` alone.
    /// B finishes, the film never written.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn an_unaligned_free_film_is_linked_and_only_the_nfo_is_fetched() {
        use std::os::unix::fs::MetadataExt;
        let movie_b = unaligned_movie_b();
        let (s, dir, nfo_a) = flat_library_over("pathclaim-free-unaligned-ok", &movie_b);
        let original = dir.join("movieB.mkv");
        age(&original);
        let before = stamp(&original);
        let other_nfo = other_nfo_of(&nfo_a);
        let (t, own) = add_movie_b(&s, &dir, &movie_b, &other_nfo).await;
        assert_eq!(
            stamp(&own.join("movieB.mkv")).0,
            before.0,
            "the film was not linked"
        );
        assert!(!is_error(&t), "{}", why(&t));
        assert_eq!(missing(&t), vec![2], "only the edge piece is left");

        let stream: Vec<u8> = movie_b.iter().chain(other_nfo.iter()).copied().collect();
        let (sent, owned) = fetch_missing(&s, &t, &stream).await;
        assert_eq!((sent, owned), (1, 1), "{}", why(&t));
        assert!(!is_error(&t), "{}", why(&t));
        assert!(crate::workers::holds_everything(&t), "not at 100 %");
        assert_eq!(std::fs::read(own.join("info.nfo")).unwrap(), other_nfo);
        assert_eq!(stamp(&original), before, "the film was written to");
        assert_eq!(stamp(&own.join("movieB.mkv")), before);
        assert_eq!(std::fs::metadata(&original).unwrap().nlink(), 2);
        assert_eq!(std::fs::read(dir.join("info.nfo")).unwrap(), nfo_a);
    }

    /// The case the interior proof lets through: a free film whose own pieces
    /// verify but whose edge bytes are wrong (here zeros, a preallocated
    /// leftover stopped just short of the end). It is linked; the edge piece,
    /// once fetched, cannot be written without changing it. The link is undone
    /// -- B's name removed, never the original -- the film's pieces count as
    /// missing again and are downloaded into a new file of B's folder. B
    /// finishes, not in error, and the original is the same inode with the
    /// same bytes, back to a single name.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_linked_free_film_with_a_wrong_edge_is_unlinked_and_downloaded() {
        use std::os::unix::fs::MetadataExt;
        let movie_b = unaligned_movie_b();
        let mut on_disk = movie_b.clone();
        on_disk[32_768..].fill(0);
        let (s, dir, nfo_a) = flat_library_over("pathclaim-free-unaligned-edge", &on_disk);
        let original = dir.join("movieB.mkv");
        age(&original);
        let before = stamp(&original);
        let other_nfo = other_nfo_of(&nfo_a);
        let (t, own) = add_movie_b(&s, &dir, &movie_b, &other_nfo).await;
        let mine = own.join("movieB.mkv");
        assert_eq!(stamp(&mine).0, before.0, "the film was not linked");
        assert_eq!(missing(&t), vec![2], "the interior was not proven");

        // The edge piece: refused over the linked film, which is then given
        // up -- its own pieces are missing again, the piece itself is held.
        let stream: Vec<u8> = movie_b.iter().chain(other_nfo.iter()).copied().collect();
        let (sent, owned) = fetch_missing(&s, &t, &stream).await;
        assert_eq!((sent, owned), (1, 1), "the edge piece: {}", why(&t));
        assert!(!is_error(&t), "B in error: {}", why(&t));
        assert_eq!(missing(&t), vec![0, 1], "the film's pieces still counted");
        assert_eq!(stamp(&original), before, "the original was written to");
        assert_eq!(std::fs::metadata(&original).unwrap().nlink(), 1);
        assert_ne!(
            std::fs::metadata(&mine).unwrap().ino(),
            before.0,
            "B's film is still the original"
        );

        // The rest of the film, into B's new file.
        let (sent, owned) = fetch_missing(&s, &t, &stream).await;
        assert_eq!((sent, owned), (2, 2), "{}", why(&t));
        assert!(!is_error(&t), "{}", why(&t));
        assert!(missing(&t).is_empty());
        assert!(crate::workers::holds_everything(&t), "not at 100 %");
        assert_eq!(std::fs::read(&mine).unwrap(), movie_b);
        assert_eq!(std::fs::metadata(&mine).unwrap().nlink(), 1);
        assert_eq!(std::fs::read(own.join("info.nfo")).unwrap(), other_nfo);
        assert_eq!(stamp(&original), before, "the original changed");
        assert_eq!(std::fs::read(&original).unwrap(), on_disk);
        assert_eq!(std::fs::read(dir.join("info.nfo")).unwrap(), nfo_a);
        // Three pieces went into the new file: settled once, not three times,
        // and still marked given up, so every write opened the file fresh
        // rather than through a cached handle a racing read could have left
        // on the original.
        let f = t.free_links().expect("the free link was not recorded");
        let f = f.lock();
        let rel = std::path::Path::new("movies/movieB.mkv");
        assert_eq!(f.settlements, 1, "settled at every piece");
        assert!(f.settled.contains(rel));
        assert!(f.undone.contains(rel), "no longer written fresh");
    }

    /// The same film after a restart: what the proof job set (the guard, the
    /// free links, the verdicts) is forgotten, the link with its two names is
    /// still there. The edge piece is compared and refused as for any shared
    /// file: B in error, nothing written, no name removed.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_linked_free_film_with_a_wrong_edge_after_a_restart_is_refused() {
        use std::os::unix::fs::MetadataExt;
        let movie_b = unaligned_movie_b();
        let mut on_disk = movie_b.clone();
        on_disk[32_768..].fill(0);
        let (s, dir, nfo_a) = flat_library_over("pathclaim-free-edge-restart", &on_disk);
        let original = dir.join("movieB.mkv");
        age(&original);
        let before = stamp(&original);
        let other_nfo = other_nfo_of(&nfo_a);
        let (t, own) = add_movie_b(&s, &dir, &movie_b, &other_nfo).await;
        let mine = own.join("movieB.mkv");
        assert_eq!(stamp(&mine).0, before.0, "the film was not linked");
        t.set_free_links(PathBuf::new(), HashSet::new());
        t.guard_files(HashSet::new());
        t.forget_write_verdicts();

        let stream: Vec<u8> = movie_b.iter().chain(other_nfo.iter()).copied().collect();
        let (sent, owned) = fetch_missing(&s, &t, &stream).await;
        assert_eq!((sent, owned), (1, 0), "the piece was accepted");
        assert!(is_error(&t), "no error");
        assert!(why(&t).contains("refused to overwrite"), "{}", why(&t));
        assert_eq!(missing(&t), vec![2]);
        assert_eq!(stamp(&mine), before, "B's link went or changed");
        assert_eq!(stamp(&original), before, "the original changed");
        assert_eq!(std::fs::metadata(&original).unwrap().nlink(), 2);
        assert!(!own.join("info.nfo").exists(), "half a piece was written");
    }

    /// The way out is for a free file alone. A film another torrent names,
    /// linked into B's folder on its interior, whose edge bytes differ: the
    /// edge piece is refused as before -- B in error, nothing written, B's
    /// name for the film kept, A's file untouched.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_linked_claimed_film_with_a_wrong_edge_is_still_refused() {
        use std::os::unix::fs::MetadataExt;
        let s = crate::api::testing::state("pathclaim-claimed-edge");
        let dir = s.dir.join("save");
        std::fs::create_dir_all(dir.join("movie1")).unwrap();
        let video = unaligned_movie_b();
        let mut a_video = video.clone();
        a_video[32_768..].fill(0);
        let nfo1 = b"first release notes, 36 bytes...".to_vec();
        let nfo2 = b"another team's notes, a different length and other bytes".to_vec();
        let (mkv, nfo) = (dir.join("movie1/movie1.mkv"), dir.join("movie1/movie1.nfo"));
        std::fs::write(&mkv, &a_video).unwrap();
        std::fs::write(&nfo, &nfo1).unwrap();
        age(&mkv);
        age(&nfo);
        add(
            &s,
            &torrent_over(
                "movie1",
                &[("movie1.mkv", &a_video), ("movie1.nfo", &nfo1)],
                16384,
            ),
            &dir,
            true,
            true,
        )
        .unwrap();
        let (mkv_before, nfo_before) = (stamp(&mkv), stamp(&nfo));

        let bytes_b = torrent_over(
            "movie1",
            &[("movie1.mkv", &video), ("movie1.nfo", &nfo2)],
            16384,
        );
        wire_one(&s, &bytes_b);
        let b = add(&s, &bytes_b, &dir, false, false).unwrap();
        let t = held(&s, &b);
        settled(&t).await;
        let own = dir.join(format!("movie1 [{}]", &b[..8]));
        assert_eq!(engine_save_path(&s, &b), own, "not isolated");
        let mine = own.join("movie1/movie1.mkv");
        assert_eq!(stamp(&mine).0, mkv_before.0, "the video was not linked");
        assert_eq!(missing(&t), vec![2]);

        let stream: Vec<u8> = video.iter().chain(nfo2.iter()).copied().collect();
        let (sent, owned) = fetch_missing(&s, &t, &stream).await;
        assert_eq!((sent, owned), (1, 0), "the piece was accepted");
        assert!(is_error(&t), "no error");
        assert!(why(&t).contains("refused to overwrite"), "{}", why(&t));
        assert_eq!(missing(&t), vec![2], "pieces were given up");
        assert_eq!(stamp(&mine), mkv_before, "B's name for the video went");
        assert_eq!(std::fs::metadata(&mkv).unwrap().nlink(), 2);
        assert_eq!(stamp(&mkv), mkv_before, "A's video changed");
        assert_eq!(stamp(&nfo), nfo_before, "A's .nfo changed");
        assert!(
            !own.join("movie1/movie1.nfo").exists(),
            "half a piece was written"
        );
    }

    /// The diagnostic counts the files that are not where the torrent expects
    /// them -- guarded or not -- and cites them first: a video loose in the
    /// parent folder is absent, and the one thing that does not match is only
    /// the last of the three.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_hold_counts_and_names_the_files_missing_from_their_place() {
        let s = verify_cfg("pathclaim-hold-absent");
        let dir = s.dir.join("d");
        std::fs::create_dir_all(dir.join("Film")).unwrap();
        let video: Vec<u8> = (0..40_000u32).map(|i| (i % 251) as u8).collect();
        let second: Vec<u8> = (0..20_000u32).map(|i| (i % 241) as u8).collect();
        let mut damaged = video.clone();
        damaged[100] ^= 0xff;
        std::fs::write(dir.join("Film").join("a.mkv"), &damaged).unwrap();
        // The second video is there, but a folder up: not at its place.
        std::fs::write(dir.join("b.mkv"), &second).unwrap();
        let blobs = wire_blobs(&s);
        let ta = torrent_over("Film", &[("a.mkv", &damaged)], 16384);
        let a = add(&s, &ta, &dir, true, true).unwrap();
        learn(&blobs, &a, &ta);
        let tb = torrent_over(
            "Film",
            &[
                ("a.mkv", &video),
                ("ep2/b.mkv", &second),
                ("a.nfo", b"release notes..."),
            ],
            16384,
        );
        let b = add(&s, &tb, &dir, false, false).unwrap();
        learn(&blobs, &b, &tb);
        let t = held(&s, &b);
        press_verify(&s, &b).await;
        assert!(is_error(&t));
        let msg = why(&t);
        assert!(msg.contains("2 not on disk, 1 not matching"), "{msg}");
        assert!(msg.contains("first: Film/ep2/b.mkv"), "{msg}");
        assert!(
            msg.contains("3 file(s) are missing or cannot be proven"),
            "{msg}"
        );
    }

    /// Where the link count is not known to the engine, a file proven by its
    /// interior alone is not accepted: the old rule holds.
    #[test]
    fn an_interior_only_proof_is_refused_where_links_are_not_seen() {
        let one: HashSet<PathBuf> = [PathBuf::from("a.mkv")].into_iter().collect();
        assert_eq!(accepted_interior(one.clone(), true), one);
        assert!(accepted_interior(one, false).is_empty());
        assert_eq!(INTERIOR_ONLY_OK, cfg!(unix));
    }
    /// Where names fold (Windows), `Été.mkv` and `été.mkv` are one file, and
    /// so are folders spelled in another case: the claim has to see a torrent
    /// whose name or save path differs from ours only by case, whether it is
    /// asked of the index or by walking every torrent.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_claim_sees_a_torrent_whose_name_or_folder_differs_only_by_case() {
        let s = verify_cfg("pathclaim-case");
        let dir = s.dir.join("Lib");
        std::fs::create_dir_all(&dir).unwrap();
        let data: Vec<u8> = (0..20_000u32).map(|i| (i % 241) as u8).collect();
        std::fs::write(dir.join("Été.mkv"), &data).unwrap();
        add(
            &s,
            &torrent_over("Lib", &[("Été.mkv", &data)], 16384),
            &s.dir,
            true,
            true,
        )
        .unwrap();
        let folds = path_key(Path::new("Été")) == path_key(Path::new("été"));
        let want = usize::from(folds);
        for (root, name) in [
            (dir.clone(), "été.mkv"),
            (s.dir.join("lib"), "Été.mkv"),
            (s.dir.join("lib"), "été.mkv"),
        ] {
            let mine: HashSet<PathBuf> = [path_key(&root.join(name))].into_iter().collect();
            let skip = |_: &TorrentState| false;
            let std_name = std::ffi::OsStr::new(name);
            let fast = crate::jobsrun::scan_claims(&s.state, &root, Some(std_name), &mine, &skip);
            let full =
                crate::jobsrun::scan_claims_full(&s.state, &root, Some(std_name), &mine, &skip);
            assert_eq!(full.len(), want, "walk: {root:?} {name}");
            assert_eq!(fast.len(), want, "lookup: {root:?} {name}");
        }
    }

    #[test]
    fn path_key_ignores_trailing_dot_space_and_default_stream() {
        let base = path_key(Path::new("Show/film.mkv"));
        for alias in [
            "Show/film.mkv.",
            "Show/film.mkv ",
            "Show/film.mkv::$DATA",
            "Show/film.mkv. .",
        ] {
            assert_eq!(path_key(Path::new(alias)), base, "{alias}");
        }
        assert_ne!(path_key(Path::new("Show/film2.mkv")), base);
        let claim = Claimant {
            info_hash: "a".into(),
            identical: false,
            files: vec![(PathBuf::from("Show/film.mkv"), 10)],
        };
        let o = overlap(&[(PathBuf::from("Show/film.mkv."), 20)], &[claim]);
        assert_eq!(o.conflicts.len(), 1);
    }

    #[test]
    fn names_and_prefixes_compare_the_way_path_key_does() {
        use std::ffi::OsStr;
        let folds = path_key(Path::new("A")) == path_key(Path::new("a"));
        assert_eq!(name_eq(OsStr::new("Été"), OsStr::new("été")), folds);
        assert!(name_eq(OsStr::new("été"), OsStr::new("été")));
        assert!(!name_eq(OsStr::new("a"), OsStr::new("b")));
        let (long, short) = (Path::new("/Data/Lib/x"), Path::new("/data/lib"));
        assert_eq!(path_starts_with(long, short), folds);
        assert!(path_starts_with(long, Path::new("/Data/Lib")));
        assert!(!path_starts_with(short, long));
        assert!(!path_starts_with(
            Path::new("/Data/Library"),
            Path::new("/Data/Lib")
        ));
    }

    /// The probe the write path asks names the files another torrent holds
    /// without listing a folder of the store: it reads no `rows_by_save_path`
    /// (counted), and gives the answer the full scan gives. Through the disk, a
    /// piece of a torrent that was never proven is then refused over such a
    /// file, which nothing but its single link told apart from the torrent's own.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_write_probe_asks_no_folder_scan_and_protects_a_claimed_file() {
        let s = verify_cfg("pathclaim-probe");
        install_claim_probe(&s.state);
        let dir = s.dir.join("d");
        std::fs::create_dir_all(dir.join("P")).unwrap();
        let first: Vec<u8> = (0..20_000u32).map(|i| (i % 241) as u8).collect();
        let second: Vec<u8> = (0..20_000u32).map(|i| (i % 239) as u8).collect();
        std::fs::write(dir.join("P").join("x.bin"), &first).unwrap();
        add(
            &s,
            &torrent_over("P", &[("x.bin", &first)], 16384),
            &dir,
            true,
            true,
        )
        .unwrap();
        // Many torrents in the same folder, none of them on the same name.
        for n in 0..30u32 {
            let name = format!("other{n}");
            std::fs::create_dir_all(dir.join(&name)).unwrap();
            add(
                &s,
                &torrent_over(&name, &[("y.bin", &[n as u8; 100])], 16384),
                &dir,
                true,
                true,
            )
            .unwrap();
        }
        let tb = torrent_over("P", &[("x.bin", &second)], 16384);
        wire_one(&s, &tb);
        let b = add(&s, &tb, &dir, false, false).unwrap();
        let t = held(&s, &b);
        settled(&t).await;

        let roots = Mutex::new(Arc::new(SharedRoots::default()));
        let build = Mutex::new(());
        let rows = || crate::store::ROWS_BY_SAVE_PATH_CALLS.with(|c| c.get());
        let before = rows();
        let got = protected_files_indexed(&s.state, &t, &roots, &build);
        assert_eq!(rows(), before, "the probe listed a folder");
        let want: HashSet<PathBuf> = [PathBuf::from("P/x.bin")].into_iter().collect();
        assert_eq!(got, want);
        assert_eq!(protected_files(&s.state, &t), want, "the full scan differs");
        assert!(rows() > before, "the counter does not count");

        // Never proven (legacy add), and the file has one link: only the claim
        // protects it.
        let stream: Vec<u8> = second.clone();
        let (sent, owned) = fetch_missing(&s, &t, &stream).await;
        assert!(sent > 0);
        assert_eq!(
            owned, 0,
            "a piece was written over the other torrent's file"
        );
        assert_eq!(
            std::fs::read(dir.join("P").join("x.bin")).unwrap(),
            first,
            "the other torrent's file changed"
        );
        assert!(why(&t).contains("refused to overwrite"), "{}", why(&t));
    }
    /// The common production case: a torrent injected into the folder of another
    /// one that is already seeding it, file with ONE link, the roots index of
    /// the write probe built BEFORE the injection (a third torrent wrote an
    /// existing file a moment earlier). `legacy` is the operator's opt-out of
    /// isolation (the add shares the path and nothing proves anything);
    /// otherwise the add isolates and links, and `drop_guard` forgets what the
    /// proof job set, as a restart does.
    ///
    /// The first piece of B that touches A's file: bytes that are the same are
    /// not written (inode, mtime, contents of A's file unchanged) and the piece
    /// counts; a byte of difference refuses it, the file intact.
    #[cfg(unix)]
    async fn inject(name: &str, legacy: bool, differ: bool, drop_guard: bool) {
        let s = if legacy {
            verify_cfg(name)
        } else {
            crate::api::testing::state(name)
        };
        install_claim_probe(&s.state);
        let blobs = wire_blobs(&s);
        let dir = s.dir.join("d");
        std::fs::create_dir_all(dir.join("P")).unwrap();
        std::fs::create_dir_all(dir.join("C")).unwrap();
        let video: Vec<u8> = (0..40_000u32).map(|i| (i % 251) as u8).collect();
        let mut on_disk = video.clone();
        if differ {
            on_disk[39_999] ^= 0xff;
        }
        let mkv = dir.join("P").join("x.bin");
        std::fs::write(&mkv, &on_disk).unwrap();
        age(&mkv);
        let ta = torrent_over("P", &[("x.bin", &on_disk)], 16384);
        let a = add(&s, &ta, &dir, true, true).unwrap();
        learn(&blobs, &a, &ta);
        let before = stamp(&mkv);
        assert_eq!(std::fs::metadata(&mkv).unwrap().nlink_for_test(), 1);

        // A third torrent writes an existing file: the probe builds its index
        // now, with A in it and B not yet.
        let zed: Vec<u8> = (0..20_000u32).map(|i| (i % 233) as u8).collect();
        std::fs::write(dir.join("C").join("z.bin"), &zed[..100]).unwrap();
        let tc = torrent_over("C", &[("z.bin", &zed)], 16384);
        let c = add(&s, &tc, &dir, false, false).unwrap();
        learn(&blobs, &c, &tc);
        let tcs = held(&s, &c);
        settled(&tcs).await;
        let manager = s.state.engines.get("hoard").unwrap().manager.clone();
        manager.recheck(&tcs.info_hash).unwrap();
        settled(&tcs).await;
        let (sent, owned) = fetch_missing(&s, &tcs, &zed).await;
        assert!(
            sent > 0 && owned == sent,
            "the third torrent: {sent}/{owned}"
        );

        // B, by the real add, at the same path.
        let nfo = b"release notes...";
        let tb = torrent_over("P", &[("x.bin", &video), ("y.nfo", nfo)], 16384);
        let b = add(&s, &tb, &dir, false, false).unwrap();
        learn(&blobs, &b, &tb);
        let t = held(&s, &b);
        settled(&t).await;
        manager.recheck(&t.info_hash).unwrap();
        settled(&t).await;
        if drop_guard {
            t.guard_files(HashSet::new());
            t.forget_write_verdicts();
        }
        let stream: Vec<u8> = video.iter().chain(nfo.iter()).copied().collect();
        let (sent, owned) = fetch_missing(&s, &t, &stream).await;
        assert!(sent > 0, "nothing left to fetch");
        assert_eq!(stamp(&mkv), before.clone(), "A's file was written to");
        if differ {
            assert_eq!(owned, 0, "a piece over A's file was accepted");
            assert!(why(&t).contains("refused to overwrite"), "{}", why(&t));
        } else {
            assert_eq!(owned, sent, "refused: {}", why(&t));
            assert!(crate::workers::holds_everything(&t), "not complete");
        }
    }

    #[cfg(unix)]
    trait Nlink {
        fn nlink_for_test(&self) -> u64;
    }
    #[cfg(unix)]
    impl Nlink for std::fs::Metadata {
        fn nlink_for_test(&self) -> u64 {
            std::os::unix::fs::MetadataExt::nlink(self)
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn an_injected_torrent_does_not_write_the_same_bytes_into_a_seeding_one() {
        inject("pathclaim-inj-same-legacy", true, false, false).await;
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn an_injected_torrent_does_not_overwrite_a_seeding_one() {
        inject("pathclaim-inj-diff-legacy", true, true, false).await;
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn an_isolated_torrent_that_forgot_its_proof_still_compares() {
        inject("pathclaim-inj-same-iso", false, false, true).await;
        inject("pathclaim-inj-diff-iso", false, true, true).await;
    }
    /// Roots on one chain, in both directions: a season pack, a single episode
    /// saved in the pack's folder (its root is the pack's file), and a single
    /// file saved in a folder below the pack. Neither is the other's root, and
    /// each has one torrent on its key: the index must still find each from the
    /// others, and answer what the exact scan answers.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_index_finds_nested_roots_in_both_directions() {
        let s = verify_cfg("pathclaim-nested");
        let dir = s.dir.join("d");
        std::fs::create_dir_all(dir.join("Show").join("Season1")).unwrap();
        let bytes = |n: u32| -> Vec<u8> { (0..20_000u32).map(|i| (i % n) as u8).collect() };
        let (ep1, ep2, ep9) = (bytes(241), bytes(239), bytes(233));
        let pack = torrent_over(
            "Show",
            &[
                ("ep1.mkv", &ep1),
                ("ep2.mkv", &ep2),
                ("Season1/ep9.mkv", &ep9),
            ],
            16384,
        );
        let a = add(&s, &pack, &dir, true, true).unwrap();
        // Same sizes, other bytes, other places.
        let b = add(
            &s,
            &single_over("ep1.mkv", &bytes(229), "b"),
            &dir.join("Show"),
            true,
            true,
        )
        .unwrap();
        let e = add(
            &s,
            &single_over("ep9.mkv", &bytes(227), "e"),
            &dir.join("Show").join("Season1"),
            true,
            true,
        )
        .unwrap();

        let roots = Mutex::new(Arc::new(SharedRoots::default()));
        let build = Mutex::new(());
        let rows = || crate::store::ROWS_BY_SAVE_PATH_CALLS.with(|c| c.get());
        for (name, hash, want) in [
            ("the pack", &a, vec!["Show/ep1.mkv", "Show/Season1/ep9.mkv"]),
            ("the episode in the pack's folder", &b, vec!["ep1.mkv"]),
            ("the file below the pack", &e, vec!["ep9.mkv"]),
        ] {
            let t = held(&s, hash);
            let before = rows();
            let got = protected_files_indexed(&s.state, &t, &roots, &build);
            assert_eq!(rows(), before, "{name}: a folder was listed");
            let want: HashSet<PathBuf> = want.into_iter().map(PathBuf::from).collect();
            assert_eq!(got, want, "{name}");
            assert_eq!(protected_files(&s.state, &t), want, "{name}: the scan");
        }
    }
    /// A thousand single files in one category folder: the probe of any of them
    /// reads its own metainfo and nobody else's -- a single file has no
    /// descendants, and the torrents above it that do not name it are dropped
    /// before any metainfo is read. A torrent whose files no longer share a
    /// folder is looked up by each folder it uses, not by the category folder,
    /// and finds the one torrent that names its file.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_probe_among_a_thousand_single_files_reads_a_constant_number_of_metainfo() {
        let s = verify_cfg("pathclaim-thousand");
        let cat = s.dir.join("animes");
        std::fs::create_dir_all(&cat).unwrap();
        let mut first = String::new();
        for n in 0..1000u32 {
            let h = add(
                &s,
                &single_over(&format!("x{n}.mkv"), &[n as u8; 100], &n.to_string()),
                &cat,
                true,
                true,
            )
            .unwrap();
            if n == 0 {
                first = h;
            }
        }
        // A pack whose second file was moved out of its folder, and the torrent
        // that names the place it went to.
        let moved = add(
            &s,
            &torrent_over(
                "Pack",
                &[("a.mkv", &[1u8; 50]), ("b.mkv", &[2u8; 50])],
                16384,
            ),
            &cat,
            true,
            true,
        )
        .unwrap();
        held(&s, &moved)
            .meta
            .set_disk_rel(1, PathBuf::from("elsewhere/b.mkv"));
        add(
            &s,
            &torrent_over("elsewhere", &[("b.mkv", &[3u8; 50])], 16384),
            &cat,
            true,
            true,
        )
        .unwrap();

        let roots = Mutex::new(Arc::new(SharedRoots::default()));
        let build = Mutex::new(());
        let blobs = || crate::store::TORRENT_BLOB_READS.with(|c| c.get());
        let rows = || crate::store::ROWS_BY_SAVE_PATH_CALLS.with(|c| c.get());
        let (b0, r0) = (blobs(), rows());
        let got = protected_files_indexed(&s.state, &held(&s, &first), &roots, &build);
        assert!(got.is_empty());
        assert!(blobs() - b0 <= 1, "{} metainfo read", blobs() - b0);
        assert_eq!(rows(), r0);

        let (b0, r0) = (blobs(), rows());
        let t = held(&s, &moved);
        let got = protected_files_indexed(&s.state, &t, &roots, &build);
        assert!(blobs() - b0 <= 2, "{} metainfo read", blobs() - b0);
        assert_eq!(rows(), r0);
        let want: HashSet<PathBuf> = [PathBuf::from("elsewhere/b.mkv")].into_iter().collect();
        assert_eq!(got, want);
        assert_eq!(protected_files(&s.state, &t), want, "the scan differs");
    }

    /// Adding to a folder that already holds many torrents costs the same as
    /// adding to an empty one: the claim lookup returns the torrents of the
    /// new file's name, not every torrent of the folder. And a torrent whose
    /// file was renamed to that name is still found, and so is one whose
    /// store row was never indexed (the lookup then falls back to the folder).
    #[tokio::test(flavor = "multi_thread")]
    async fn an_add_examines_the_same_rows_however_many_torrents_the_folder_holds() {
        let s = verify_cfg("pathclaim-flat-add");
        let cat = s.dir.join("flat");
        std::fs::create_dir_all(&cat).unwrap();
        let rows = || crate::store::ROWS_BY_SAVE_PATH_ROWS.with(|c| c.get());
        // A folder torrent named like the category, saved one level up: every
        // add below asks about it (its entry is the next component of their
        // path), so each lookup returns one row however narrow it is, and a
        // counter stuck at 0 cannot pass for a constant cost.
        add(
            &s,
            &torrent_over("flat", &[("zz.bin", &[9u8; 50])], 16384),
            &s.dir,
            true,
            true,
        )
        .unwrap();
        let mut cost = Vec::new();
        let mut n = 0u32;
        for target in [20u32, 400] {
            while n < target {
                add(
                    &s,
                    &single_over(
                        &format!("x{n}.mkv"),
                        &[(n % 251) as u8; 100],
                        &n.to_string(),
                    ),
                    &cat,
                    true,
                    true,
                )
                .unwrap();
                n += 1;
            }
            let before = rows();
            add(
                &s,
                &single_over(&format!("probe{n}.mkv"), &[7u8; 100], &format!("p{n}")),
                &cat,
                true,
                true,
            )
            .unwrap();
            cost.push(rows() - before);
            n += 1;
        }
        assert!(cost[0] > 0, "the counter did not move: {cost:?}");
        assert_eq!(
            cost[0], cost[1],
            "rows examined per add grew with the folder: {cost:?}"
        );
        assert!(cost[1] <= 4, "{cost:?}");

        // A file renamed to the name a newcomer has is still found.
        let a = add(
            &s,
            &single_over("old.mkv", &[1u8; 100], "old"),
            &cat,
            true,
            true,
        )
        .unwrap();
        held(&s, &a).meta.set_disk_rel(0, PathBuf::from("new.mkv"));
        let mine: HashSet<PathBuf> = [path_key(&cat.join("new.mkv"))].into_iter().collect();
        let found = crate::jobsrun::scan_claims(
            &s.state,
            &cat,
            Some(std::ffi::OsStr::new("new.mkv")),
            &mine,
            &|_: &TorrentState| false,
        );
        assert_eq!(found.len(), 1, "the renamed file was not found");

        // Not indexed yet: the same answer, from the folder.
        {
            let store = s.state.store.lock().unwrap();
            store.conn_for_test("DELETE FROM claim_top");
            store.forget_claim_ready_for_test();
        }
        let found = crate::jobsrun::scan_claims(
            &s.state,
            &cat,
            Some(std::ffi::OsStr::new("x5.mkv")),
            &[path_key(&cat.join("x5.mkv"))].into_iter().collect(),
            &|_: &TorrentState| false,
        );
        assert_eq!(found.len(), 1);
        // Backfilled, it is narrow again and says the same.
        {
            let store = s.state.store.lock().unwrap();
            while store.backfill_claim_top(100).unwrap() > 0 {}
            assert!(store.claim_index_ready());
        }
        let before = rows();
        let found = crate::jobsrun::scan_claims(
            &s.state,
            &cat,
            Some(std::ffi::OsStr::new("x5.mkv")),
            &[path_key(&cat.join("x5.mkv"))].into_iter().collect(),
            &|_: &TorrentState| false,
        );
        assert_eq!(found.len(), 1);
        assert!(rows() - before <= 4, "{} rows", rows() - before);
    }

    /// A torrent moved to another engine, as a move job does it (the engine,
    /// then the store row), is still found by the narrowed lookup.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_torrent_moved_to_another_engine_is_still_found_by_the_narrow_lookup() {
        let s = crate::api::testing::state("pathclaim-moved-engine");
        let cat = s.dir.join("flat");
        std::fs::create_dir_all(&cat).unwrap();
        let h = add(
            &s,
            &single_over("m.mkv", &[9u8; 100], "m"),
            &cat,
            true,
            true,
        )
        .unwrap();
        for n in 0..5u32 {
            add(
                &s,
                &single_over(&format!("o{n}.mkv"), &[n as u8; 100], &n.to_string()),
                &cat,
                true,
                true,
            )
            .unwrap();
        }
        let ih = crate::store::hex20(&h).unwrap();
        let src = s.state.engines.get("hoard").unwrap().manager.clone();
        let dst = s.state.engines.get("race").unwrap().manager.clone();
        let rd = src.export_state(&ih).expect("exported");
        let blob = s
            .state
            .store
            .lock()
            .unwrap()
            .torrent_blob(&h)
            .unwrap()
            .unwrap();
        dst.import_state_bytes(&rd, &blob).expect("adopted");
        src.remove_torrent(&ih, true).expect("released");
        {
            let store = s.state.store.lock().unwrap();
            assert!(store.claim_index_ready());
            store.set_session(&h, "hoard", "race").unwrap();
        }
        let found = crate::jobsrun::scan_claims(
            &s.state,
            &cat,
            Some(std::ffi::OsStr::new("m.mkv")),
            &[path_key(&cat.join("m.mkv"))].into_iter().collect(),
            &|_: &TorrentState| false,
        );
        assert_eq!(found.len(), 1, "the moved torrent was not found");
    }

    /// Torrents arriving in a burst while others probe: the index is kept true
    /// by the placement log, never rebuilt for them, and no folder of the store
    /// is listed on the probes' path; the torrent added last is seen.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_burst_of_adds_is_seen_without_a_rebuild_or_a_listing() {
        let s = verify_cfg("pathclaim-burst");
        let dir = s.dir.join("d");
        std::fs::create_dir_all(dir.join("P")).unwrap();
        let first: Vec<u8> = (0..20_000u32).map(|i| (i % 241) as u8).collect();
        let second: Vec<u8> = (0..20_000u32).map(|i| (i % 239) as u8).collect();
        let a = add(
            &s,
            &torrent_over("P", &[("x.bin", &first)], 16384),
            &dir,
            true,
            true,
        )
        .unwrap();
        let ta = held(&s, &a);
        let roots = Mutex::new(Arc::new(SharedRoots::default()));
        let build = Mutex::new(());
        let rows = || crate::store::ROWS_BY_SAVE_PATH_CALLS.with(|c| c.get());
        let mut listed = 0;
        let mut probe = |t: &Arc<TorrentState>| {
            let before = rows();
            let got = protected_files_indexed(&s.state, t, &roots, &build);
            listed += rows() - before;
            got
        };
        assert!(probe(&ta).is_empty());
        let built = roots.lock().unwrap().clone();

        for n in 0..200u32 {
            add(
                &s,
                &single_over(&format!("n{n}.mkv"), &[n as u8; 100], &n.to_string()),
                &dir,
                true,
                true,
            )
            .unwrap();
            assert!(probe(&ta).is_empty());
        }
        // The last one, onto A's file.
        let b = add(
            &s,
            &torrent_over("P", &[("x.bin", &second)], 16384),
            &dir,
            true,
            true,
        )
        .unwrap();
        let want: HashSet<PathBuf> = [PathBuf::from("P/x.bin")].into_iter().collect();
        assert_eq!(probe(&ta), want, "the last torrent was not seen from A");
        assert_eq!(probe(&held(&s, &b)), want, "A was not seen from the last");
        assert_eq!(listed, 0, "a folder of the store was listed");
        assert!(
            Arc::ptr_eq(&built, &roots.lock().unwrap()),
            "the index was built again"
        );
    }

    // ---- cost of the roots index at the scale of the production ------------

    /// `VmRSS` / `VmHWM` of this process, in MiB.
    fn rss_mib(field: &str) -> f64 {
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let line = status.lines().find(|l| l.starts_with(field)).unwrap();
        let kib: f64 = line
            .split_whitespace()
            .nth(1)
            .and_then(|v| v.parse().ok())
            .unwrap();
        kib / 1024.0
    }

    fn pct(sorted: &[f64], p: f64) -> f64 {
        sorted[((sorted.len() as f64 * p) as usize).min(sorted.len() - 1)]
    }

    /// What building the index and asking it costs with a million torrents.
    ///
    /// `HYDRA_BENCH_QUERIES` (default 10 000) is the number of probes timed.
    /// `HYDRA_BENCH_SAVE_PATHS` is a file with one save path per line (the
    /// `save_path` column of a real store, nothing else); `HYDRA_BENCH_N` the
    /// number of torrents (the lines are cycled, a lap past the first gets its
    /// own sub folder, when N is above the number of lines). Each torrent
    /// gets a synthetic name: 60 % a single file, 40 % a folder. The index is
    /// built by `SharedRoots::from_rows`, the code `build` runs, from rows made
    /// on the fly (no engine); the cost of `roots_of_torrent` on real
    /// `TorrentState`s (1 to 20 files) is measured apart on a sample.
    /// Run alone, in a fresh process, with `--release`:
    /// `HYDRA_BENCH_SAVE_PATHS=f HYDRA_BENCH_N=1040000 cargo test --release
    /// --lib roots_index_cost -- --ignored --nocapture`
    #[test]
    #[ignore = "bench: needs HYDRA_BENCH_SAVE_PATHS (one save path per line) and HYDRA_BENCH_N"]
    fn roots_index_cost_at_production_scale() {
        let file = std::env::var("HYDRA_BENCH_SAVE_PATHS").expect("HYDRA_BENCH_SAVE_PATHS");
        let n: usize = std::env::var("HYDRA_BENCH_N")
            .expect("HYDRA_BENCH_N")
            .parse()
            .unwrap();
        let data = std::fs::read_to_string(file).unwrap();
        let lines: Vec<&str> = data.lines().filter(|l| !l.is_empty()).collect();
        let distinct = lines.iter().collect::<HashSet<_>>().len();

        let save_of = |i: usize| -> PathBuf {
            let base = lines[i % lines.len()];
            match i / lines.len() {
                0 => PathBuf::from(base),
                lap => PathBuf::from(format!("{base}/lap{lap}")),
            }
        };
        let name_of = |i: usize| -> String {
            if i % 10 < 6 {
                format!("Some.Release.Name.{i}.1080p.mkv")
            } else {
                format!("Some.Release.Name.{i}.1080p-GRP")
            }
        };
        let hash_of = |i: usize| -> [u8; 20] {
            let mut h = [0u8; 20];
            h[..8].copy_from_slice(&(i as u64).to_le_bytes());
            h[8..16].copy_from_slice(&(i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15).to_le_bytes());
            h
        };
        // (engine, hash, save, roots) of each torrent.
        let rows = || {
            (0..n).map(|i| {
                let save = save_of(i);
                let roots = vec![save.join(name_of(i))];
                ((i % 2) as u8, hash_of(i), save, roots)
            })
        };

        // The rows alone, to take them off the build.
        let mut gen = Vec::new();
        for _ in 0..3 {
            let t0 = Instant::now();
            let c = rows().map(|r| r.3.len()).sum::<usize>();
            assert_eq!(c, n);
            gen.push(t0.elapsed().as_secs_f64());
        }
        gen.sort_by(|a, b| a.partial_cmp(b).unwrap());

        // Peak since here, not since the load of the file.
        let _ = std::fs::write("/proc/self/clear_refs", "5");
        let rss0 = rss_mib("VmRSS:");
        let mut times = Vec::new();
        let mut kept: Option<SharedRoots> = None;
        let (mut rss1, mut hwm1) = (0.0, 0.0);
        for k in 0..5 {
            drop(kept.take());
            let t0 = Instant::now();
            let idx = SharedRoots::from_rows(vec![0, 0], n, rows());
            times.push(t0.elapsed().as_secs_f64());
            if k == 0 {
                rss1 = rss_mib("VmRSS:");
                hwm1 = rss_mib("VmHWM:");
            }
            kept = Some(idx);
        }
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let (rss_last, hwm_last) = (rss_mib("VmRSS:"), rss_mib("VmHWM:"));
        let idx = kept.unwrap();

        println!(
            "BENCH n={n} lines={} distinct_save_paths={distinct} by_root={} by_dir={}",
            lines.len(),
            idx.by_root.len(),
            idx.by_dir.len()
        );
        println!(
            "BENCH rows_alone_median_s={:.3} build_median_s={:.3} build_all_s={times:.3?}",
            gen[1], times[2]
        );
        println!(
            "BENCH rss_before_mib={rss0:.0} rss_after_first_build_mib={rss1:.0} peak_first_build_mib={hwm1:.0} \
             rss_after_5_builds_mib={rss_last:.0} peak_all_mib={hwm_last:.0}"
        );
        println!(
            "BENCH retained_mib={:.0} peak_over_before_mib={:.0}",
            rss1 - rss0,
            hwm1 - rss0
        );
        // Queries: a torrent that names nothing, the same root, a file below
        // a root, a folder above the save paths.
        let mut seed = 0x1234_5678_9abc_def1u64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let queries_n: usize = std::env::var("HYDRA_BENCH_QUERIES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(10_000);
        let mut queries: Vec<(usize, Vec<PathBuf>)> = Vec::new();
        for q in 0..queries_n {
            let j = rnd() as usize % n;
            let save = save_of(j);
            let root = save.join(name_of(j));
            let roots = match q % 4 {
                0 => vec![save.join(format!("Brand.New.{q}"))],
                1 => vec![root],
                2 => vec![root.join("episode.mkv")],
                _ => vec![save.parent().map(Path::to_path_buf).unwrap_or(save)],
            };
            queries.push((q % 4, roots));
        }
        let mut per: Vec<Vec<f64>> = vec![Vec::new(); 4];
        let mut found = [0usize; 4];
        for (kind, roots) in queries {
            let t0 = Instant::now();
            let got = idx.slots_for(roots);
            per[kind].push(t0.elapsed().as_secs_f64() * 1e6);
            found[kind] += got.len();
        }
        let mut all: Vec<f64> = per.iter().flatten().copied().collect();
        all.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!(
            "BENCH query_us median={:.1} p99={:.1} max={:.1}",
            pct(&all, 0.5),
            pct(&all, 0.99),
            all[all.len() - 1]
        );
        for (k, name) in ["miss", "same_root", "below_root", "above_saves"]
            .iter()
            .enumerate()
        {
            per[k].sort_by(|a, b| a.partial_cmp(b).unwrap());
            println!(
                "BENCH query_us[{name}] median={:.1} p99={:.1} slots_found={}",
                pct(&per[k], 0.5),
                pct(&per[k], 0.99),
                found[k]
            );
        }

        // `roots_of_torrent` on real states: 60 % one file, 40 % a folder of 1 to 20.
        let sample = 20_000usize;
        let states: Vec<TorrentState> = (0..sample)
            .map(|i| {
                let k = if i % 10 < 6 { 0 } else { 1 + (i * 7) % 20 };
                let name = format!("Some.Release.Name.{i}.1080p");
                let names: Vec<String> = (0..k.max(1)).map(|f| format!("f{f}.mkv")).collect();
                let files: Vec<(&str, &[u8])> =
                    names.iter().map(|f| (f.as_str(), &[1u8; 3][..])).collect();
                let bytes = torrent_over(&name, &files, 16384);
                let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(&bytes).unwrap();
                TorrentState::new(meta, save_of(i), true)
            })
            .collect();
        let t0 = Instant::now();
        let c: usize = states.iter().map(|t| roots_of_torrent(t).len()).sum();
        let per_torrent_us = t0.elapsed().as_secs_f64() * 1e6 / sample as f64;
        println!(
            "BENCH roots_of_torrent real states: {per_torrent_us:.2} us each, {c} roots over {sample}; x{n} = {:.2} s",
            per_torrent_us * n as f64 / 1e6
        );
    }
}
