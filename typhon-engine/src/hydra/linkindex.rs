//! Who else holds these bytes.
//!
//! A torrent whose files are hardlinked somewhere is not necessarily a torrent
//! worth keeping. `nlink` counts the names an inode has; it does not say whose
//! they are. Two cross-seeded torrents linking to each other both report
//! `nlink = 2` while nothing outside Hydranos refers to their bytes at all --
//! delete both and nothing of value is lost, yet a rule keyed on `link_count`
//! would protect them forever.
//!
//! So the number that matters is the one nobody stores:
//!
//! ```text
//! external_links = nlink - (names this catalogue holds)
//! ```
//!
//! Zero means every name belongs to us. The media library, a backup, a folder
//! someone made by hand -- any of them push it above zero, without us having to
//! know where they are. That is the property a list of protected paths cannot
//! have: it only protects the places somebody remembered to configure.
//!
//! ⚠️ `owned` counts NAMES, not holders. Two cross-seeded torrents routinely
//! point at the same path -- one name, not two -- and counting holders would
//! charge that inode twice, drive `external_links` to zero and mark a file the
//! library is using as free to delete. Dedup by path before counting, always.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::path::{Path, PathBuf};

use crate::platform::{BlockSharing, FileId};

/// What one torrent looks like once the catalogue has been counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LinkFacts {
    /// Names held by someone outside this catalogue, over the torrent's files.
    ///
    /// The MAXIMUM across files, not the minimum or the sum: one file still in
    /// use is enough to make removing the torrent destructive, and the fact is
    /// read as "is anyone else using this", so it has to fail safe.
    pub external_links: u64,
    /// Bytes that would actually come back. Only files at `nlink == 1` count:
    /// unlinking a name an inode shares with another frees nothing.
    pub freeable_bytes: u64,
    /// Highest `nlink` across the files. Kept for display; it is the number
    /// that misleads, so nothing should key a deletion on it.
    pub link_count: u64,
    /// Not one file could be stat'd. A seeding torrent in this state is
    /// announcing data it cannot serve.
    pub data_missing: bool,
    /// Does any of the torrent's files share blocks with another file (a
    /// reflink clone: `cp --reflink`, btrfs, XFS)? `None` is "cannot tell":
    /// a filesystem that does not report it (ZFS, tmpfs, ...), a file not
    /// measured, a measurement stored before this existed.
    ///
    /// ⚠️ A SEPARATE fact: `external_links` and `freeable_bytes` do not read
    /// it. It says THAT blocks are shared, never with whom: a clone made
    /// between our own cross-seeds reads as shared too.
    pub shared_blocks: Option<bool>,
}

/// One torrent as this module needs it: its hash, and its files with their
/// stat, `None` where the stat failed. Each file is named by `K`: the absolute
/// path where the measuring happens, its `path_key` where the whole catalogue
/// is counted at once.
pub type Entry<K = PathBuf> = (String, Vec<(K, Option<FileId>)>);

/// The name a file is deduplicated by when the whole catalogue is counted.
///
/// ⚠️ Why not the path itself: a million torrents are seven and a half million
/// files, and holding a `PathBuf` for each while counting was gigabytes, paid
/// again by every summary refresh and every workflow pass (08/10/2026: the
/// hoard engine's RSS doubled the day the link index arrived). Eight bytes say
/// the same thing, with one difference that is safe: two different paths that
/// collide count as ONE name, which can only leave `owned` too low and
/// `external_links` too high -- the direction that keeps files, never the one
/// that deletes them.
///
/// `Path`'s own `Hash`, so two spellings `==` calls equal (`a//b`, `a/b`) key
/// the same, exactly as the dedup by path did.
pub fn path_key(p: &Path) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    p.hash(&mut h);
    h.finish()
}

/// A measured torrent, its paths traded for their keys.
pub fn keyed(e: Entry) -> Entry<u64> {
    let (hash, files) = e;
    (
        hash,
        files
            .into_iter()
            .map(|(p, st)| (path_key(&p), st))
            .collect(),
    )
}

/// Count the catalogue, then answer for each torrent. Pure: every syscall has
/// already happened by the time this is called, which is what lets the whole
/// table be exercised from a unit test with no filesystem at all.
///
/// Both passes are over the same slice, and both are needed: a torrent's
/// answer depends on names held by OTHER torrents, so nothing can be decided
/// until every file in the catalogue has been seen.
pub fn compute<K: Hash + Eq>(entries: &[Entry<K>]) -> HashMap<String, LinkFacts> {
    let owned = names_held(entries);

    let mut out = HashMap::with_capacity(entries.len());
    for (hash, files) in entries {
        let mut f = LinkFacts {
            data_missing: true,
            ..Default::default()
        };
        let mut sharing = Sharing::default();
        for (_, st) in files {
            sharing.add(st.map(|s| s.sharing));
            let Some(st) = st else { continue };
            f.data_missing = false;
            f.link_count = f.link_count.max(st.links);
            if st.links == 1 {
                f.freeable_bytes += st.size;
            }
            let held = owned.get(&(st.volume, st.index)).copied().unwrap_or(0);
            // ⚠️ `held > nlink` cannot happen unless the dedup above is wrong.
            // If it ever does, the honest answer is "someone else may hold
            // this", never "free to delete": saturating to zero here would turn
            // a counting bug into deleted files.
            let ext = if held > st.links { 1 } else { st.links - held };
            f.external_links = f.external_links.max(ext);
        }
        f.shared_blocks = sharing.verdict();
        out.insert(hash.clone(), f);
    }
    out
}

/// The torrent-level answer to "do any of its files share blocks", built one
/// file at a time. Yes as soon as one file says so; no only when EVERY file
/// was measured and none shares; otherwise unknown.
#[derive(Debug, Clone, Copy)]
pub struct Sharing {
    any_shared: bool,
    all_clear: bool,
    seen: bool,
}

impl Default for Sharing {
    fn default() -> Self {
        Sharing {
            any_shared: false,
            all_clear: true,
            seen: false,
        }
    }
}

