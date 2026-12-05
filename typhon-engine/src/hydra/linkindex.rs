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

use crate::platform::FileId;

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
        for (_, st) in files {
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
        out.insert(hash.clone(), f);
    }
    out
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

/// Bytes one file takes in a stored measurement: a presence flag, then
/// volume, index, links and size as little-endian u64.
const PACKED_FILE: usize = 33;

/// One torrent's measurement, in file order, as the store keeps it.
///
/// A BLOB per torrent rather than a row per file: a million torrents are some
/// three million files, and a row each would mean three million keys to write
/// and to read back for every pass. The paths are NOT stored -- they are
/// derived from the torrent's own metadata and its save path, the same way the
/// measurement was taken, so a stored row is only valid against the save path
/// it was measured under (the store keeps that beside it).
pub fn pack(stats: &[Option<FileId>]) -> Vec<u8> {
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
    out
}

/// The reverse of `pack`. `None` for a blob that is not a whole number of
/// files: a truncated measurement is treated as no measurement, never as a
/// shorter torrent whose missing tail would read as "no names of ours".
pub fn unpack(blob: &[u8]) -> Option<Vec<Option<FileId>>> {
    if !blob.len().is_multiple_of(PACKED_FILE) {
        return None;
    }
    let word = |c: &[u8], i: usize| u64::from_le_bytes(c[1 + i * 8..9 + i * 8].try_into().unwrap());
    Some(
        blob.as_chunks::<PACKED_FILE>()
            .0
            .iter()
            .map(|c| {
                (c[0] == 1).then(|| FileId {
                    volume: word(c, 0),
                    index: word(c, 1),
                    links: word(c, 2),
                    size: word(c, 3),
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