impl Sharing {
    /// `None` is a file that could not be read.
    pub fn add(&mut self, file: Option<BlockSharing>) {
        self.seen = true;
        match file {
            Some(BlockSharing::Shared) => self.any_shared = true,
            Some(BlockSharing::NotShared) => {}
            _ => self.all_clear = false,
        }
    }

    pub fn verdict(&self) -> Option<bool> {
        if self.any_shared {
            Some(true)
        } else if self.seen && self.all_clear {
            Some(false)
        } else {
            None
        }
    }
}

/// How many of each inode's names the catalogue holds, keyed by
/// (volume, inode). The one count both `compute` and `usage` stand on.
fn names_held<K: Hash + Eq>(entries: &[Entry<K>]) -> HashMap<(u64, u64), u64> {
    let mut owned: HashMap<(u64, u64), u64> = HashMap::new();
    let mut seen: HashSet<&K> = HashSet::new();
    for (_, files) in entries {
        for (path, st) in files {
            let Some(st) = st else { continue };
            // The dedup that keeps two cross-seeds of one path from counting
            // as two names. See the module note.
            if seen.insert(path) {
                *owned.entry((st.volume, st.index)).or_insert(0) += 1;
            }
        }
    }
    owned
}

/// What the catalogue's files take on disk, each inode counted once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
pub struct DiskUsage {
    /// Bytes of every distinct inode the catalogue names. Two cross-seeds
    /// hardlinked to one file are one file here; two copies of the same bytes
    /// that are NOT linked are two, because they take the space twice.
    pub data_bytes: u64,
    /// Of `data_bytes`, the inodes some name outside the catalogue also holds
    /// (the media library, a backup): bytes that would stay on disk if every
    /// torrent went. The rule is `external_links`', so this figure and the
    /// Hardlinks column cannot disagree on what "shared" means.
    pub shared_bytes: u64,
    /// Files the scan could not stat. Their size is unknown, so they are in
    /// neither figure above.
    pub missing_files: u64,
    /// Torrents measured: the figures cover these and no others.
    pub torrents: u64,
    /// Distinct files measured as sharing blocks with another file (clones).
    /// Informational: `shared_bytes` and `external_links` do not read it.
    pub cloned_files: u64,
    /// Distinct files on a filesystem that cannot tell clones apart (ZFS,
    /// tmpfs, ...): for those, clones are NOT measured. A UI can say
    /// "clones not measurable on this filesystem" when this is non-zero.
    pub clone_unmeasurable_files: u64,
}

/// Count the catalogue's space on disk from the same measurements `compute`
/// reads. Logical sizes: compression, sparse files and block cloning are below
/// what `stat` reports.
pub fn usage<K: Hash + Eq>(entries: &[Entry<K>]) -> DiskUsage {
    let mut held = names_held(entries);
    let mut out = DiskUsage {
        torrents: entries.len() as u64,
        ..Default::default()
    };
    for (_, files) in entries {
        for (_, st) in files {
            let Some(st) = st else {
                out.missing_files += 1;
                continue;
            };
            // Taken out of the map on first sight: that is what counts an
            // inode once however many torrents name it, with no second set.
            let Some(names) = held.remove(&(st.volume, st.index)) else {
                continue;
            };
            out.data_bytes += st.size;
            match st.sharing {
                BlockSharing::Shared => out.cloned_files += 1,
                BlockSharing::Unsupported => out.clone_unmeasurable_files += 1,
                _ => {}
            }
            // `names > links` is incoherent (see `compute`); like there, it
            // reads as "someone else may hold this".
            if st.links != names {
                out.shared_bytes += st.size;
            }
        }
    }
    out
}

/// One torrent's answer as the hoard list shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cached {
    /// `LinkFacts::external_links`, the very number a workflow condition on
    /// `external_links` reads.
    pub external_links: u64,
    /// `LinkFacts::link_count`: the highest `nlink` across the files, our own
    /// names included. Shown, never acted on -- see the field it copies.
    pub link_count: u64,
    /// When the files behind it were measured (unix seconds).
    pub measured_at: i64,
    /// `LinkFacts::shared_blocks`.
    pub shared_blocks: Option<bool>,
}

/// The catalogue's link answers, kept for the list.
///
/// ⚠️ Why a summary and not a lookup: `external_links` is a property of the
/// WHOLE catalogue (a name held by another torrent of ours is not external),
/// so no single stored row can answer it. Computing it means reading every
/// measurement and counting every name -- seconds at a million torrents, on a
/// list route that is polled every second. So it is computed where that cost
/// is already paid (the link scanner, a workflow pass) and the list reads one
/// hash lookup per row.
#[derive(Debug, Default)]
pub struct Summary {
    by_hash: HashMap<[u8; 20], Cached>,
}

impl Summary {
    pub fn insert(&mut self, hash: [u8; 20], c: Cached) {
        self.by_hash.insert(hash, c);
    }

    /// `None` is "never measured", not zero: zero means only the client holds
    /// the data, and the list must not claim that about files nobody looked at.
    pub fn get(&self, hash: &[u8; 20]) -> Option<Cached> {
        self.by_hash.get(hash).copied()
    }

    pub fn len(&self) -> usize {
        self.by_hash.len()
    }
}

/// Does a fresh measurement still justify the deletion the pass decided on?
///
/// The decision, alone, so it can be exercised without an engine or a store.
/// `link_guard` is the plumbing that fetches the two arguments.
///
/// ⭐ Only an INCREASE refuses. A name that appeared since the scan means
/// somebody took an interest in these bytes, and that is the whole premise of
/// `external_links == 0` gone. A name that DISAPPEARED leaves the cached count
/// too high, which only ever protects a torrent that could have been removed:
/// the harmless direction, and one more pass will catch it.
///
/// ⚠️ Not a re-evaluation of the rule. The condition may have stopped holding
/// for a dozen reasons between the pass and the action; this guards the single
/// one whose cost cannot be undone.
pub fn guard_verdict(fresh: &LinkFacts, cached: &LinkFacts) -> Result<(), String> {
    if fresh.data_missing && !cached.data_missing {
        return Err("refused: the files are no longer readable".into());
    }
    if fresh.external_links > cached.external_links {
        return Err(format!(
            "refused: {} external link(s) now, {} when the catalogue was scanned",
            fresh.external_links, cached.external_links
        ));
    }
    Ok(())
}

/// The whole irreversible-action guard for one torrent: re-measure, then judge.
///
/// `root` is the torrent's save path. Files that cannot be stat'd are either
/// deleted (the save path is still there: removing the torrent is the point) or
/// on a volume that is not reachable right now (the save path itself is gone):
/// the latter is "unknown", not a measured zero, and never justifies a removal.
pub fn guard(files: &[PathBuf], root: &Path, cached: &LinkFacts) -> Result<(), String> {
    let fresh = recheck(files, cached);
    if fresh.data_missing && !root.is_dir() {
        return Err("refused: the save path is unreachable, so nothing is known".into());
    }
    guard_verdict(&fresh, cached)
}

/// Do the files share blocks with another file, asked NOW (one FIEMAP pass per
/// file). `None` when any of them cannot be measured.
pub fn recheck_shared_blocks(files: &[PathBuf]) -> Option<bool> {
    let mut buf = crate::platform::FiemapBuf::new();
    let mut sharing = Sharing::default();
    for p in files {
        sharing.add(crate::platform::file_id_measured(p, &mut buf).map(|id| id.sharing));
    }
    sharing.verdict()
}

/// The guard of a deletion decided on `shared_blocks`: measure again, and
/// refuse unless the files are PROVEN unshared. A clone made since the scan,
/// or a filesystem that cannot say, both refuse.
pub fn guard_shared_blocks(files: &[PathBuf]) -> Result<(), String> {
    match recheck_shared_blocks(files) {
        Some(false) => Ok(()),
        Some(true) => Err("refused: the files now share blocks with another file (a clone)".into()),
        None => Err("refused: cannot tell whether the files share blocks with another file".into()),
    }
}

/// Bytes one file takes in a stored measurement: a presence flag (1 read, 0
/// not), then volume, index, links and size as little-endian u64.
///
/// ⭐ The flag stays 0/1, exactly as it always was. A binary from before the
/// clone measurement reads `c[0] == 1` and nothing else, so any other value
/// there would read as an unreadable file -- `data_missing`, which a deletion
/// rule can select on. The clone measurement therefore goes AFTER the records
/// (see `pack`), in a tail that makes the blob's length one more than a
/// multiple of this size: such a binary refuses the whole blob ("not
/// measured", which matches no rule) instead of misreading a file.
const PACKED_FILE: usize = 33;

/// The last byte of a measured blob's tail. Anything else there is no blob.
const TAIL_MARK: u8 = 0xA1;

/// Files in a measured blob whose records and padding make `m` blocks of
/// `PACKED_FILE` bytes: `n + ceil(n / 33) = m`. Unique when it exists (the
/// left side grows with `n`), and `None` for a length no count produces.
fn files_for_blocks(m: usize) -> Option<usize> {
    (m.saturating_sub(m / 34 + 2)..=m).find(|&n| n >= 1 && n + n.div_ceil(PACKED_FILE) == m)
}

/// One torrent's measurement, in file order, as the store keeps it.
///
/// A BLOB per torrent rather than a row per file: a million torrents are some
/// three million files, and a row each would mean three million keys to write
/// and to read back for every pass. The paths are NOT stored -- they are
/// derived from the torrent's own metadata and its save path, the same way the
/// measurement was taken, so a stored row is only valid against the save path
/// it was measured under (the store keeps that beside it).
///
/// Layout: the `N` records of `PACKED_FILE` bytes, byte for byte what it
/// always was. Only when at least one file was asked the clone question, a
/// tail follows: one byte per file (0 not measured, 1 no shared block, 2
/// shares blocks, 3 the filesystem cannot say), zero padding up to a multiple
/// of `PACKED_FILE`, then `TAIL_MARK`. Total length: `33 * (N + ceil(N / 33))
/// + 1`, never a multiple of 33.
pub fn pack(stats: &[Option<FileId>]) -> Vec<u8> {
    let measured = stats
        .iter()
        .flatten()
        .any(|id| id.sharing != BlockSharing::Unmeasured);
    let mut out = Vec::with_capacity(stats.len() * PACKED_FILE);
    for st in stats {
        match st {
            Some(id) => {
                out.push(1);
                for v in [id.volume, id.index, id.links, id.size] {
                    out.extend_from_slice(&v.to_le_bytes());
                }
            }
            None => out.extend_from_slice(&[0u8; PACKED_FILE]),
        }
    }
    if measured {
        let tail_at = out.len();
        out.extend(stats.iter().map(|st| match st.map(|id| id.sharing) {
            Some(BlockSharing::NotShared) => 1,
            Some(BlockSharing::Shared) => 2,
            Some(BlockSharing::Unsupported) => 3,
            _ => 0,
        }));
        out.resize(tail_at + stats.len().div_ceil(PACKED_FILE) * PACKED_FILE, 0);
        out.push(TAIL_MARK);
    }
    out
}

/// The reverse of `pack`. `None` for a blob that is not a whole number of
/// files, with or without its tail: a truncated measurement is treated as no
/// measurement, never as a shorter torrent whose missing tail would read as
/// "no names of ours". A record whose flag is not 1 reads as a file that could
/// not be read, as it always did. A blob written before the clone measurement
/// has no tail: every file reads `Unmeasured`.
pub fn unpack(blob: &[u8]) -> Option<Vec<Option<FileId>>> {
    let (records, tail) = match blob.len() % PACKED_FILE {
        0 => (blob, None),
        1 => {
            let files = files_for_blocks((blob.len() - 1) / PACKED_FILE)?;
            let (records, tail) = blob.split_at(files * PACKED_FILE);
            if tail.last() != Some(&TAIL_MARK) || tail[..files].iter().any(|&b| b > 3) {
                return None;
            }
            (records, Some(tail))
        }
        _ => return None,
    };
    let word = |c: &[u8], i: usize| u64::from_le_bytes(c[1 + i * 8..9 + i * 8].try_into().unwrap());
    Some(
        records
            .as_chunks::<PACKED_FILE>()
            .0
            .iter()
            .enumerate()
            .map(|(i, c)| {
                (c[0] == 1).then(|| FileId {
                    volume: word(c, 0),
                    index: word(c, 1),
                    links: word(c, 2),
                    size: word(c, 3),
                    sharing: match tail.map_or(0, |t| t[i]) {
                        1 => BlockSharing::NotShared,
                        2 => BlockSharing::Shared,
                        3 => BlockSharing::Unsupported,
                        _ => BlockSharing::Unmeasured,
                    },
                })
            })
            .collect(),
    )
}

/// Whether cached measurements prove identical payloads use the same files.
/// Different inodes can still share blocks through reflinks: `Some(false)`
/// means distinct files, never a measurement of wasted disk space.
pub fn shared_payload_files(blobs: &[Option<&[u8]>]) -> Option<bool> {
    let mut baseline = None;
    let mut shared = true;
    for blob in blobs {
        let files = unpack((*blob)?)?;
        let ids = files
            .into_iter()
            .map(|f| f.map(|f| (f.volume, f.index, f.size)))
            .collect::<Option<Vec<_>>>()?;
        if ids.is_empty() {
            return None;
        }
        if let Some(first) = &baseline {
            if first != &ids {
                shared = false;
            }
        } else {
            baseline = Some(ids);
        }
    }
    baseline.map(|_| shared)
}

/// Files of a measurement that could not be read.
pub fn missing_files(stats: &[Option<FileId>]) -> usize {
    stats.iter().filter(|s| s.is_none()).count()
}

/// Re-measure ONE torrent, against the catalogue the scan already counted.
///
/// ⭐ The guard for irreversible actions. `owned` cannot be recomputed for one
/// torrent alone -- it is a property of the whole catalogue -- so the cached
/// count is reused while the `nlink` values are read fresh. A name added since
/// the scan raises `nlink`, which raises `external_links`, which is the
/// direction that stops a deletion. A name REMOVED since the scan lowers it,
/// and there the stale count is the conservative one anyway.
pub fn recheck(files: &[PathBuf], cached: &LinkFacts) -> LinkFacts {
    let mut out = LinkFacts {
        data_missing: true,
        ..Default::default()
    };
    let mut any_unknown = false;
    // One file that cannot be read is one whose links nobody can vouch for,
    // and this answers a question about deleting: the torrent reads as missing
    // data, which the guard refuses, even if its other files are fine.
    let mut unreadable = files.is_empty();
    for p in files {
        let Some(id) = crate::platform::file_id(p) else {
            unreadable = true;
            continue;
        };
        out.link_count = out.link_count.max(id.links);
        if id.links == 1 {
            out.freeable_bytes += id.size;
        }
        // How many of this inode's names the catalogue held at scan time. The
        // cached torrent-level count is the best available: if it looks
        // impossible against the live nlink, say "someone else holds this".
        let held = cached.link_count.saturating_sub(cached.external_links);
        if held > id.links || held == 0 {
            any_unknown = true;
        }
        let ext = if held > id.links { 1 } else { id.links - held };
        out.external_links = out.external_links.max(ext);
    }
    if any_unknown && out.external_links == 0 {
        out.external_links = 1;
    }
    out.data_missing = unreadable;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(index: u64, links: u64, size: u64) -> Option<FileId> {
        Some(FileId {
            volume: 1,
            index,
            links,
            size,
            sharing: Default::default(),
        })
    }
    fn e(hash: &str, files: &[(&str, Option<FileId>)]) -> Entry {
        (
            hash.to_string(),
            files.iter().map(|(p, s)| (PathBuf::from(p), *s)).collect(),
        )
    }

    /// The five cases the bench fixture builds on disk, as one table.
    #[test]
    fn the_fixture_cases() {
        let got = compute(&[
            // A: one name ours, one in the library.
            e("A", &[("/t/A.bin", st(1, 2, 1000))]),
            // B: ours, the library's, and a cross-seed of ours.
            e("B", &[("/t/B.bin", st(2, 3, 1000))]),
            e("Bx", &[("/x/B.bin", st(2, 3, 1000))]),
            // C: ours and a cross-seed of ours. Nobody else. THE case.
            e("C", &[("/t/C.bin", st(3, 2, 1000))]),
            e("Cx", &[("/x/C.bin", st(3, 2, 1000))]),
            // D: no links at all.
            e("D", &[("/t/D.bin", st(4, 1, 1000))]),
            // E: two torrents, ONE path. One name, not two.
            e("E1", &[("/t/E.bin", st(5, 2, 1000))]),
            e("E2", &[("/t/E.bin", st(5, 2, 1000))]),
        ]);

        assert_eq!(got["A"].external_links, 1, "the library holds a name");
        assert_eq!(got["B"].external_links, 1, "the library still holds one");
        assert_eq!(got["C"].external_links, 0, "every name is ours");
        assert_eq!(got["D"].external_links, 0, "there is only our name");
        assert_eq!(
            got["E1"].external_links, 1,
            "two torrents sharing ONE path is one owned name, not two"
        );
        assert_eq!(got["E2"].external_links, 1);
    }

    /// The fixture again, as space: eight torrents seed 8000 bytes, the disk
    /// holds five inodes of them, and three are also named outside.
    #[test]
    fn usage_counts_each_inode_once_and_shares_by_the_columns_rule() {
        let got = usage(&[
            e("A", &[("/t/A.bin", st(1, 2, 1000))]),
            e("B", &[("/t/B.bin", st(2, 3, 1000))]),
            e("Bx", &[("/x/B.bin", st(2, 3, 1000))]),
            e("C", &[("/t/C.bin", st(3, 2, 1000))]),
            e("Cx", &[("/x/C.bin", st(3, 2, 1000))]),
            e("D", &[("/t/D.bin", st(4, 1, 1000))]),
            e("E1", &[("/t/E.bin", st(5, 2, 1000))]),
            e("E2", &[("/t/E.bin", st(5, 2, 1000))]),
            e("M", &[("/t/M.bin", None)]),
        ]);
        assert_eq!(
            got.data_bytes, 5000,
            "a hardlinked cross-seed is one file on disk"
        );
        assert_eq!(
            got.shared_bytes, 3000,
            "A, B and E have a name outside; C and D do not"
        );
        assert_eq!(got.missing_files, 1);
        assert_eq!(got.torrents, 9);
    }

    /// Counting by `path_key` is counting by path: same answers, same space,
    /// on the fixture that has every kind of sharing -- including two
    /// torrents naming ONE path, and that path spelled two ways.
    #[test]
    fn keys_count_the_catalogue_exactly_as_paths_do() {
        let fixture = vec![
            e("A", &[("/t/A.bin", st(1, 2, 1000))]),
            e("B", &[("/t/B.bin", st(2, 3, 1000))]),
            e("Bx", &[("/x/B.bin", st(2, 3, 1000))]),
            e("C", &[("/t/C.bin", st(3, 2, 1000))]),
            e("Cx", &[("/x/C.bin", st(3, 2, 1000))]),
            e("D", &[("/t/D.bin", st(4, 1, 1000))]),
            e("E1", &[("/t/E.bin", st(5, 2, 1000))]),
            e("E2", &[("/t//E.bin", st(5, 2, 1000))]),
            e("M", &[("/t/M.bin", None)]),
        ];
        let keyed_fixture: Vec<Entry<u64>> = fixture.iter().cloned().map(keyed).collect();
        assert_eq!(compute(&keyed_fixture), compute(&fixture));
        assert_eq!(usage(&keyed_fixture), usage(&fixture));
        assert_eq!(
            compute(&keyed_fixture)["E1"].external_links,
            1,
            "one path, however spelled, is one name"
        );
    }

    /// An inode number is only unique within its volume.
    #[test]
    fn usage_keeps_one_inode_number_on_two_volumes_apart() {
        let on = |volume| {
            Some(FileId {
                volume,
                index: 7,
                links: 1,
                size: 100,
                sharing: Default::default(),
            })
        };
        let got = usage(&[e("a", &[("/a/f", on(1))]), e("b", &[("/b/f", on(2))])]);
        assert_eq!(got.data_bytes, 200);
        assert_eq!(got.shared_bytes, 0);
    }

    /// A and C both report `nlink = 2` and mean opposite things. This is the
    /// whole reason the module exists.
    #[test]
    fn link_count_cannot_tell_a_from_c() {
        let got = compute(&[
            e("A", &[("/t/A.bin", st(1, 2, 1000))]),
            e("C", &[("/t/C.bin", st(3, 2, 1000))]),
            e("Cx", &[("/x/C.bin", st(3, 2, 1000))]),
        ]);
        assert_eq!(got["A"].link_count, got["C"].link_count);
        assert_ne!(got["A"].external_links, got["C"].external_links);
    }

    #[test]
    fn only_unshared_files_are_counted_as_freeable() {
        let got = compute(&[
            e("shared", &[("/t/s.bin", st(1, 2, 4096))]),
            e("alone", &[("/t/a.bin", st(2, 1, 4096))]),
        ]);
        assert_eq!(
            got["shared"].freeable_bytes, 0,
            "unlinking one of two names frees nothing"
        );
        assert_eq!(got["alone"].freeable_bytes, 4096);
    }

    /// One file still in use protects the whole torrent.
    #[test]
    fn a_multi_file_torrent_takes_the_highest_external_count() {
        let got = compute(&[e(
            "m",
            &[
                ("/t/m/1.mkv", st(1, 1, 10)),
                ("/t/m/2.mkv", st(2, 2, 10)),
                ("/t/m/3.mkv", st(3, 1, 10)),
            ],
        )]);
        assert_eq!(got["m"].external_links, 1);
        assert_eq!(got["m"].freeable_bytes, 20, "only the two unshared ones");
    }

    #[test]
    fn a_torrent_with_no_readable_file_is_flagged_not_guessed() {
        let got = compute(&[e("gone", &[("/t/gone.bin", None)])]);
        assert!(got["gone"].data_missing);
        assert_eq!(
            got["gone"].external_links, 0,
            "nothing was measured, so nothing is claimed"
        );
    }

    fn lf(external: u64, links: u64) -> LinkFacts {
        LinkFacts {
            external_links: external,
            link_count: links,
            freeable_bytes: 0,
            data_missing: false,
            shared_blocks: None,
        }
    }

    #[test]
    fn the_guard_refuses_a_name_that_appeared_since_the_scan() {
        let e = guard_verdict(&lf(1, 3), &lf(0, 2)).unwrap_err();
        assert!(e.contains("1 external link(s) now, 0"), "{e}");
    }

    #[test]
    fn the_guard_lets_through_what_it_measured() {
        assert!(guard_verdict(&lf(0, 2), &lf(0, 2)).is_ok());
    }

    /// A rule may legitimately delete at a non-zero count. What matters is that
    /// the number did not GROW, not that it is zero.
    #[test]
    fn the_guard_is_about_growth_not_about_zero() {
        assert!(guard_verdict(&lf(2, 5), &lf(2, 5)).is_ok());
        assert!(guard_verdict(&lf(3, 6), &lf(2, 5)).is_err());
    }

    #[test]
    fn a_name_removed_since_the_scan_does_not_refuse() {
        assert!(
            guard_verdict(&lf(0, 1), &lf(1, 2)).is_ok(),
            "fewer holders than measured only ever protects too much"
        );
    }

    #[test]
    fn the_guard_refuses_when_the_files_went_missing() {
        let gone = LinkFacts {
            data_missing: true,
            ..Default::default()
        };
        assert!(
            guard_verdict(&gone, &lf(0, 1)).is_err(),
            "unreadable is not the same as unwanted"
        );
    }

    /// And a torrent already known to be missing is not blocked by that alone.
    #[test]
    fn already_missing_at_scan_time_is_not_a_refusal() {
        let gone = LinkFacts {
            data_missing: true,
            ..Default::default()
        };
        assert!(guard_verdict(&gone, &gone).is_ok());
    }

    #[test]
    fn a_measurement_comes_back_from_the_store_as_it_went_in() {
        let stats = vec![st(7, 3, 4096), None, st(u64::MAX, 1, 0)];
        let blob = pack(&stats);
        assert_eq!(blob.len(), 3 * PACKED_FILE);
        assert_eq!(unpack(&blob), Some(stats.clone()));
        assert_eq!(missing_files(&stats), 1);
        assert_eq!(
            unpack(&[]),
            Some(Vec::new()),
            "a torrent with no file is still a measurement"
        );
    }

    #[test]
    fn a_truncated_measurement_is_no_measurement() {
        let mut blob = pack(&[st(1, 1, 1), st(2, 1, 1)]);
        blob.pop();
        assert_eq!(unpack(&blob), None);
    }

    /// The guard that stands between a stored measurement and `delete`.
    #[test]
    fn a_recheck_sees_a_name_added_since_the_scan() {
        let dir = std::env::temp_dir().join(format!("hydranos-recheck-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let a = dir.join("a.bin");
        std::fs::write(&a, b"0123456789").expect("write");

        // What the scan concluded: one name, ours, nobody else. Deletable.
        let cached = LinkFacts {
            external_links: 0,
            link_count: 1,
            freeable_bytes: 10,
            data_missing: false,
            shared_blocks: None,
        };
        let files = vec![a.clone()];
        assert_eq!(recheck(&files, &cached).external_links, 0);

        // Then the media library hardlinks it, as it would between two passes.
        let b = dir.join("b.mkv");
        std::fs::hard_link(&a, &b).expect("hard_link");
        let now = recheck(&files, &cached);
        assert_eq!(
            now.external_links, 1,
            "a name appeared since the scan, so the torrent is no longer free to delete"
        );
        assert_eq!(
            now.freeable_bytes, 0,
            "and unlinking one of two frees nothing"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_recheck_of_a_vanished_file_reports_missing_not_deletable() {
        let missing = std::env::temp_dir().join("hydranos-recheck-absent-7c1f");
        let r = recheck(&[missing], &LinkFacts::default());
        assert!(r.data_missing);
        assert_eq!(r.external_links, 0, "nothing measured, nothing claimed");
    }

    /// Not reachable through `compute`'s own dedup, but the guard has to hold
    /// on its own: an over-count must never read as "free to delete".
    #[test]
    fn an_impossible_owner_count_fails_safe() {
        let mut entries = vec![e("a", &[("/t/x.bin", st(9, 1, 10))])];
        entries.push(e("b", &[("/t/y.bin", st(9, 1, 10))]));
        let got = compute(&entries);
        assert_eq!(
            got["a"].external_links, 1,
            "two names on a one-link inode is incoherent, so keep"
        );
    }

    /// A volume that is not reachable reads as unknown, even when the scan
    /// already recorded it as unreadable (zeros that look like a measurement).
    #[test]
    fn an_unreachable_volume_is_unknown_not_a_deletable_zero() {
        let root = std::env::temp_dir().join("hydranos-offline-volume-d144");
        let _ = std::fs::remove_dir_all(&root);
        let files = vec![root.join("a.bin"), root.join("b.bin")];
        let scanned = compute(&[e("t", &[("/x/a.bin", None), ("/x/b.bin", None)])]);
        let cached = scanned["t"];
        assert!(cached.data_missing && cached.external_links == 0);
        assert!(
            guard(&files, &root, &cached).is_err(),
            "an unreachable save path must never let a removal through"
        );
    }

    /// Files deleted from a reachable save path stay removable.
    #[test]
    fn deleted_files_on_a_reachable_volume_stay_removable() {
        let root =
            std::env::temp_dir().join(format!("hydranos-deleted-d144-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("dir");
        let cached = LinkFacts {
            data_missing: true,
            ..Default::default()
        };
        let r = guard(&[root.join("gone.bin")], &root, &cached);
        let _ = std::fs::remove_dir_all(&root);
        assert!(r.is_ok());
    }

    fn with_sharing(index: u64, links: u64, size: u64, sharing: BlockSharing) -> Option<FileId> {
        st(index, links, size).map(|f| FileId { sharing, ..f })
    }

    fn one(sharing: BlockSharing) -> Option<bool> {
        compute(&[e("t", &[("/t/a", with_sharing(1, 1, 10, sharing))])])["t"].shared_blocks
    }

    /// The fact itself: yes, no, or cannot tell.
    #[test]
    fn reflink_fact_is_yes_no_or_unknown() {
        assert_eq!(one(BlockSharing::Shared), Some(true));
        assert_eq!(one(BlockSharing::NotShared), Some(false));
        assert_eq!(one(BlockSharing::Unsupported), None, "ZFS: unknown");
        assert_eq!(one(BlockSharing::Unmeasured), None, "old blob: unknown");
        let none = compute(&[e("t", &[])]);
        assert_eq!(none["t"].shared_blocks, None, "no file, nothing known");
    }

    /// One clone says yes whatever the others say; "no" needs EVERY file
    /// measured and unshared.
    #[test]
    fn reflink_fact_over_several_files() {
        let of = |a, b| {
            compute(&[e(
                "t",
                &[
                    ("/t/1", with_sharing(1, 1, 10, a)),
                    ("/t/2", with_sharing(2, 1, 10, b)),
                ],
            )])["t"]
                .shared_blocks
        };
        use BlockSharing::*;
        assert_eq!(of(NotShared, Shared), Some(true));
        assert_eq!(of(Unsupported, Shared), Some(true));
        assert_eq!(of(NotShared, NotShared), Some(false));
        assert_eq!(of(NotShared, Unsupported), None, "one unknown file");
        let missing = compute(&[e(
            "t",
            &[("/t/1", with_sharing(1, 1, 10, NotShared)), ("/t/2", None)],
        )]);
        assert_eq!(missing["t"].shared_blocks, None, "one unreadable file");
    }

    /// The numbers a rule on `external_links` reads do not move for a clone:
    /// the new fact is its own condition, and nothing else changes.
    #[test]
    fn reflink_leaves_the_existing_numbers_exactly_as_they_were() {
        let table = |s| {
            vec![
                e("A", &[("/t/A", with_sharing(1, 2, 1000, s))]),
                e("C", &[("/t/C", with_sharing(3, 2, 1000, s))]),
                e("Cx", &[("/x/C", with_sharing(3, 2, 1000, s))]),
                e("D", &[("/t/D", with_sharing(4, 1, 1000, s))]),
            ]
        };
        let strip = |mut m: HashMap<String, LinkFacts>| {
            m.values_mut().for_each(|f| f.shared_blocks = None);
            m
        };
        let before = compute(&table(BlockSharing::Unmeasured));
        for s in [
            BlockSharing::Unsupported,
            BlockSharing::NotShared,
            BlockSharing::Shared,
        ] {
            assert_eq!(strip(compute(&table(s))), before, "{s:?}");
        }
        assert_eq!(before["D"].external_links, 0);
        assert_eq!(before["D"].freeable_bytes, 1000);
        let shared = compute(&table(BlockSharing::Shared));
        assert_eq!(
            shared["D"].external_links, 0,
            "a clone is not an external name"
        );
        assert_eq!(shared["D"].freeable_bytes, 1000);
        assert_eq!(
            usage(&table(BlockSharing::Shared)),
            DiskUsage {
                cloned_files: 3,
                ..usage(&table(BlockSharing::Unmeasured))
            },
            "only the clone counter moves"
        );
    }

    #[test]
    fn reflink_usage_counts_cloned_and_unmeasurable_files() {
        let got = usage(&[
            e(
                "a",
                &[("/t/a", with_sharing(1, 1, 100, BlockSharing::Shared))],
            ),
            e(
                "b",
                &[("/t/b", with_sharing(2, 1, 100, BlockSharing::Unsupported))],
            ),
            e(
                "b2",
                &[("/t/b", with_sharing(2, 1, 100, BlockSharing::Unsupported))],
            ),
            e(
                "c",
                &[("/t/c", with_sharing(3, 1, 100, BlockSharing::NotShared))],
            ),
        ]);
        assert_eq!(got.cloned_files, 1);
        assert_eq!(got.clone_unmeasurable_files, 1, "one file, two torrents");
        assert_eq!(got.shared_bytes, 0, "unchanged: names only");
    }

    /// A blob written before the clone check: flag 1 on every present file.
    #[test]
    fn reflink_old_blob_reads_as_not_measured() {
        let mut old = Vec::new();
        for (flag, idx) in [(1u8, 7u64), (0u8, 0u64)] {
            old.push(flag);
            for v in [u64::from(flag), idx, 2, 4096] {
                old.extend_from_slice(&v.to_le_bytes());
            }
        }
        let got = unpack(&old).expect("an old blob still reads");
        assert_eq!(got[0].map(|f| f.sharing), Some(BlockSharing::Unmeasured));
        assert_eq!(got[0].map(|f| f.index), Some(7));
        assert_eq!(got[1], None);
        let facts = compute(&[("t".into(), vec![(PathBuf::from("/t/a"), got[0])])]);
        assert_eq!(facts["t"].external_links, 1, "nlink 2, one name ours");
        assert_eq!(facts["t"].shared_blocks, None, "not measured");
    }

    #[test]
    fn reflink_every_sharing_value_survives_the_store() {
        let stats: Vec<_> = [
            BlockSharing::Unmeasured,
            BlockSharing::NotShared,
            BlockSharing::Shared,
            BlockSharing::Unsupported,
        ]
        .into_iter()
        .enumerate()
        .map(|(i, s)| with_sharing(i as u64 + 1, 1, 5, s))
        .collect();
        assert_eq!(unpack(&pack(&stats)), Some(stats.clone()));
        // A file that could not be read has no sharing to carry.
        let mixed = vec![None, with_sharing(2, 1, 5, BlockSharing::Shared), None];
        assert_eq!(unpack(&pack(&mixed)), Some(mixed));
        // A tail that is not ours (unknown code, wrong end marker) is a blob
        // that cannot be read at all, not a file read as unreadable.
        let mut bad = pack(&stats);
        bad[stats.len() * PACKED_FILE] = 9;
        assert_eq!(unpack(&bad), None, "unknown sharing code");
        let mut bad = pack(&stats);
        *bad.last_mut().unwrap() = 0;
        assert_eq!(unpack(&bad), None, "unknown tail marker");
    }

    /// `unpack` as it was in 4d7583625 (before the clone measurement): a flag
    /// byte of exactly 1 is a file, anything else reads as an unreadable
    /// file, and a blob that is not a whole number of 33-byte records is
    /// refused whole. Kept to prove what a binary from before does with a
    /// blob written by this one.
    #[allow(clippy::type_complexity)]
    fn unpack_before_clones(blob: &[u8]) -> Option<Vec<Option<(u64, u64, u64, u64)>>> {
        if !blob.len().is_multiple_of(33) {
            return None;
        }
        let word =
            |c: &[u8], i: usize| u64::from_le_bytes(c[1 + i * 8..9 + i * 8].try_into().unwrap());
        Some(
            blob.as_chunks::<33>()
                .0
                .iter()
                .map(|c| (c[0] == 1).then(|| (word(c, 0), word(c, 1), word(c, 2), word(c, 3))))
                .collect(),
        )
    }

    /// `pack` as it was in 4d7583625.
    fn pack_before_clones(stats: &[Option<FileId>]) -> Vec<u8> {
        let mut out = Vec::new();
        for st in stats {
            match st {
                Some(id) => {
                    out.push(1);
                    for v in [id.volume, id.index, id.links, id.size] {
                        out.extend_from_slice(&v.to_le_bytes());
                    }
                }
                None => out.extend_from_slice(&[0u8; 33]),
            }
        }
        out
    }

    /// ⭐ A binary from before this change reads the blobs this one writes.
    /// It must never read a file as MISSING (`data_missing` is a field a
    /// deletion rule can use): it has to refuse the whole blob, which reads as
    /// "not measured" and matches nothing.
    #[test]
    fn reflink_an_older_binary_refuses_a_measured_blob_and_never_loses_a_file() {
        for n in 0..=200usize {
            let stats: Vec<_> = (0..n)
                .map(|i| {
                    let s = [
                        BlockSharing::Shared,
                        BlockSharing::NotShared,
                        BlockSharing::Unsupported,
                    ][i % 3];
                    with_sharing(i as u64 + 1, 1 + (i as u64 % 3), 10, s)
                })
                .collect();
            let blob = pack(&stats);
            if n == 0 {
                assert!(blob.is_empty(), "nothing to measure, nothing written");
                continue;
            }
            assert_ne!(blob.len() % PACKED_FILE, 0, "n = {n}");
            assert_eq!(
                unpack_before_clones(&blob),
                None,
                "n = {n}: an old binary refuses the blob whole"
            );
            assert_eq!(unpack(&blob), Some(stats), "n = {n}: and this one reads it");
        }
    }

    /// A blob nobody asked clone questions of is, byte for byte, what it
    /// always was: the same bytes for old binaries, the same bytes read back.
    #[test]
    fn reflink_a_blob_without_a_measurement_is_the_old_format_byte_for_byte() {
        for n in 0..=70usize {
            let stats: Vec<_> = (0..n)
                .map(|i| {
                    if i % 4 == 3 {
                        None
                    } else {
                        st(i as u64 + 1, 1 + (i as u64 % 2), 100 + i as u64)
                    }
                })
                .collect();
            let blob = pack(&stats);
            assert_eq!(blob, pack_before_clones(&stats), "n = {n}");
            assert_eq!(blob.len(), n * PACKED_FILE);
            assert_eq!(unpack(&blob), Some(stats.clone()), "n = {n}");
            let old = unpack_before_clones(&blob).unwrap();
            assert_eq!(old.len(), n);
        }
    }

    /// The length alone says how many files a measured blob holds, for every
    /// count; a length that no count produces is no blob.
    #[test]
    fn reflink_the_tail_length_says_the_file_count_without_ambiguity() {
        let mut seen = std::collections::HashMap::new();
        for n in 1..=3000usize {
            let blob = pack(&vec![with_sharing(1, 1, 1, BlockSharing::Shared); n]);
            assert_eq!(blob.len() % PACKED_FILE, 1, "n = {n}");
            assert_eq!(seen.insert(blob.len(), n), None, "n = {n}: length reused");
            assert_eq!(unpack(&blob).map(|v| v.len()), Some(n), "n = {n}");
        }
        for len in (0..seen.keys().max().copied().unwrap()).filter(|l| l % 33 == 1) {
            if !seen.contains_key(&len) {
                assert_eq!(unpack(&vec![1u8; len]), None, "len {len} is no count");
            }
        }
    }

    /// The deletion guard of a `shared_blocks` rule, on this machine's temp
    /// filesystem: whatever it is, it must never let a file through unless it
    /// was PROVEN unshared (on tmpfs/ZFS nothing is, so it refuses).
    #[test]
    fn reflink_guard_refuses_what_it_cannot_prove() {
        let dir = std::env::temp_dir().join(format!("hydranos-rbguard-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.bin");
        std::fs::write(&a, b"0123456789").unwrap();
        let verdict = recheck_shared_blocks(std::slice::from_ref(&a));
        let guarded = guard_shared_blocks(&[a]);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(guarded.is_ok(), verdict == Some(false));
        assert!(guard_shared_blocks(&[]).is_err(), "nothing measured");
        assert!(
            guard_shared_blocks(&[std::path::PathBuf::from("/nonexistent-reflink-x")]).is_err()
        );
    }
}

#[cfg(test)]
mod payload_sharing_tests {
    use super::*;
    fn measured(volume: u64, index: u64) -> Vec<u8> {
        pack(&[Some(FileId {
            volume,
            index,
            links: 2,
            size: 10,
            sharing: Default::default(),
        })])
    }
    #[test]
    fn payload_sharing_uses_file_identity_not_link_count() {
        let a = measured(1, 7);
        let same = measured(1, 7);
        let copy = measured(1, 8);
        let other_device = measured(2, 7);
        assert_eq!(shared_payload_files(&[Some(&a), Some(&same)]), Some(true));
        assert_eq!(shared_payload_files(&[Some(&a), Some(&copy)]), Some(false));
        assert_eq!(
            shared_payload_files(&[Some(&a), Some(&other_device)]),
            Some(false)
        );
    }
    #[test]
    fn payload_sharing_never_guesses_without_complete_measurements() {
        let a = measured(1, 7);
        let missing = pack(&[None]);
        assert_eq!(shared_payload_files(&[Some(&a), None]), None);
        let copy = measured(1, 8);
        assert_eq!(shared_payload_files(&[Some(&a), Some(&copy), None]), None);
        assert_eq!(shared_payload_files(&[Some(&a), Some(&missing)]), None);
        assert_eq!(shared_payload_files(&[Some(&a), Some(&[1, 2])]), None);
        assert_eq!(shared_payload_files(&[Some(&[]), Some(&[])]), None);
    }
}
