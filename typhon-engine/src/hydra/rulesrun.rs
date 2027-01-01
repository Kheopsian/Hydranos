//! Running workflows: gather the facts, match, then act.
//!
//! Deliberately separate from `rules`, which is pure. Everything that needs an
//! engine, a store or a clock lives here, so the matching logic stays testable
//! without any of them.
//!
//! ## The two-phase pass, which is not an optimisation
//!
//! Matching walks the engine's torrent map; applying stops torrents, edits the
//! store and can start a data move. Doing the second inside the first would
//! hold the engine's map for the whole duration of the actions -- on a rule
//! matching a few hundred torrents that is long enough to be felt everywhere
//! else. So: collect the matches, drop everything, then act.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use crate::engines::EngineHost;
use crate::linkindex::{self, LinkFacts};
use crate::rules::{self, Action, Facts, Workflow};
use crate::store::{ActivityEntry, Store};

/// A torrent one workflow decided about, carried between the two phases.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Match {
    pub info_hash: String,
    pub name: String,
    pub engine: String,
    pub total_size: f64,
    /// Actions still worth doing: the ones it is already satisfying are
    /// dropped here, so `applied` counts changes rather than passes.
    pub actions: Vec<Action>,
    /// What a webhook action posts, built from the facts the rule matched
    /// on. None when the workflow has no webhook: most do not, and a pass
    /// over a million torrents need not build a document per match.
    #[serde(skip)]
    pub payload: Option<serde_json::Value>,
}

#[derive(Debug, Default, serde::Serialize)]
pub struct PassReport {
    pub workflow_id: String,
    pub workflow_name: String,
    pub matched: usize,
    pub applied: usize,
    pub skipped: usize,
    pub failed: usize,
    /// Bytes the delete action would free, for the free-space accounting.
    pub freed_bytes: f64,
    pub capped: bool,
    /// The pass would have deleted more than half of a catalogue, which no
    /// rule means to do: it was stopped and nothing is applied.
    pub breaker: bool,
    /// Deletes dropped at the last look: the torrent no longer matched on
    /// facts read just before the action (also counted in `skipped`).
    pub stale: usize,
}

/// Build the fact table for one engine.
///
/// One store query for the whole session -- an index-only scan -- joined to the
/// engine's live map in memory. The alternative, a lookup per torrent, is
/// 300 000 queries.
///
/// ⚠️ `want_free_space` is not an optimisation to take lightly. It is one
/// `statvfs` per distinct save path, and a library where every torrent has its
/// own folder has as many save paths as torrents: 915 000 of them in
/// production, which kept this function -- then under the store's writer lock
/// -- busy for over twenty seconds a pass. A rule that does not read the field
/// does not pay for it.
/// The facts a pass pays for only when a workflow reads them.
#[derive(Debug, Clone, Copy, Default)]
pub struct Want {
    /// A `statvfs` per save path (see `gather`).
    pub free_space: bool,
    /// A copy of every torrent's tracker list.
    pub trackers: bool,
}

impl Want {
    pub fn of(w: &Workflow) -> Self {
        Want {
            free_space: rules::uses_field(&w.when, "free_space"),
            trackers: w.then.iter().any(Action::needs_trackers),
        }
    }
}

/// `stored` is `StoreLock::workflow_facts` of the engine, read beforehand: this
/// walks a million torrents and takes no store connection at all.
pub fn gather(
    host: &EngineHost,
    stored: &std::collections::HashMap<String, crate::store::WorkflowFacts>,
    engine_id: &str,
    links: &std::collections::HashMap<String, LinkFacts>,
    want: Want,
) -> Vec<Facts> {
    let want_free_space = want.free_space;
    let Some(engine) = host.engines().iter().find(|e| e.id == engine_id) else {
        return Vec::new();
    };
    let now = crate::store::now_secs() as f64;
    // statvfs once per distinct save_path, not once per torrent: a catalogue
    // shares a handful of them, and the syscall is the same answer every time.
    let mut free_by_path: std::collections::HashMap<String, f64> = std::collections::HashMap::new();

    engine
        .manager
        .all()
        .into_iter()
        .map(|t| {
            let hash: String = typhon_engine::torrent::hex_encode(&t.info_hash);
            let s = stored.get(&hash).cloned().unwrap_or_default();
            let free_space = if s.save_path.is_empty() || !want_free_space {
                rules::NEVER
            } else {
                *free_by_path
                    .entry(s.save_path.clone())
                    .or_insert_with(|| free_space_at(&s.save_path))
            };
            let l = links.get(&hash);
            facts_of(&t, hash, s, engine_id, l, free_space, now, want.trackers)
        })
        .collect()
}

fn free_space_at(save_path: &str) -> f64 {
    crate::platform::free_space(std::path::Path::new(save_path))
        .map(|b| b as f64)
        .unwrap_or(rules::NEVER)
}

/// The facts of ONE torrent, for an event.
///
/// ⚠️ Not `gather` filtered down: that reads the store row of every torrent
/// in the session, a million of them, to answer about one that just finished.
/// This is one engine lookup and one indexed row. `None` when either side has
/// never heard of the torrent.
pub fn gather_one(
    host: &EngineHost,
    store: &Store,
    engine_id: &str,
    info_hash: &str,
) -> Option<Facts> {
    // One torrent: its tracker list and its free space cost nothing worth saving.
    let want = Want {
        free_space: true,
        trackers: true,
    };
    gather_one_with(host, store, engine_id, info_hash, want)
}

/// `gather_one`, paying only for the facts `want` names. A question about a
/// torrent that reads neither the free space nor the trackers asks the
/// filesystem nothing.
pub fn gather_one_with(
    host: &EngineHost,
    store: &Store,
    engine_id: &str,
    info_hash: &str,
    want: Want,
) -> Option<Facts> {
    let engine = host.engines().iter().find(|e| e.id == engine_id)?;
    let t = engine.manager.get(&crate::store::hex20(info_hash)?)?;
    let s = store
        .workflow_facts_of(engine_id, info_hash)
        .ok()
        .flatten()?;
    let free_space = if s.save_path.is_empty() || !want.free_space {
        rules::NEVER
    } else {
        free_space_at(&s.save_path)
    };
    let now = crate::store::now_secs() as f64;
    // No link facts: an event workflow may not ask for them (see
    // `CompileError::LinkFieldOnEvent`), so NEVER is the honest answer.
    // `link_facts_one` adds them for a question about a scheduled rule.
    Some(facts_of(
        &t,
        info_hash.to_string(),
        s,
        engine_id,
        None,
        free_space,
        now,
        want.trackers,
    ))
}

/// The link facts of ONE torrent, from what the link scanner already stored.
///
/// ⚠️ No scan, no `stat`: `external_links` is a property of the whole
/// catalogue, so the answer is the one the scanner published for the list
/// (`EngineHost::link_summary`), the very number a pass reads. `data_missing`
/// comes from the torrent's own stored row. `freeable_bytes` needs the sizes of
/// every file, which the summary does not keep: it stays unmeasured. A torrent
/// the scanner has not reached keeps `NEVER`, as in a pass.
pub fn link_facts_one(host: &EngineHost, store: &Store, engine_id: &str, f: &mut Facts) {
    let Some(raw) = crate::store::hex20(&f.info_hash) else {
        return;
    };
    // ⚠️ Only for a torrent whose stored row describes it AS IT IS NOW (its
    // save path, its number of files). The summary is keyed by hash and
    // published rarely: a torrent added again, moved, or whose row was just
    // dropped would otherwise read the numbers of what it used to be, where a
    // pass reads "unknown" (`links_from_measured`).
    let session: std::sync::Arc<str> = engine_id.into();
    let Some(entry) = host
        .get(engine_id)
        .and_then(|e| e.manager.get(&raw))
        .and_then(|t| entry_for(&session, &t))
    else {
        return;
    };
    let Ok(Some((files, missing, saved))) = store.link_row_counts(&f.info_hash, engine_id) else {
        return;
    };
    if saved != *entry.save_path || files != entry.files as i64 {
        return;
    }
    if let Some(c) = host.link_summary().get(&raw) {
        f.link_count = c.link_count as f64;
        f.external_links = c.external_links as f64;
        f.shared_blocks = c.shared_blocks;
    }
    f.data_missing = missing >= files;
}

/// A swarm count, or NEVER while no tracker has answered for the torrent.
fn swarm_fact(known: &std::sync::atomic::AtomicBool, n: &std::sync::atomic::AtomicU32) -> f64 {
    if known.load(Ordering::Relaxed) {
        n.load(Ordering::Relaxed) as f64
    } else {
        rules::NEVER
    }
}

/// One torrent's facts, from the engine's live state and the store's row.
/// The single place a `Facts` is built, so a pass and an event read the same.
// Every argument is a distinct input the caller already holds; a parameter struct would only move the list.
#[allow(clippy::too_many_arguments)]
fn facts_of(
    t: &std::sync::Arc<typhon_engine::torrent::meta::TorrentState>,
    hash: String,
    s: crate::store::WorkflowFacts,
    engine_id: &str,
    l: Option<&LinkFacts>,
    free_space: f64,
    now: f64,
    want_trackers: bool,
) -> Facts {
    let tracker_err = t
        .last_announce_error
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    let downloaded = t.total_downloaded.load(Ordering::Relaxed) as f64;
    let uploaded = t.total_uploaded.load(Ordering::Relaxed) as f64;
    let size = t.meta.total_size as f64;
    // What the torrent is after: all of it, or the files not skipped.
    let wanted = t.wanted_size().map_or(size, |w| w as f64);
    let completed = t.completed_time.load(Ordering::Relaxed);

    Facts {
        info_hash: hash,
        name: t.meta.name.clone(),
        category: s.category,
        tags: s.tags,
        engine: engine_id.to_string(),
        save_path: s.save_path,
        // The engine's flag is the effective state; the store's is the
        // operator's intent. A condition on `user_paused` means the
        // intent, which is what a person clicked.
        user_paused: s.paused,
        multi_file: t.meta.files.len() > 1,
        private: t.meta.private,
        trackers: if want_trackers {
            t.live_trackers.read().iter().flatten().cloned().collect()
        } else {
            Vec::new()
        },

        // From the pieces held, not from what this client downloaded: a
        // torrent added over its data (seed mode, a cross-seed) read about 0 %
        // in 4.3 while the list showed it complete.
        progress: if wanted > 0.0 {
            ((wanted - t.bytes_to_fetch() as f64) / wanted * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        },
        // The row's definition (`row::share_ratio`). Uploaded / downloaded
        // here made a cross-seed 0 for every rule while its row read 3.2
        // (02/10/2026): "ratio > 2" never matched what the operator saw.
        ratio: crate::row::torrent_ratio(t),
        total_size: size,
        total_uploaded: uploaded,
        total_downloaded: downloaded,
        // The engine accumulates this; the store column never gets
        // written, which is why the field used to be withheld.
        seeding_time: t.seed_time_now(now as i64) as f64,
        added_age: if s.added_time > 0.0 {
            now - s.added_time
        } else {
            rules::NEVER
        },
        // ⚠️ NEVER, not zero. A torrent that has not completed has no
        // completion age, and any finite stand-in would satisfy
        // "completed less than a day ago". See rules::NEVER.
        completed_age: if completed > 0 {
            now - completed as f64
        } else {
            rules::NEVER
        },
        // ⚠️ Everything below used to fall through `..Default::default()`
        // and read 0 or "" for every torrent in the catalogue, while
        // being offered in the field picker. `num_peers == 0` matched
        // EVERYTHING; a condition on a tracker matched nothing.
        // ⚠️ The ENGINE's state is not the state anyone sees. It says
        // "paused" for any halt and cannot tell a scheduler hold from a
        // user pressing stop, so `derive_state` folds in the intent --
        // and the list does the same. Reporting the raw one here would
        // make `state == stopped` match torrents the UI shows as
        // queued, which is a view contradicting another.
        state: crate::row::derive_state_static(
            typhon_engine::rpc::dispatch::state_of(
                t,
                t.status.load(Ordering::Relaxed),
                t.is_paused.load(Ordering::Relaxed),
                // Not the check's flag: a recheck of a stopped torrent is
                // shown as checking, but a workflow that has seen it stopped
                // for a week would lose that week to every recheck. A hold
                // for proof is another matter: the torrent is not stopped,
                // it is being proven, and a "delete when stopped" must not
                // reach it.
                t.held_for_proof(),
            ),
            s.paused,
        )
        .to_string(),
        tracker_host: t
            .live_trackers
            .read()
            .iter()
            .flatten()
            .next()
            .map(|u| typhon_engine::rpc::dispatch::tracker_host_of(u))
            .unwrap_or_default(),
        tracker_error: !tracker_err.is_empty(),
        tracker_error_msg: tracker_err,
        tracker_error_class: t.tracker_error_class().to_string(),
        torrent_error: t.status.load(Ordering::Relaxed)
            == typhon_engine::torrent::meta::TorrentStatus::Error as u8,
        upload_rate: t.upload_rate.get() as f64,
        download_rate: t.download_rate.get() as f64,
        num_peers: t.peers_connected.load(Ordering::Relaxed) as f64,
        // NEVER until an announce or a scrape has answered: the atomics start
        // at 0, and `swarm_seeds == 0` must not match a swarm nobody measured.
        num_seeds: swarm_fact(&t.scrape_known, &t.scrape_seeders),
        swarm_seeds: swarm_fact(&t.scrape_known, &t.scrape_seeders),
        swarm_leechers: swarm_fact(&t.scrape_known, &t.scrape_leechers),
        free_space,
        // ⚠️ NEVER, not zero, when no scan ran. Zero is a measurement, and
        // `external_links == 0` means "safe to delete" -- defaulting to it
        // would arm every deletion rule against the whole catalogue before
        // a single file had been looked at.
        link_count: l.map(|x| x.link_count as f64).unwrap_or(rules::NEVER),
        external_links: l.map(|x| x.external_links as f64).unwrap_or(rules::NEVER),
        freeable_bytes: l.map(|x| x.freeable_bytes as f64).unwrap_or(rules::NEVER),
        data_missing: l.is_some_and(|x| x.data_missing),
        shared_blocks: l.and_then(|x| x.shared_blocks),
        // Filled by `fill_tag_ages`, and only for a rule that reads it.
        tag_ages: Vec::new(),
        // ⚠️⚠️ NO `..Default::default()` here, deliberately. It is what
        // let thirteen fields read 0 or "" for every torrent while the
        // picker offered them: `num_peers == 0` matched EVERYTHING, a
        // tracker condition matched nothing, and nothing complained.
        // Listing every field makes the compiler refuse a new one that
        // nobody taught this function to measure.
    }
}

/// The save path the ENGINE reads the files from.
///
/// ⚠️ Not the store's `save_path`, which is not always the same thing: for the
/// Internet Archive items the store records the item's own folder
/// (`…/internet-archive/<item>`) while the engine holds its parent and adds the
/// torrent's name, like every multi-file torrent. Resolving from the store's
/// value put the name in twice, and 17 000 torrents that were seeding normally
/// were reported as having lost their files. The engine's path is the one that
/// actually serves the bytes, so it is the one to measure.
pub fn engine_save_path(t: &typhon_engine::torrent::meta::TorrentState) -> String {
    t.save_path.read().to_string_lossy().into_owned()
}

/// Where one torrent's files live on disk.
///
/// The layout rule `dedup::Layout::on_disk` encodes: a multi-file torrent puts
/// its files under a folder named after the torrent, a single-file one is the
/// name itself at the root of save_path.
///
/// ⚠️ Walking save_path instead would collect the NEIGHBOURS of a torrent that
/// shares a folder and credit it with their links. And the guard has to use
/// the SAME layout as the scan: two resolutions that disagree would protect one
/// set of files while measuring another. `link_guard` does not call this
/// function: it takes the engine's save path (`engine_save_path`) and
/// resolves each file with `meta.disk_path` itself (leaving out the
/// zero-length ones), the call this function makes for the scan.
pub fn torrent_files(
    t: &std::sync::Arc<typhon_engine::torrent::meta::TorrentState>,
    save_path: &str,
) -> Vec<std::path::PathBuf> {
    let base = std::path::Path::new(save_path);
    (0..t.meta.files.len())
        .map(|i| t.meta.disk_path(base, i))
        .collect()
}

/// Where a catalogue entry's files come from.
#[derive(Debug, Clone)]
pub enum CatalogueFiles {
    /// The engine's own metadata, resolved when asked (`CatalogueEntry::paths`).
    ///
    /// ⚠️ Weak: the scanner holds its catalogue for the hours a sweep lasts,
    /// and a torrent removed in the meantime is let go rather than kept alive
    /// by it. Its entry then resolves to nothing and is skipped.
    Torrent(std::sync::Weak<typhon_engine::torrent::meta::TorrentState>),
    /// Paths given as they are, for a catalogue no engine stands behind.
    #[cfg(test)]
    Fixed(Box<[std::path::PathBuf]>),
}

/// One torrent copy as the link index sees it: where it lives and how many
/// files it has there. No syscall has happened yet.
///
/// ⚠️ The paths are NOT held. They used to be, one `PathBuf` per file: 1.7 GB
/// at a million torrents, kept for the whole of an hours-long sweep and built
/// again by every summary refresh and every workflow pass. They are a pure
/// function of the torrent's metadata and `save_path`, so they are resolved
/// when a batch is about to be measured and dropped with it.
#[derive(Debug, Clone)]
pub struct CatalogueEntry {
    pub info_hash: String,
    /// The engine's id, one allocation shared by all its entries.
    pub session: std::sync::Arc<str>,
    /// The save path when the catalogue was taken, interned: a million
    /// torrents live under a few hundred folders.
    pub save_path: std::sync::Arc<str>,
    /// How many files `paths` resolves to.
    pub files: usize,
    pub source: CatalogueFiles,
}

impl CatalogueEntry {
    /// An entry with its paths spelled out, no engine behind it.
    #[cfg(test)]
    pub fn fixed(
        info_hash: &str,
        session: &str,
        save_path: &str,
        paths: Vec<std::path::PathBuf>,
    ) -> Self {
        CatalogueEntry {
            info_hash: info_hash.to_string(),
            session: session.into(),
            save_path: save_path.into(),
            files: paths.len(),
            source: CatalogueFiles::Fixed(paths.into_boxed_slice()),
        }
    }

    /// The copy's files, by `torrent_files` -- the very resolution the guard
    /// re-measures with. `None` once the torrent has left its engine.
    pub fn paths(&self) -> Option<Vec<std::path::PathBuf>> {
        match &self.source {
            CatalogueFiles::Torrent(t) => t.upgrade().map(|t| torrent_files(&t, &self.save_path)),
            #[cfg(test)]
            CatalogueFiles::Fixed(p) => Some(p.to_vec()),
        }
    }
}

impl CatalogueEntry {
    /// The scan found every file of this copy whole: when the engine never
    /// recorded the filesystem they are on (a seed that never had a peer, one
    /// that was moved), record it now. It is what tells, once they are gone,
    /// files deleted from a disk that is not mounted (`proven_deleted`).
    pub fn note_volume(&self, stats: &[Option<crate::platform::FileId>]) {
        let t = match &self.source {
            CatalogueFiles::Torrent(t) => t.upgrade(),
            #[cfg(test)]
            CatalogueFiles::Fixed(_) => None,
        };
        let Some(t) = t else { return };
        if t.data_vol.load(Ordering::Relaxed) != 0 || stats.len() != t.meta.files.len() {
            return;
        }
        let whole = t
            .meta
            .files
            .iter()
            .zip(stats)
            .all(|(f, st)| f.length == 0 || st.is_some_and(|s| s.size >= f.length));
        if whole {
            t.note_data_vol_of_files();
        }
    }
}

/// The store's half of the catalogue, per engine: which copies it knows.
/// The only part that needs a store connection, taken a page at a time (see
/// `StoreLock::session_hashes`) so that no request waits for the whole read.
/// Then `catalogue_from`.
pub fn stored_copies(
    host: &EngineHost,
    store: &crate::store::StoreLock,
) -> Vec<(String, std::collections::HashSet<[u8; 20]>)> {
    host.engines()
        .iter()
        .map(|e| {
            (
                e.id.clone(),
                store.session_hashes(&e.id).unwrap_or_default(),
            )
        })
        .collect()
}

/// Every copy this node holds that the store knows. No store, no syscall, no
/// path built: a few seconds of walking the engines at a million torrents,
/// and some ninety bytes an entry.
pub fn catalogue_from(
    host: &EngineHost,
    known: &[(String, std::collections::HashSet<[u8; 20]>)],
) -> Vec<CatalogueEntry> {
    catalogue_where(host, |session, hash| {
        known
            .iter()
            .find(|(id, _)| id == session)
            .is_some_and(|(_, stored)| stored.contains(hash))
    })
}

/// The walk behind `catalogue_from`, with the question it asks of each
/// torrent left to the caller: `stored(session, raw hash)`, whether the store
/// knows the copy. The link scanner no longer builds a catalogue at all (see
/// `entry_for`): the whole one is ~200 MB, and building it every few minutes
/// was part of a ~3 GiB peak.
pub fn catalogue_where(
    host: &EngineHost,
    stored: impl Fn(&str, &[u8; 20]) -> bool,
) -> Vec<CatalogueEntry> {
    let mut out = Vec::new();
    let mut folders: std::collections::HashMap<String, std::sync::Arc<str>> =
        std::collections::HashMap::new();
    for engine in host.engines().iter() {
        let session: std::sync::Arc<str> = engine.id.as_str().into();
        for t in engine.manager.all() {
            // A copy the store does not know is not part of any pass.
            if !stored(&engine.id, &t.info_hash) {
                continue;
            }
            let save_path = engine_save_path(&t);
            if save_path.is_empty() {
                continue;
            }
            let info_hash: String = typhon_engine::torrent::hex_encode(&t.info_hash);
            let files = if t.meta.multi_file {
                t.meta.files.len()
            } else {
                1
            };
            let save_path = folders
                .entry(save_path)
                .or_insert_with_key(|k| k.as_str().into())
                .clone();
            out.push(CatalogueEntry {
                info_hash,
                session: session.clone(),
                save_path,
                files,
                source: CatalogueFiles::Torrent(std::sync::Arc::downgrade(&t)),
            });
        }
    }
    out
}

/// One torrent as the catalogue would list it, for a caller that already holds
/// the torrent and wants nothing else: the same save path, hash spelling and
/// file count as `catalogue_where`. `None` for a torrent with no save path.
pub fn entry_for(
    session: &std::sync::Arc<str>,
    t: &std::sync::Arc<typhon_engine::torrent::meta::TorrentState>,
) -> Option<CatalogueEntry> {
    let save_path = engine_save_path(t);
    if save_path.is_empty() {
        return None;
    }
    Some(CatalogueEntry {
        info_hash: typhon_engine::torrent::hex_encode(&t.info_hash),
        session: session.clone(),
        save_path: save_path.as_str().into(),
        files: if t.meta.multi_file {
            t.meta.files.len()
        } else {
            1
        },
        source: CatalogueFiles::Torrent(std::sync::Arc::downgrade(t)),
    })
}

/// The store's measurements of a catalogue, matched to it as they are read.
///
/// ⭐ A copy with no row, a row taken under another save path, or a row whose
/// file count no longer matches, is left OUT -- not answered with zeros. Its
/// facts then read `NEVER`, so no rule can match a torrent nobody has looked
/// at yet. Leaving it out also drops its names from `owned`, which can only
/// raise another torrent's `external_links`: the direction that keeps files.
pub struct RowMatcher<'a> {
    cat: &'a [CatalogueEntry],
    index: std::collections::HashMap<(&'a str, &'a str), usize>,
    got: Vec<(usize, i64, Vec<Option<crate::platform::FileId>>)>,
}

impl<'a> RowMatcher<'a> {
    pub fn new(cat: &'a [CatalogueEntry]) -> Self {
        let index = cat
            .iter()
            .enumerate()
            .map(|(i, c)| ((c.info_hash.as_str(), &*c.session), i))
            .collect();
        RowMatcher {
            cat,
            index,
            got: Vec::new(),
        }
    }

    /// One stored row, kept if it measures a copy of the catalogue as it is.
    pub fn offer(
        &mut self,
        info_hash: &str,
        session: &str,
        save_path: &str,
        measured_at: i64,
        blob: &[u8],
    ) {
        let Some(&i) = self.index.get(&(info_hash, session)) else {
            return;
        };
        let c = &self.cat[i];
        if save_path != &*c.save_path {
            return;
        }
        let Some(stats) = linkindex::unpack(blob) else {
            return;
        };
        if stats.len() != c.files {
            return;
        }
        self.got.push((i, measured_at, stats));
    }

    /// In catalogue order, whatever order the rows came in: `link_summary`
    /// lets the copy listed last win, and that has to be the same copy every
    /// time.
    pub fn finish(mut self) -> Measured {
        self.got.sort_unstable_by_key(|(i, _, _)| *i);
        let mut m = Measured {
            origin: Vec::with_capacity(self.got.len()),
            measured_at: Vec::with_capacity(self.got.len()),
            stats: Vec::with_capacity(self.got.len()),
        };
        for (i, at, st) in self.got {
            m.origin.push(i);
            m.measured_at.push(at);
            m.stats.push(st);
        }
        m
    }
}

/// What the store holds on a catalogue, in step: index in the catalogue,
/// when, and the stats in file order.
pub struct Measured {
    pub origin: Vec<usize>,
    pub measured_at: Vec<i64>,
    pub stats: Vec<Vec<Option<crate::platform::FileId>>>,
}

/// Read the store's measurements of `cat`, row by row. The connection is held
/// for one page of raw rows at a time (see `StoreLock::for_each_link_row`) and
/// the matching happens with it let go; the counting happens after, in
/// `links_from_measured`.
pub fn read_measured(
    cat: &[CatalogueEntry],
    store: &crate::store::StoreLock,
) -> anyhow::Result<Measured> {
    let mut m = RowMatcher::new(cat);
    store.for_each_link_row(|h, s, p, at, blob| m.offer(h, s, p, at, blob))?;
    Ok(m.finish())
}

/// The catalogue's link facts as the store last measured them.
pub struct StoredLinks {
    /// Each file named by its `linkindex::path_key`, not its path: see there.
    pub entries: Vec<linkindex::Entry<u64>>,
    /// Index in the catalogue each entry came from.
    pub origin: Vec<usize>,
    /// When each entry was measured, in step with `entries`.
    pub measured_at: Vec<i64>,
    pub links: HashMapFacts,
}

/// ⭐ THE computation of the link facts from the store. A workflow pass
/// (`rulesapi::decide`) and the list's summary (`linkscan::refresh_summary`)
/// both call this one, so the "Hardlinks" column and a condition on
/// `external_links` cannot be two definitions of one number.
///
/// A copy whose torrent left its engine since the catalogue was taken drops
/// out here, like a copy with no row: no names counted, nothing claimed.
pub fn links_from_measured(cat: &[CatalogueEntry], m: Measured) -> StoredLinks {
    let mut entries = Vec::with_capacity(m.origin.len());
    let mut origin = Vec::with_capacity(m.origin.len());
    let mut measured_at = Vec::with_capacity(m.origin.len());
    for ((i, at), stats) in m.origin.into_iter().zip(m.measured_at).zip(m.stats) {
        let Some(paths) = cat[i].paths() else {
            continue;
        };
        if paths.len() != stats.len() {
            continue;
        }
        let files = paths
            .iter()
            .map(|p| linkindex::path_key(p))
            .zip(stats)
            .collect();
        entries.push((cat[i].info_hash.clone(), files));
        origin.push(i);
        measured_at.push(at);
    }
    let links = linkindex::compute(&entries);
    StoredLinks {
        entries,
        origin,
        measured_at,
        links,
    }
}

/// What the list shows, from what a pass or the scanner just computed.
///
/// Keyed by hash alone, like `compute`'s answer: when two engines hold the same
/// torrent, the copy listed last wins in both, so the column dates the very
/// measurement whose count it shows.
pub fn link_summary(
    cat: &[CatalogueEntry],
    origin: &[usize],
    measured_at: &[i64],
    links: &HashMapFacts,
) -> linkindex::Summary {
    let mut out = linkindex::Summary::default();
    for (&i, &at) in origin.iter().zip(measured_at) {
        let hash = &cat[i].info_hash;
        let (Some(f), Some(raw)) = (links.get(hash), crate::store::hex20(hash)) else {
            continue;
        };
        out.insert(
            raw,
            linkindex::Cached {
                external_links: f.external_links,
                link_count: f.link_count,
                measured_at: at,
                shared_blocks: f.shared_blocks,
            },
        );
    }
    out
}

/// The store row for one measured copy.
pub fn link_row(
    c: &CatalogueEntry,
    stats: &[Option<crate::platform::FileId>],
    now: i64,
) -> crate::store::LinkRow {
    crate::store::LinkRow {
        info_hash: c.info_hash.clone(),
        session: c.session.to_string(),
        save_path: c.save_path.to_string(),
        measured_at: now,
        files: stats.len() as i64,
        missing: linkindex::missing_files(stats) as i64,
        stats: linkindex::pack(stats),
    }
}

/// How many threads stat at once.
///
/// ⭐ Measured, not guessed: on the 293k catalogue the scanning thread spent
/// **98% of its life inside `statx`** at ~43 ms a call -- pure disk wait on
/// cold ZFS metadata, near-zero CPU. Threads here buy overlap in the disk
/// queue, so the count is set against the storage and not against the CPU.
///
/// ⚠️ Not unbounded, and lower than when the scan ran on demand: these are
/// real `statx` on the pool that is also serving torrents, around the clock
/// now that the index is kept by a background thread.
pub fn scan_threads() -> usize {
    std::env::var("HYDRANOS_LINK_SCAN_THREADS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(16)
        .min(256)
}

/// Stat every file of a plan, in parallel. No lock held, no engine touched.
///
/// ## Why the work is pulled and not divided
///
/// ⚠️ A torrent is one unit of work here, and torrents are wildly uneven: an
/// Internet Archive item is three files, a season pack is eight hundred.
/// Handing each thread a contiguous slice of the plan would leave one of them
/// still stat-ing a pack long after the rest went idle. So the threads share a
/// cursor and take the next torrent when they finish one; the lock is held for
/// the length of an iterator step, against a work item that costs tens of
/// milliseconds.
///
/// The result comes back in plan order: a measurement whose shape depends on
/// thread scheduling is one nobody can reproduce from a log.
///
/// `blocks`: also ask whether each file shares blocks with another (one open
/// and a FIEMAP pass per file, see `platform::block_sharing`). False when no
/// enabled workflow reads `shared_blocks`: then this is the plain `stat` it has
/// always been, nothing is opened, and every file stays `Unmeasured`.
pub fn stat_plan_with(
    plan: Vec<(String, Vec<std::path::PathBuf>)>,
    threads: usize,
    blocks: bool,
) -> Vec<linkindex::Entry> {
    let planned = plan.len();
    let threads = threads.max(1).min(planned.max(1));
    let queue = std::sync::Mutex::new(plan.into_iter().enumerate());
    let mut numbered: Vec<(usize, linkindex::Entry)> = Vec::with_capacity(planned);

    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                let queue = &queue;
                scope.spawn(move || {
                    let mut mine: Vec<(usize, linkindex::Entry)> = Vec::new();
                    // One FIEMAP buffer (and per-volume filesystem answers)
                    // for every file this thread measures.
                    let mut buf = crate::platform::FiemapBuf::new();
                    loop {
                        // Locked only to hand out the next item, never across
                        // the syscalls that follow.
                        let next = queue.lock().unwrap().next();
                        let Some((i, (hash, paths))) = next else {
                            break;
                        };
                        let stats = paths
                            .into_iter()
                            .map(|p| {
                                let id = if blocks {
                                    crate::platform::file_id_measured(&p, &mut buf)
                                } else {
                                    crate::platform::file_id(&p)
                                };
                                (p, id)
                            })
                            .collect();
                        mine.push((i, (hash, stats)));
                    }
                    mine
                })
            })
            .collect();

        for w in workers {
            // A panicking scan must not be silently half a scan: `compute`
            // would read the missing torrents as having no names of ours and
            // call somebody else's hardlinks external.
            numbered.extend(w.join().expect("link scan thread panicked"));
        }
    });

    numbered.sort_unstable_by_key(|(i, _)| *i);
    numbered.into_iter().map(|(_, e)| e).collect()
}

/// Put freshly measured link facts on the candidates, and only on them.
///
/// The other torrents were not re-measured; changing their facts now would let
/// a torrent nobody just looked at into the pass.
pub fn patch_link_facts(
    facts: &mut [Facts],
    links: &HashMapFacts,
    want: &std::collections::HashSet<String>,
) {
    for f in facts.iter_mut().filter(|f| want.contains(&f.info_hash)) {
        let l = links.get(&f.info_hash);
        f.link_count = l.map(|x| x.link_count as f64).unwrap_or(rules::NEVER);
        f.external_links = l.map(|x| x.external_links as f64).unwrap_or(rules::NEVER);
        f.freeable_bytes = l.map(|x| x.freeable_bytes as f64).unwrap_or(rules::NEVER);
        f.data_missing = l.is_some_and(|x| x.data_missing);
        f.shared_blocks = l.and_then(|x| x.shared_blocks);
    }
}

pub type HashMapFacts = std::collections::HashMap<String, LinkFacts>;

/// Phase one: decide, without touching anything.
///
/// Also used verbatim by preview, which is the point -- a preview that ran
/// different code from the pass would be a preview of something else.
pub fn evaluate(w: &Workflow, facts: &[Facts]) -> Result<(Vec<Match>, PassReport), String> {
    evaluate_with(w, facts, None)
}

/// `evaluate`, one torrent at a time, for the preview of an event workflow.
///
/// An event judges the torrent that fired it alone (a catalogue of one), so the
/// catalogue-wide breaker never stops it. A preview that handed the whole batch
/// of downloads or arrivals to `evaluate` would trip that breaker on a rule
/// that takes most of them, and announce nothing for a rule the event will
/// carry out on every torrent. The scheduled pass keeps its breaker: it
/// calls `evaluate`.
pub fn evaluate_each(w: &Workflow, facts: &[Facts]) -> Result<(Vec<Match>, PassReport), String> {
    // An uncompilable rule is refused even when there is nothing to judge.
    evaluate(w, &[])?;
    let mut out = Vec::new();
    let mut total = PassReport {
        workflow_id: w.id.clone(),
        workflow_name: w.name.clone(),
        ..Default::default()
    };
    for f in facts {
        let (matches, r) = evaluate(w, std::slice::from_ref(f))?;
        out.extend(matches);
        total.matched += r.matched;
        total.skipped += r.skipped;
        total.freed_bytes += r.freed_bytes;
        total.capped |= r.capped;
    }
    Ok((out, total))
}

/// How many torrents one read of `tag_since` covers. The reader's lock is held
/// for the whole read: at 5 000 hashes it was held for about 3 s on a
/// library of a million and a half torrents, with hundreds of thousands of
/// them wearing the tags, and everything else waited for the store.
pub const TAG_AGE_SLICE: usize = 500;

/// Give each torrent the age of the tags a `tag_age` condition names.
///
/// Reads `tag_since` only when a condition uses the field, and then only for
/// the torrents that wear one of the named tags (the facts already say which),
/// in slices, the reader's lock let go between two. A torrent not wearing the
/// tag gets no age, so the condition is false for it.
pub fn fill_tag_ages(
    store: &Arc<crate::store::StoreLock>,
    when: &rules::Node,
    facts: &mut [Facts],
    now: i64,
) -> Result<(), String> {
    fill_tag_ages_by(store, when, facts, now, TAG_AGE_SLICE)
}

/// `fill_tag_ages` with the size of a slice given: the answer does not depend
/// on it, only how long each read keeps the store.
pub fn fill_tag_ages_by(
    store: &Arc<crate::store::StoreLock>,
    when: &rules::Node,
    facts: &mut [Facts],
    now: i64,
    slice_len: usize,
) -> Result<(), String> {
    let used = rules::tag_ages_used(when);
    if used.is_empty() {
        return Ok(());
    }
    let wearing: Vec<usize> = (0..facts.len())
        .filter(|&i| facts[i].tags.iter().any(|t| used.contains(t)))
        .collect();
    for slice in wearing.chunks(slice_len.max(1)) {
        let dates = {
            let hashes: Vec<&str> = slice.iter().map(|&i| facts[i].info_hash.as_str()).collect();
            let s = store.read().map_err(|_| "store lock")?;
            s.tag_since_bulk(&hashes).map_err(|e| e.to_string())?
        };
        for &i in slice {
            let Some(m) = dates.get(&facts[i].info_hash) else {
                continue;
            };
            facts[i].tag_ages = used
                .iter()
                .filter_map(|t| m.get(t).map(|&at| (t.clone(), (now - at).max(0) as f64)))
                .collect();
        }
    }
    Ok(())
}

/// How many rows of `rule_since` one transaction writes. A first pass over a
/// million torrents is a million inserts: in batches, the store's writer is
/// free between them (c816fd29) and no single commit is long.
pub const SINCE_BATCH: usize = 5000;

/// One pass's view of the `for` conditions of a workflow.
pub struct TimedPass {
    pub timed: Vec<rules::TimedCond>,
    pub timing: Arc<rules::Timing>,
    /// Rows this pass inserted or deleted (0 when nothing changed).
    pub written: usize,
}

/// Read the record of a workflow's `for` conditions, work out the
/// transitions on `facts`, and -- for a real pass, `persist` -- write them in
/// batches. None when no condition carries a `for`: such a workflow reads and
/// writes nothing more than it ever did.
///
/// Blocking store work: call it from `spawn_blocking`, like the rest of a pass.
pub fn track_since(
    store: &Arc<crate::store::StoreLock>,
    w: &Workflow,
    facts: &[Facts],
    now: i64,
    persist: bool,
) -> Result<Option<TimedPass>, String> {
    let timed = rules::timed_conditions(&w.when).map_err(|e| e.to_string())?;
    // A workflow that stopped carrying any `for` still has rows to clear.
    let (rows, _) = read_since(store, &w.id, SINCE_READ_SLICE)?;
    // A `tag_age` condition needs the pass's clock too, to be asked when it
    // will hold, though it has no row of its own.
    let ages = !rules::tag_age_conditions(&w.when).is_empty();
    if timed.is_empty() && rows.is_empty() && !ages {
        return Ok(None);
    }
    // Time nobody watched is not credited: a pass that comes long after the
    // previous one (the daemon was stopped) moves every date forward by the
    // gap, so what was already earned is kept and the downtime is not added.
    let mut rows = rows;
    let shift = {
        let last = last_pass(store, &w.id);
        downtime_shift(last, now, w.interval_secs.max(rules::MIN_INTERVAL_SECS))
    };
    if shift > 0 {
        for hashes in rows.values_mut() {
            for since in hashes.values_mut() {
                *since += shift;
            }
        }
    }
    let delta = rules::since_delta(&timed, facts, &rows).map_err(|e| e.to_string())?;
    let mut written = 0;
    if persist {
        if shift > 0 {
            let all: Vec<(&str, &str, i64)> = rows
                .iter()
                .flat_map(|(k, hs)| hs.iter().map(move |(h, &s)| (k.as_str(), h.as_str(), s)))
                .collect();
            for chunk in all.chunks(SINCE_BATCH) {
                let s = store.lock().map_err(|_| "store lock")?;
                s.rule_since_redate(&w.id, chunk)
                    .map_err(|e| e.to_string())?;
            }
        }
        // After the dates: a pass cut short in between shifts them again at
        // the next one (time under-credited, never over-credited).
        let s = store.lock().map_err(|_| "store lock")?;
        s.put_setting(&last_pass_key(&w.id), &now.to_string())
            .map_err(|e| e.to_string())?;
        drop(s);
        for chunk in delta.put.chunks(SINCE_BATCH) {
            let put: Vec<(&str, &str)> = chunk
                .iter()
                .map(|&(i, hash)| (timed[i].key.as_str(), hash))
                .collect();
            written += write_since(store, &w.id, &put, &[], now)?;
        }
        for chunk in delta.del.chunks(SINCE_BATCH) {
            let del: Vec<(&str, &str)> = chunk
                .iter()
                .map(|(k, h)| (k.as_str(), h.as_str()))
                .collect();
            written += write_since(store, &w.id, &[], &del, now)?;
        }
    }
    drop(delta);
    if timed.is_empty() && !ages {
        return Ok(None);
    }
    Ok(Some(TimedPass {
        timed,
        timing: Arc::new(rules::Timing::new(now, rows)),
        written,
    }))
}

/// Below this many seconds, a gap between two passes is never downtime.
pub const DOWNTIME_FLOOR_SECS: i64 = 600;

fn last_pass_key(workflow_id: &str) -> String {
    format!("rules_last_pass:{workflow_id}")
}

/// When this workflow last ran a real pass over its `for` conditions; 0 when
/// it never did (or before this was recorded).
fn last_pass(store: &Arc<crate::store::StoreLock>, workflow_id: &str) -> i64 {
    let Ok(s) = store.read() else { return 0 };
    s.setting(&last_pass_key(workflow_id))
        .ok()
        .flatten()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

/// Seconds to move every date of a workflow's record forward, given when the
/// previous pass ran. A gap beyond max(2 x interval, 10 min) means the daemon
/// was not watching: the gap minus one interval is not credited. Nothing for a
/// first pass, a gap in the normal range, or a clock that went back.
pub fn downtime_shift(last: i64, now: i64, interval: i64) -> i64 {
    if last <= 0 {
        return 0;
    }
    let gap = now - last;
    if gap > (2 * interval).max(DOWNTIME_FLOOR_SECS) {
        gap - interval
    } else {
        0
    }
}

/// Rows of the record read under one hold of the reader.
pub const SINCE_READ_SLICE: usize = 20_000;

/// A workflow's record, read in slices of `slice` rows in key order. The
/// reader connection is the one every list and route of the UI reads on: it is
/// let go between two slices, and no hold lasts longer than one slice. Returns
/// the record and the longest time the reader was held. The assembled result is
/// exactly what one query would give.
pub fn read_since(
    store: &Arc<crate::store::StoreLock>,
    workflow_id: &str,
    slice: usize,
) -> Result<(rules::SinceRows, std::time::Duration), String> {
    let mut rows = rules::SinceRows::new();
    let mut longest = std::time::Duration::ZERO;
    let mut after: Option<(String, String)> = None;
    loop {
        let t = std::time::Instant::now();
        let page = {
            let s = store.read().map_err(|_| "store lock")?;
            let page = s
                .rule_since_page(
                    workflow_id,
                    after.as_ref().map(|(k, h)| (k.as_str(), h.as_str())),
                    slice.max(1),
                )
                .map_err(|e| e.to_string())?;
            // Counted with the lock still held: the hold is the query and the
            // rows it handed back.
            longest = longest.max(t.elapsed());
            page
        };
        let full = page.len() >= slice.max(1);
        if let Some((k, h, _)) = page.last() {
            after = Some((k.clone(), h.clone()));
        }
        for (k, h, since) in page {
            rows.entry(k).or_default().insert(h, since);
        }
        if !full {
            return Ok((rows, longest));
        }
    }
}

/// One batch, the writer held for its transaction and no longer.
fn write_since(
    store: &Arc<crate::store::StoreLock>,
    workflow_id: &str,
    put: &[(&str, &str)],
    del: &[(&str, &str)],
    now: i64,
) -> Result<usize, String> {
    let s = store.lock().map_err(|_| "store lock")?;
    s.rule_since_write(workflow_id, put, del, now)
        .map_err(|e| e.to_string())
}

/// One condition of a workflow that has held (or is holding) long enough,
/// for the preview.
#[derive(Debug, serde::Serialize)]
pub struct Held {
    pub field: String,
    pub op: serde_json::Value,
    pub value: String,
    pub for_secs: i64,
    /// Unix seconds the condition has been true since. None: it just became
    /// true, so it counts from this pass ("from now on").
    pub since: Option<i64>,
    /// When the condition will have held long enough.
    pub due: i64,
    /// For a condition on `tag_age`: which tag. Its `since` is the date the
    /// tag was set, and `for_secs` is 0: the wait is in `value`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
}

/// A torrent the condition describes but whose time has not come.
#[derive(Debug, serde::Serialize)]
pub struct Pending {
    pub info_hash: String,
    pub name: String,
    pub engine: String,
    pub total_size: f64,
    pub waiting: Vec<Held>,
    /// When the whole rule will first match, if every `for` keeps holding.
    pub fires_at: Option<i64>,
}

impl TimedPass {
    fn held_of(&self, t: &rules::TimedCond, hash: &str) -> Held {
        Held {
            field: t.cond.field.clone(),
            op: serde_json::to_value(t.cond.op).unwrap_or_default(),
            value: t.cond.value.clone(),
            for_secs: t.secs,
            since: self.timing.recorded(&t.key, hash),
            due: self.timing.due(&t.key, hash, t.secs),
            tag: None,
        }
    }

    /// The `for` conditions this torrent has a date for.
    pub fn held_for(&self, hash: &str) -> Vec<Held> {
        self.timed
            .iter()
            .filter(|t| self.timing.recorded(&t.key, hash).is_some())
            .map(|t| self.held_of(t, hash))
            .collect()
    }
}

/// The three ways of judging a workflow a question about time needs: as the
/// pass judges it (`gated`), as if every delay had run out (`ungated`), and
/// each `for` condition on the torrent as it is now (`raws`).
///
/// ⭐ One construction for the preview of a whole catalogue (`pending`) and the
/// answer about one torrent (`timeline_of`): a date computed twice is a date
/// computed two ways.
pub struct TimedGates<'w> {
    gated: rules::Matcher,
    ungated: rules::Matcher,
    raws: Vec<rules::Matcher>,
    ages: Vec<&'w rules::Cond>,
}

/// A `tag_age` condition "older than" that also carries a `for`.
fn is_aged_hold(c: &rules::Cond) -> bool {
    c.field == "tag_age"
        && matches!(c.op, rules::Op::Gt | rules::Op::Ge)
        && rules::hold_secs(c).ok().flatten().is_some()
}

impl<'w> TimedGates<'w> {
    pub fn new(w: &'w Workflow, tp: &TimedPass) -> Result<Self, String> {
        let gated = rules::compile_workflow_in(w, Some(&tp.timing)).map_err(|e| e.to_string())?;
        let free = Arc::new(tp.timing.ungated());
        let ungated = rules::compile_workflow_in(w, Some(&free)).map_err(|e| e.to_string())?;
        let raws = tp
            .timed
            .iter()
            .map(|t| rules::compile_raw(&t.cond).map_err(|e| e.to_string()))
            .collect::<Result<_, _>>()?;
        Ok(TimedGates {
            gated,
            ungated,
            raws,
            ages: rules::tag_age_conditions(&w.when),
        })
    }

    /// The rule holds on this torrent as of the pass's clock.
    pub fn holds_now(&self, f: &Facts) -> bool {
        (self.gated)(f)
    }

    /// Only time stands between this torrent and the rule.
    pub fn waits_on_time_alone(&self, f: &Facts) -> bool {
        (self.ungated)(f) && !(self.gated)(f)
    }

    /// What this torrent waits for, and when the whole rule will first hold
    /// (if every wait keeps holding). Meant for a torrent that
    /// `waits_on_time_alone`.
    pub fn waiting(&self, tp: &TimedPass, f: &Facts) -> (Vec<Held>, Option<i64>) {
        let origin = tp.timing.origin();
        let mut waiting: Vec<Held> = tp
            .timed
            .iter()
            .zip(&self.raws)
            .filter(|(t, raw)| {
                // A `tag_age` "older than" with a `for` is listed below, with
                // the tag's own date.
                !is_aged_hold(&t.cond) && raw(f) && !tp.timing.held(&t.key, &f.info_hash, t.secs)
            })
            .map(|(t, _)| tp.held_of(t, &f.info_hash))
            .collect();
        // A tag that is not old enough yet is waiting on time too. Only
        // "older than" gets older: "newer than" never becomes true later.
        let mut strict = Vec::new();
        for c in &self.ages {
            let worn = c.tag.as_deref().map(str::trim).unwrap_or_default();
            let Some((tag, age)) = f.tag_ages.iter().find(|(t, _)| t == worn) else {
                continue;
            };
            let Some(want) = rules::parse_duration(&c.value) else {
                continue;
            };
            if !matches!(c.op, rules::Op::Gt | rules::Op::Ge) {
                continue;
            }
            let since = origin - age.round() as i64;
            if let Some(secs) = rules::hold_secs(c).ok().flatten() {
                // The wait is the age and then the `for`: one bar, from the
                // date of the tag to the date the condition has held long enough.
                let due = rules::tag_age_hold_due(c, f, &tp.timing, secs);
                if due <= origin {
                    continue;
                }
                waiting.push(Held {
                    field: c.field.clone(),
                    op: serde_json::to_value(c.op).unwrap_or_default(),
                    value: c.value.clone(),
                    for_secs: due - since,
                    since: Some(since),
                    due,
                    tag: Some(tag.clone()),
                });
                continue;
            }
            if *age >= want {
                continue;
            }
            waiting.push(Held {
                field: c.field.clone(),
                op: serde_json::to_value(c.op).unwrap_or_default(),
                value: c.value.clone(),
                for_secs: 0,
                since: Some(since),
                due: since.saturating_add(want.round() as i64),
                tag: Some(tag.clone()),
            });
            if c.op == rules::Op::Gt {
                strict.push(waiting.len() - 1);
            }
        }
        // The rule is monotone in time unless it says `not`: the first moment
        // it holds is one of the moments a condition comes due.
        // "Older than" holds the second after the date, so that one is asked
        // a second late and reported on the date itself.
        let mut dues: Vec<(i64, i64)> = waiting
            .iter()
            .enumerate()
            .map(|(i, h)| (h.due, i64::from(strict.contains(&i))))
            .collect();
        dues.sort_unstable();
        let fires_at = dues.into_iter().find_map(|(t, late)| {
            tp.timing.set_now(t + late);
            (self.gated)(f).then_some(t)
        });
        tp.timing.set_now(origin);
        (waiting, fires_at)
    }
}

/// The torrents the rule would act on if only time were not in the way: the
/// whole count, and the first `sample` of them with what they wait for.
pub fn pending(
    w: &Workflow,
    facts: &[Facts],
    tp: &TimedPass,
    sample: usize,
) -> Result<(usize, Vec<Pending>), String> {
    let gates = TimedGates::new(w, tp)?;
    let (mut total, mut out) = (0, Vec::new());
    for f in facts {
        if !gates.waits_on_time_alone(f) {
            continue;
        }
        if w.then
            .iter()
            .all(|a| a.is_webhook() || rules::already_satisfied(a, f))
        {
            continue;
        }
        total += 1;
        if out.len() >= sample {
            continue;
        }
        let (waiting, fires_at) = gates.waiting(tp, f);
        out.push(Pending {
            info_hash: f.info_hash.clone(),
            name: f.name.clone(),
            engine: f.engine.clone(),
            total_size: f.total_size,
            waiting,
            fires_at,
        });
    }
    Ok((total, out))
}

/// One condition of a rule as one torrent stands against it.
#[derive(Debug, Clone, serde::Serialize)]
pub struct CondView {
    pub field: String,
    pub op: serde_json::Value,
    pub value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// The field's kind (`duration`, `size`, `bool`...), to format `current`.
    pub kind: &'static str,
    /// True of the torrent now, its delay included: a `for` that has run its
    /// course, a tag old enough.
    pub holds: bool,
    /// It sits under a `not`: the rule needs it false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub negated: bool,
    /// What the field reads on the torrent (null: no such value).
    pub current: serde_json::Value,
    /// The delay: a `for`, or for `tag_age` the age the tag must reach.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub for_secs: Option<i64>,
    /// Present on a counting delay. The date it has been true since, or null
    /// when the last pass has not seen it yet ("from now on"); for `tag_age`
    /// the date the tag was set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<Option<i64>>,
    /// When the delay runs out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due: Option<i64>,
    /// A delay is running on this condition: not a reason for the rule to be
    /// blocked, a reason for it to wait.
    #[serde(skip)]
    pub counting: bool,
}

/// What the delay rules say about one torrent, for one workflow.
#[derive(Debug, serde::Serialize)]
pub struct Timeline {
    pub id: String,
    pub name: String,
    pub then: Vec<Action>,
    /// Every condition holds right now: the next pass acts.
    pub ready: bool,
    /// When the rule will act, if every delay keeps holding. Null when
    /// something other than time is in the way (see `blocked_by`).
    pub fires_at: Option<i64>,
    /// The conditions that stand in the way and that time does not mend: false,
    /// or true under a `not`.
    pub blocked_by: Vec<CondView>,
    pub conditions: Vec<CondView>,
}

/// Does this workflow carry a condition that waits for time: a `for`, or the
/// age of a tag that must reach a duration?
pub fn has_delay(w: &Workflow) -> bool {
    rules::timed_conditions(&w.when).is_ok_and(|t| !t.is_empty())
        || rules::tag_age_conditions(&w.when)
            .iter()
            .any(|c| matches!(c.op, rules::Op::Gt | rules::Op::Ge))
}

/// The distinct leaves of a condition tree, in reading order, each with
/// whether an odd number of `not` stand over it.
fn leaves<'a>(n: &'a rules::Node, negated: bool, out: &mut Vec<(&'a rules::Cond, bool)>) {
    match n {
        rules::Node::All { of } | rules::Node::Any { of } => {
            of.iter().for_each(|c| leaves(c, negated, out))
        }
        rules::Node::Not { of } => leaves(of, !negated, out),
        rules::Node::Cond(c) => {
            let same = |(o, n): &(&rules::Cond, bool)| {
                rules::condition_key(o) == rules::condition_key(c)
                    && o.hold == c.hold
                    && *n == negated
            };
            if !out.iter().any(same) {
                out.push((c, negated));
            }
        }
    }
}

/// A scheduled workflow with a delay, judged against ONE torrent: what it
/// waits for, since when, and when it will act.
///
/// `None` when the rule does not concern the torrent: an event workflow, no
/// delay in it, nothing left to do to this torrent, or no delay running on it
/// (a pause cleanup says nothing about a torrent that is not paused).
/// `rows` is the record of the workflow's `for` conditions for this torrent
/// (read, never written); `now` the clock.
///
/// ⚠️ Whether a delay "is running" comes from the torrent's facts, not from
/// the record: a condition that became true since the last pass has no row yet
/// and counts from now, and a `tag_age` never has one.
pub fn timeline_of(
    w: &Workflow,
    f: &Facts,
    rows: rules::SinceRows,
    now: i64,
) -> Result<Option<Timeline>, String> {
    if w.trigger.is_event() || !has_delay(w) {
        return Ok(None);
    }
    if w.then
        .iter()
        .all(|a| a.is_webhook() || rules::already_satisfied(a, f))
    {
        return Ok(None);
    }
    let timed = rules::timed_conditions(&w.when).map_err(|e| e.to_string())?;
    let tp = TimedPass {
        timed,
        timing: Arc::new(rules::Timing::new(now, rows)),
        written: 0,
    };
    let mut cs = Vec::new();
    leaves(&w.when, false, &mut cs);
    let mut conditions = Vec::with_capacity(cs.len());
    for (c, negated) in cs {
        let on = rules::compile_raw(c).map_err(|e| e.to_string())?(f);
        let tag = c
            .tag
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(String::from);
        let mut v = CondView {
            field: c.field.clone(),
            op: serde_json::to_value(c.op).unwrap_or_default(),
            value: c.value.clone(),
            kind: rules::kind_name(&c.field),
            holds: on,
            negated,
            current: rules::current_value(f, &c.field, tag.as_deref()),
            tag,
            for_secs: None,
            since: None,
            due: None,
            counting: false,
        };
        if is_aged_hold(c) {
            let secs = rules::hold_secs(c).map_err(|e| e.to_string())?.unwrap_or(0);
            let worn = c.tag.as_deref().map(str::trim).unwrap_or_default();
            let age = f.tag_ages.iter().find(|(t, _)| t == worn).map(|(_, a)| *a);
            if let Some(age) = age {
                let since = now - age.round() as i64;
                let due = rules::tag_age_hold_due(c, f, &tp.timing, secs);
                v.for_secs = Some(due - since);
                v.since = Some(Some(since));
                v.due = Some(due);
                v.holds = on && now >= due;
                v.counting = true;
            }
        } else if let Some(secs) = rules::hold_secs(c).map_err(|e| e.to_string())? {
            let key = rules::condition_key(c);
            v.for_secs = Some(secs);
            if on {
                v.since = Some(tp.timing.recorded(&key, &f.info_hash));
                v.due = Some(tp.timing.due(&key, &f.info_hash, secs));
                v.holds = tp.timing.held(&key, &f.info_hash, secs);
                v.counting = true;
            }
        } else if c.field == "tag_age" && matches!(c.op, rules::Op::Gt | rules::Op::Ge) {
            let worn = c.tag.as_deref().map(str::trim).unwrap_or_default();
            let age = f.tag_ages.iter().find(|(t, _)| t == worn).map(|(_, a)| *a);
            if let (Some(age), Some(want)) = (age, rules::parse_duration(&c.value)) {
                let since = now - age.round() as i64;
                v.for_secs = Some(want.round() as i64);
                v.since = Some(Some(since));
                v.due = Some(since.saturating_add(want.round() as i64));
                v.counting = true;
            }
        }
        conditions.push(v);
    }
    if !conditions.iter().any(|v| v.counting) {
        return Ok(None);
    }
    let gates = TimedGates::new(w, &tp)?;
    let ready = gates.holds_now(f);
    let fires_at = if ready {
        Some(now)
    } else if gates.waits_on_time_alone(f) {
        gates.waiting(&tp, f).1
    } else {
        None
    };
    let blocked_by = if fires_at.is_none() {
        conditions
            .iter()
            .filter(|v| {
                if v.negated {
                    v.holds
                } else {
                    !v.holds && !v.counting
                }
            })
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    Ok(Some(Timeline {
        id: w.id.clone(),
        name: w.name.clone(),
        then: w.then.clone(),
        ready,
        fires_at,
        blocked_by,
        conditions,
    }))
}

/// `evaluate`, judging `for` conditions on the pass's record of them.
pub fn evaluate_with(
    w: &Workflow,
    facts: &[Facts],
    timed: Option<&TimedPass>,
) -> Result<(Vec<Match>, PassReport), String> {
    let matcher =
        rules::compile_workflow_in(w, timed.map(|t| &t.timing)).map_err(|e| e.to_string())?;
    let mut report = PassReport {
        workflow_id: w.id.clone(),
        workflow_name: w.name.clone(),
        ..Default::default()
    };
    let mut out = Vec::new();
    let deletes = w.then.iter().any(Action::is_delete);
    let mut would_delete = 0usize;
    // ⚠️ A pass that graduates is NOT bounded here by `MAX_GRADUATIONS_PER_PASS`:
    // whether a graduation is queued or refused is only known when it is tried
    // (`GraduationBudget`, in phase two), and counting matches would let the
    // refused ones fill the places for ever.
    let pass_cap = w.cap.min(rules::MAX_CAP);

    for f in facts {
        if !matcher(f) {
            continue;
        }
        report.matched += 1;

        let mut todo: Vec<Action> = w
            .then
            .iter()
            .filter(|a| !a.is_webhook() && !rules::already_satisfied(a, f))
            .cloned()
            .collect();
        // A webhook is never "already done". On a timer it goes out in the
        // pass where something else changes the torrent -- after which that
        // something converges and the webhook stops. On an event it goes out
        // every time: the event itself happens once.
        if !todo.is_empty() || w.trigger.is_event() {
            todo.extend(w.then.iter().filter(|a| a.is_webhook()).cloned());
        }
        if todo.is_empty() {
            report.skipped += 1;
            continue;
        }
        if todo.iter().any(Action::is_delete) {
            would_delete += 1;
        }
        if out.len() >= pass_cap {
            report.capped = true;
            // A delete rule keeps counting past the cap: the breaker below
            // judges the whole share of the catalogue the rule would take,
            // not the cap's worth of it this pass would carry out.
            if deletes {
                continue;
            }
            break;
        }
        report.freed_bytes += if todo.iter().any(Action::is_delete) {
            f.total_size
        } else {
            0.0
        };
        out.push(Match {
            info_hash: f.info_hash.clone(),
            name: f.name.clone(),
            engine: f.engine.clone(),
            total_size: f.total_size,
            payload: if todo.iter().any(Action::is_webhook) {
                Some(webhook_payload(w, f))
            } else {
                None
            },
            actions: todo,
        });
    }
    // ⭐ A catalogue-wide breaker for the action that cannot be undone: a rule
    // that would delete more than half of a catalogue is a rule that is wrong,
    // and is stopped whole rather than carried out up to its cap.
    if deletes && facts.len() >= rules::BREAKER_MIN_CATALOGUE && would_delete * 2 > facts.len() {
        out.clear();
        report.freed_bytes = 0.0;
        report.breaker = true;
    }
    Ok((out, report))
}

/// A torrent name as it may be written into the line a chat receiver renders.
///
/// Whoever made the torrent chose the name. A zero-width space after `@` stops
/// `@everyone` and `@here`; `<` and `>` become look-alikes, which ends Slack's
/// `<!channel>` and Discord's `<@&role>`; a space in `](` unmakes a markdown
/// link that would hide where it goes. Cut to 200 characters.
fn chat_safe(name: &str) -> String {
    const MAX: usize = 200;
    let mut out: String = name
        .chars()
        .take(MAX)
        .map(|c| match c {
            '<' => '\u{2039}',
            '>' => '\u{203a}',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    out = out.replace('@', "@\u{200b}").replace("](", "] (");
    if name.chars().nth(MAX).is_some() {
        out.push_str("...");
    }
    out
}

/// The document a webhook receives.
///
/// Our fields under `torrent`, plus the same one-line summary under the three
/// names the common receivers read -- `content` (Discord), `text` (Slack,
/// Mattermost), `message` (Gotify) -- so pointing a workflow at one of them
/// works with nothing in between. The name is made safe in that line only;
/// `torrent.name` is the data, as it is.
pub fn webhook_payload(w: &Workflow, f: &Facts) -> serde_json::Value {
    let event = w.trigger.event_name();
    let gib = f.total_size / (1024.0 * 1024.0 * 1024.0);
    let name = chat_safe(&f.name);
    let line = match w.trigger {
        rules::Trigger::Completed => format!("{name} finished downloading ({gib:.2} GiB)"),
        rules::Trigger::Added => format!("{name} added ({gib:.2} GiB)"),
        rules::Trigger::Schedule => format!("{}: {name} ({gib:.2} GiB)", w.name),
    };
    let num = |x: f64| {
        if x.is_finite() {
            serde_json::json!(x)
        } else {
            serde_json::Value::Null
        }
    };
    serde_json::json!({
        "event": event,
        "workflow": w.name,
        "at": crate::store::now_secs(),
        "content": line,
        "text": line,
        "message": line,
        "torrent": {
            "info_hash": f.info_hash,
            "name": f.name,
            "category": f.category,
            "tags": f.tags,
            "engine": f.engine,
            "save_path": f.save_path,
            "state": f.state,
            "tracker": f.tracker_host,
            "size": num(f.total_size),
            "progress": num(f.progress),
            "ratio": num(f.ratio),
            "uploaded": num(f.total_uploaded),
            "downloaded": num(f.total_downloaded),
            "seeding_time": num(f.seeding_time),
        },
    })
}

/// POST one webhook, with two more tries on a failure.
///
/// ⚠️ The URL is never in the error: a Discord webhook URL IS its secret, and
/// errors go to the activity log that the whole UI can read.
///
/// A receiver that has just failed its three tries is not tried for the next
/// `WEBHOOK_REST`: a pass sends one request per torrent, and each would wait
/// for the same dead host.
pub fn send_webhook(url: &str, payload: &serde_json::Value) -> Result<(), String> {
    if webhook_resting(url) {
        return Err("webhook: not sent, the receiver has just failed three tries".into());
    }
    let client = webhook_client(url, &[], typhon_engine::webseed::is_internal_ip)?;
    post_webhook(&client, url, payload)
}

/// How long a receiver is left alone after three failed tries in a row.
const WEBHOOK_REST: std::time::Duration = std::time::Duration::from_secs(60);

/// When each receiver last failed its three tries. In memory only: the URL is
/// a secret.
static WEBHOOKS_FAILED: std::sync::Mutex<
    Option<std::collections::HashMap<String, std::time::Instant>>,
> = std::sync::Mutex::new(None);

fn webhook_resting(url: &str) -> bool {
    WEBHOOKS_FAILED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.get(url))
        .is_some_and(|at| at.elapsed() < WEBHOOK_REST)
}

/// Whether this action would fail now without being tried: its webhook
/// receiver, or the tracker list it needs, has just failed.
pub(crate) fn must_wait(a: &Action) -> bool {
    match a {
        Action::Webhook { url } => webhook_resting(url),
        Action::AddTrackers { list_url, .. } => {
            let list = list_url.trim();
            !list.is_empty() && crate::trackerlists::resting(list)
        }
        _ => false,
    }
}

/// The rest of this receiver is over.
#[cfg(test)]
pub(crate) fn wake_webhook(url: &str) {
    if let Some(failed) = WEBHOOKS_FAILED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
    {
        failed.remove(url);
    }
}

pub(crate) fn rest_webhook(url: &str) {
    let mut failed = WEBHOOKS_FAILED.lock().unwrap_or_else(|e| e.into_inner());
    let failed = failed.get_or_insert_with(std::collections::HashMap::new);
    failed.retain(|_, at| at.elapsed() < WEBHOOK_REST);
    failed.insert(url.to_string(), std::time::Instant::now());
}

/// The client a webhook is posted with: the daemon's own way out, refused
/// rather than sent direct when the kill switch has none, and a target listed
/// in `[daemon] bypass` (a Gotify on the LAN) goes direct. The reason names no
/// URL, for the same reason as above.
///
/// The URL is the operator's and may name an internal host; a receiver out on
/// the internet may not redirect the request on to an internal address, as for
/// a tracker list. `hosts` and `is_internal` are the seam a test uses to give
/// a name a local address.
fn webhook_client(
    url: &str,
    hosts: &[(&str, std::net::IpAddr)],
    is_internal: fn(std::net::IpAddr) -> bool,
) -> Result<reqwest::blocking::Client, String> {
    let guard = std::sync::Arc::new(typhon_engine::webseed::StartGuard::for_url(url));
    let route = typhon_engine::egress::route_for(&typhon_engine::egress::route(), url);
    typhon_engine::egress::blocking_client_resolving(&route, hosts, guard, is_internal)
        .map_err(|e| format!("webhook: {e}"))
}

fn post_webhook(
    client: &reqwest::blocking::Client,
    url: &str,
    payload: &serde_json::Value,
) -> Result<(), String> {
    let mut last = String::new();
    for (attempt, wait) in [0u64, 2, 5].into_iter().enumerate() {
        if wait > 0 {
            std::thread::sleep(std::time::Duration::from_secs(wait));
        }
        match client
            .post(url)
            .timeout(std::time::Duration::from_secs(10))
            .json(payload)
            .send()
        {
            Ok(r) if r.status().is_success() => return Ok(()),
            // A 4xx will not get better by asking again: the URL or the body
            // is wrong. Only a 5xx or no answer is retried.
            Ok(r) if r.status().is_client_error() => {
                return Err(format!("webhook: HTTP {}", r.status().as_u16()));
            }
            Ok(r) => {
                last = format!(
                    "webhook: HTTP {} after {} tries",
                    r.status().as_u16(),
                    attempt + 1
                )
            }
            Err(e) => {
                last = format!(
                    "webhook: {} after {} tries",
                    if e.is_timeout() {
                        "timed out"
                    } else if e.is_connect() {
                        "could not connect"
                    } else {
                        "request failed"
                    },
                    attempt + 1
                )
            }
        }
    }
    rest_webhook(url);
    Err(last)
}

/// Is this workflow due to run?
///
/// Its own interval, measured from its own last run -- not from when the daemon
/// started, or every restart would fire every workflow at once.
pub fn is_due(w: &crate::store::StoredWorkflow, now: i64) -> bool {
    if !w.enabled {
        return false;
    }
    let interval = w.interval_secs.max(rules::MIN_INTERVAL_SECS);
    now - w.last_run >= interval
}

/// Refuse a deletion the scan no longer justifies.
///
/// ⭐ The cache is an hour old by design, and for tagging that is fine. For
/// `delete` it is not: between the scan and the action a cross-seed, an import
/// or a hand-made link can claim a name, and the whole point of
/// `external_links == 0` is that nobody else wants these bytes.
///
/// So the nlink values are read again, now, against the `owned` count the scan
/// established. Only an INCREASE refuses: a name that appeared since the scan
/// means someone took an interest, and the answer has to be no. A name that
/// disappeared leaves the stale count conservative, which is the harmless
/// direction.
///
/// ⚠️ Deliberately not a re-evaluation of the whole rule. The condition may
/// have stopped holding for a dozen reasons between the pass and the action;
/// this guards the one whose cost is irreversible.
///
/// ⭐ When the scan found no file at all, the files have to be PROVEN deleted
/// (`proven_deleted`): a disk that is not mounted leaves an empty folder that
/// looks the same.
pub fn link_guard(host: &EngineHost, m: &Match, cached: &LinkFacts) -> Result<(), String> {
    let (t, files, base) = guard_files(host, m)?;
    linkindex::guard(&files, &base, cached)?;
    if cached.data_missing {
        proven_deleted(&t, &files)?;
    }
    Ok(())
}

/// Are these files, which the scan could not read, gone from the very
/// filesystem they were on? Anything else is a doubt, and refuses: a file that
/// is back, one that cannot be looked at, a folder that belongs to another
/// filesystem than the one recorded when the data was last known good, a FUSE
/// pool (one of its disks may be out), no filesystem recorded.
///
/// The same reading as the engine's own "files gone or disk offline", except
/// that with nothing recorded the engine goes by the folders, and a removal
/// does not. Where the system names no filesystem (Windows) an unmounted
/// disk's save path is gone, which `linkindex::guard` has refused already.
fn proven_deleted(
    t: &typhon_engine::torrent::meta::TorrentState,
    files: &[std::path::PathBuf],
) -> Result<(), String> {
    use std::io::ErrorKind;
    use typhon_engine::torrent::volume;
    for f in files {
        match std::fs::symlink_metadata(f) {
            Ok(_) => return Err("refused: files the scan did not find are there now".into()),
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Err(_) => return Err("refused: the files cannot be looked at".into()),
        }
    }
    let Some(first) = files.first() else {
        return Ok(());
    };
    if volume::is_pooled(first) {
        return Err("refused: the files are on a pool, one of whose disks may be missing".into());
    }
    match (t.data_vol.load(Ordering::Relaxed), volume::volume_id(first)) {
        (_, None) => Ok(()),
        (0, _) => Err(
            "refused: the disk the files were on was never recorded, so it may not be mounted"
                .into(),
        ),
        (was, Some(now)) if was != now => {
            Err("refused: the disk the files were on is not mounted here".into())
        }
        _ => Ok(()),
    }
}

/// The guard of a deletion decided on `shared_blocks`: the files are measured
/// again, now, and anything but "no file shares blocks" refuses -- a clone made
/// since the scan, or a filesystem that cannot say.
pub fn shared_blocks_guard(host: &EngineHost, m: &Match) -> Result<(), String> {
    let (_, files, _) = guard_files(host, m)?;
    linkindex::guard_shared_blocks(&files)
}

/// The torrent, its files on disk, and its save path, for the guards.
// A one-off shape; naming it would add an alias that nothing else uses.
#[allow(clippy::type_complexity)]
fn guard_files(
    host: &EngineHost,
    m: &Match,
) -> Result<
    (
        Arc<typhon_engine::torrent::meta::TorrentState>,
        Vec<std::path::PathBuf>,
        std::path::PathBuf,
    ),
    String,
> {
    let Some(engine) = host.engines().iter().find(|e| e.id == m.engine) else {
        return Err(format!("engine {} is not running here", m.engine));
    };
    let Some(t) = engine
        .manager
        .all()
        .into_iter()
        .find(|t| typhon_engine::torrent::hex_encode(&t.info_hash) == m.info_hash)
    else {
        return Err("torrent is no longer in the engine".into());
    };
    let save_path = engine_save_path(&t);
    if save_path.is_empty() {
        return Err("no save path to check the links against".into());
    }
    // Not the zero-length files: the engine never creates one, and "cannot be
    // read" would refuse every complete torrent that has one, for good.
    let base = std::path::Path::new(&save_path);
    let files: Vec<_> = (0..t.meta.files.len())
        .filter(|&i| t.meta.files[i].length > 0)
        .map(|i| t.meta.disk_path(base, i))
        .collect();
    let base = base.to_path_buf();
    Ok((t, files, base))
}

/// Record what happened, including what did not.
pub fn log(store: &Store, w: &Workflow, m: &Match, action: &str, outcome: &str, detail: &str) {
    let _ = store.log_workflow_activity(&ActivityEntry {
        at: crate::store::now_secs(),
        workflow_id: w.id.clone(),
        workflow_name: w.name.clone(),
        info_hash: m.info_hash.clone(),
        torrent_name: m.name.clone(),
        action: action.to_string(),
        outcome: outcome.to_string(),
        detail: detail.to_string(),
    });
}

/// What a pass of a workflow that graduates may still try and still queue.
///
/// ⭐ Phase two, not the decision: a refusal (hardlinks without the box,
/// `space`, a folder outside the roots, files another torrent reads) is only
/// found by trying. Only a graduation that was queued (or that this torrent
/// already had queued) takes one of `MAX_GRADUATIONS_PER_PASS` places; a
/// refused one takes none and the pass goes on. Every try, refused or not,
/// counts against `MAX_GRADUATION_ATTEMPTS_PER_PASS`, which bounds what a pass
/// full of refusals costs.
#[derive(Debug, Default)]
pub struct GraduationBudget {
    queued: std::cell::Cell<usize>,
    attempts: std::cell::Cell<usize>,
}

impl GraduationBudget {
    /// Tried once more; `queued` is whether the graduation is now (or already
    /// was) in the queue.
    pub fn record(&self, queued: bool) {
        self.attempts.set(self.attempts.get() + 1);
        if queued {
            self.queued.set(self.queued.get() + 1);
        }
    }

    /// No place or no try left: the pass takes no further torrent.
    pub fn exhausted(&self) -> bool {
        self.queued.get() >= rules::MAX_GRADUATIONS_PER_PASS
            || self.attempts.get() >= rules::MAX_GRADUATION_ATTEMPTS_PER_PASS
    }

    #[cfg(test)]
    pub fn queued(&self) -> usize {
        self.queued.get()
    }

    #[cfg(test)]
    pub fn attempts(&self) -> usize {
        self.attempts.get()
    }
}

/// Phase two: carry out one torrent's actions.
///
/// Takes the store lock per action rather than for the pass: a workflow
/// touching five hundred torrents must not hold the database while it does.
// Every argument is a distinct input the caller already holds; a parameter struct would only move the list.
#[allow(clippy::too_many_arguments)]
// A one-off shape; naming it would add an alias that nothing else uses.
#[allow(clippy::type_complexity)]
pub fn apply(
    host: &EngineHost,
    store: &Arc<crate::store::StoreLock>,
    w: &Workflow,
    m: &Match,
    pause_hook: &dyn Fn(&str, &str, bool),
    delete_hook: &dyn Fn(&str, &str, bool) -> Result<(), String>,
    // Queue a data move (engine, hash, folder, allow breaking hardlinks).
    move_hook: &dyn Fn(&str, &str, &str, bool) -> Result<(), String>,
    // Queue a graduation (engine, hash, target category, target engine or
    // empty, allow breaking hardlinks): the job the graduate route queues,
    // after its checks.
    graduate_hook: &dyn Fn(&str, &str, &str, &str, bool) -> Result<(), String>,
    // May this engine's torrent wear this label (engine, category)? Refuses a
    // category of the other mode: only a graduation moves the data there.
    category_hook: &dyn Fn(&str, &str) -> Result<(), String>,
    // Add announce URLs (engine, hash, urls); answers whether anything changed.
    trackers_hook: &dyn Fn(&str, &str, &[String]) -> Result<bool, String>,
    // The scan's answer for this torrent, when the rule depended on it.
    // `Some` is what arms the guard on the delete path below.
    link_facts: Option<&LinkFacts>,
) -> Result<(), String> {
    for action in &m.actions {
        match action {
            Action::Pause | Action::Resume => {
                let paused = matches!(action, Action::Pause);
                {
                    let store = store.lock().map_err(|_| "store lock")?;
                    store
                        .set_paused(&m.info_hash, &m.engine, paused)
                        .map_err(|e| e.to_string())?;
                }
                // Through the same path a human click takes, so a workflow
                // cannot pause more or less thoroughly than a person does.
                pause_hook(&m.engine, &m.info_hash, paused);
            }
            Action::AddTags { tags } | Action::RemoveTags { tags } => {
                let adding = matches!(action, Action::AddTags { .. });
                let store = store.lock().map_err(|_| "store lock")?;
                // One row by primary key. This read the whole session -- a
                // million rows, ~2.9 s under the writer -- for one torrent's
                // tags, once per torrent: a 500-torrent pass held the store
                // for twenty-odd minutes.
                //
                // Torrent-wide: a tag identifies the content, so all copies
                // get it. Each keeps what else it wears.
                store
                    .edit_tags_each(&m.info_hash, |current| {
                        for t in tags {
                            current.retain(|x| x != t);
                            if adding {
                                current.push(t.clone());
                            }
                        }
                    })
                    .map_err(|e| e.to_string())?;
            }
            Action::SetCategory { to } => {
                // Only the label here, and nothing moves the bytes: no caller
                // submits a job for it (the `graduate` and `set_location`
                // actions are the ones that do). So a label that claims the
                // other engine's mode is refused for this torrent, before it
                // is written -- it would say hoard over data on the race disk.
                category_hook(&m.engine, to)?;
                let store = store.lock().map_err(|_| "store lock")?;
                // Per COPY, unlike the tag write above: a tag identifies the
                // content, a category decides where THIS copy lives and what
                // the drain may do with it. `Match` carries its engine.
                store
                    .set_category_in(&m.info_hash, &m.engine, to)
                    .map_err(|e| e.to_string())?;
            }
            Action::Delete { with_files } => {
                if !host.engines().iter().any(|e| e.id == m.engine) {
                    return Err(format!("engine {} is not running here", m.engine));
                }
                if crate::store::hex20(&m.info_hash).is_none() {
                    return Err("bad info hash".into());
                }
                // A rule that decided on link facts has to decide again, now:
                // the numbers it used may be up to an hour old.
                // No store lock: the guard reads the engine and the disk only.
                if let Some(cached) = link_facts {
                    link_guard(host, m, cached)?;
                }
                // A rule that reads `shared_blocks` is only as good as that
                // fact: measure it again, and refuse on anything but a proven
                // "no". Only for the workflows that use it.
                if rules::uses_field(&w.when, "shared_blocks") {
                    shared_blocks_guard(host, m)?;
                }
                // Through the hook, which is the route a human click takes:
                // calling `manager.remove_torrent` and dropping the row here
                // skipped the lifetime-byte carry-over, so a workflow that
                // deleted torrents quietly erased everything they had ever
                // uploaded from the all-time totals.
                delete_hook(&m.engine, &m.info_hash, *with_files)?;
            }
            Action::Webhook { url } => {
                let payload = m.payload.clone().unwrap_or(serde_json::Value::Null);
                send_webhook(url, &payload)?;
            }
            Action::SetLocation {
                to,
                allow_breaking_hardlinks,
            } => {
                move_hook(
                    &m.engine,
                    &m.info_hash,
                    to.trim(),
                    *allow_breaking_hardlinks,
                )?;
            }
            Action::Graduate {
                to,
                engine,
                allow_breaking_hardlinks,
            } => {
                graduate_hook(
                    &m.engine,
                    &m.info_hash,
                    to.trim(),
                    engine.trim(),
                    *allow_breaking_hardlinks,
                )?;
            }
            Action::AddTrackers { urls, list_url } => {
                // Checked again here, on the engine's own copy of the flag,
                // whatever the pass decided: this is the one action whose
                // mistake cannot be taken back.
                let private = host
                    .engines()
                    .iter()
                    .find(|e| e.id == m.engine)
                    .and_then(|e| e.manager.get(&crate::store::hex20(&m.info_hash)?))
                    .map(|t| t.meta.private)
                    .unwrap_or(true);
                if private {
                    return Err("private torrent: trackers are never added to one".into());
                }
                let mut all = urls.clone();
                if !list_url.trim().is_empty() {
                    all.extend(crate::trackerlists::get(list_url.trim())?);
                }
                trackers_hook(&m.engine, &m.info_hash, &all)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {

    /// The scan is parallel for one reason -- 43 ms of disk wait per file --
    /// and it is only allowed to be if it answers exactly what one thread
    /// would. Real files, a real hardlink, and the two runs compared whole.
    #[test]
    fn a_threaded_scan_answers_what_one_thread_answers() {
        let root = std::env::temp_dir().join(format!("hyd-scanpar-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        // Uneven on purpose: one torrent of 60 files against many of 1 is the
        // shape that exposes a scan which slices the plan instead of pulling
        // from it. The names are also what `owned` is counted from.
        let mut plan: Vec<(String, Vec<std::path::PathBuf>)> = Vec::new();
        for t in 0..40 {
            let n = if t == 7 { 60 } else { 1 };
            let mut paths = Vec::new();
            for f in 0..n {
                let path = root.join(format!("t{t}-f{f}.bin"));
                std::fs::write(&path, b"x").unwrap();
                paths.push(path);
            }
            plan.push((format!("{t:040x}"), paths));
        }
        // One file held twice by the catalogue (a cross-seed) and one held by
        // an outsider: the two cases whose arithmetic differs.
        let shared = root.join("t0-f0.bin");
        plan.push(("cross".repeat(8), vec![shared.clone()]));
        let outside = root.join("outside.hardlink");
        std::fs::hard_link(&shared, &outside).unwrap();

        let one = run_scan_with(plan.clone(), 1);
        let many = run_scan_with(plan, 16);

        assert_eq!(one.len(), many.len(), "same torrents answered");
        for (hash, facts) in &one {
            assert_eq!(
                format!("{:?}", facts),
                format!(
                    "{:?}",
                    many.get(hash).expect("torrent missing from threaded scan")
                ),
                "torrent {hash} answered differently"
            );
        }
        // And the answer is the right one, not merely a consistent one.
        let crossed = one.get(&"cross".repeat(8)).unwrap();
        assert_eq!(
            crossed.external_links, 1,
            "one name is ours twice over, the third is the outsider link"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// A plan smaller than the thread count must not spawn threads with
    /// nothing to do, and an empty plan must not spawn any.
    #[test]
    fn the_thread_count_never_exceeds_the_work() {
        assert!(run_scan_with(Vec::new(), 64).is_empty());
        let root = std::env::temp_dir().join(format!("hyd-scansmall-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let f = root.join("only.bin");
        std::fs::write(&f, b"x").unwrap();
        let out = run_scan_with(vec![("a".repeat(40), vec![f])], 64);
        assert_eq!(out.len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A file the scan cannot stat is counted, not skipped in silence: it is
    /// the difference between "nobody else holds this" and "I could not look".
    #[test]
    fn a_missing_file_is_still_a_torrent_in_the_answer() {
        let out = run_scan_with(
            vec![(
                "b".repeat(40),
                vec![std::path::PathBuf::from(
                    "/nonexistent/hydranos/scan/file.bin",
                )],
            )],
            4,
        );
        assert_eq!(out.len(), 1, "the torrent is answered even with no file");
    }
    use super::*;
    use crate::rules::{Cond, Node, Op};

    /// The measurement and the arithmetic in one call, as the scanner and a
    /// pass chain them.
    fn run_scan_with(plan: Vec<(String, Vec<std::path::PathBuf>)>, threads: usize) -> HashMapFacts {
        linkindex::compute(&stat_plan_with(plan, threads, false))
    }

    fn cat(hash: &str, session: &str, save_path: &str, paths: &[&str]) -> CatalogueEntry {
        CatalogueEntry::fixed(
            hash,
            session,
            save_path,
            paths.iter().map(std::path::PathBuf::from).collect(),
        )
    }

    /// Stored rows as `StoreLock::for_each_link_row` hands them over, matched and
    /// counted the way the scanner and a pass do it.
    fn from_rows(
        catalogue: &[CatalogueEntry],
        rows: &[(&str, &str, &str, i64, Vec<u8>)],
    ) -> StoredLinks {
        let mut m = RowMatcher::new(catalogue);
        for (h, s, p, at, blob) in rows {
            m.offer(h, s, p, *at, blob);
        }
        links_from_measured(catalogue, m.finish())
    }

    fn fid(index: u64, links: u64) -> Option<crate::platform::FileId> {
        Some(crate::platform::FileId {
            volume: 1,
            index,
            links,
            size: 10,
            sharing: Default::default(),
        })
    }

    /// ⭐ No FIEMAP, and no file opened, unless the caller says a workflow
    /// reads `shared_blocks`: every file stays `Unmeasured`, as before.
    #[test]
    fn reflink_nothing_is_measured_for_blocks_unless_asked() {
        let dir = std::env::temp_dir().join(format!("hyd-noblocks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let files: Vec<_> = (0..4)
            .map(|i| {
                let p = dir.join(format!("f{i}"));
                std::fs::write(&p, b"data").unwrap();
                p
            })
            .collect();
        let plan = || vec![("t".to_string(), files.clone())];
        let sharing = |blocks| {
            stat_plan_with(plan(), 2, blocks)[0]
                .1
                .iter()
                .map(|(_, st)| st.unwrap().sharing)
                .collect::<Vec<_>>()
        };
        use crate::platform::BlockSharing::Unmeasured;
        assert!(
            sharing(false).iter().all(|s| *s == Unmeasured),
            "no workflow reads the field: plain stat"
        );
        assert!(
            sharing(true).iter().all(|s| *s != Unmeasured),
            "asked: every file was looked at"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Only a row that describes the files the torrent has NOW is used.
    #[test]
    fn a_stale_or_absent_measurement_leaves_the_torrent_unmeasured() {
        let catalogue = vec![
            cat("fresh", "hoard", "/d", &["/d/a"]),
            cat("moved", "hoard", "/new", &["/new/b"]),
            cat("regrown", "hoard", "/d", &["/d/c1", "/d/c2"]),
            cat("never", "hoard", "/d", &["/d/n"]),
            cat("fresh", "race", "/r", &["/r/a"]),
        ];
        let rows = vec![
            ("fresh", "hoard", "/d", 1, linkindex::pack(&[fid(1, 1)])),
            ("moved", "hoard", "/old", 1, linkindex::pack(&[fid(2, 1)])),
            ("regrown", "hoard", "/d", 1, linkindex::pack(&[fid(3, 1)])),
            ("absent", "hoard", "/d", 1, linkindex::pack(&[fid(4, 1)])),
        ];
        let got = from_rows(&catalogue, &rows);
        assert_eq!(got.origin, vec![0], "and it says where it came from");
        let hashes: Vec<&str> = got.entries.iter().map(|(h, _)| h.as_str()).collect();
        assert_eq!(
            hashes,
            vec!["fresh"],
            "moved, regrown, never and the race copy have no valid row"
        );
        assert_eq!(
            got.entries[0].1,
            vec![(linkindex::path_key(std::path::Path::new("/d/a")), fid(1, 1))]
        );
    }

    /// Rows come out of the store in no particular order; the answer must not
    /// depend on it. The copy listed last in the catalogue is the one the
    /// summary keeps, every time.
    #[test]
    fn the_store_order_of_the_rows_changes_nothing() {
        let catalogue = vec![
            cat("x", "hoard", "/d", &["/d/x"]),
            cat("y", "hoard", "/d", &["/d/y"]),
            cat("x", "race", "/r", &["/r/x"]),
        ];
        let rows = vec![
            ("x", "race", "/r", 30, linkindex::pack(&[fid(1, 1)])),
            ("y", "hoard", "/d", 20, linkindex::pack(&[fid(2, 1)])),
            ("x", "hoard", "/d", 10, linkindex::pack(&[fid(1, 1)])),
        ];
        let mut reversed = rows.clone();
        reversed.reverse();
        let a = from_rows(&catalogue, &rows);
        let b = from_rows(&catalogue, &reversed);
        assert_eq!(a.origin, vec![0, 1, 2], "catalogue order");
        assert_eq!(a.origin, b.origin);
        assert_eq!(a.measured_at, vec![10, 20, 30]);
        assert_eq!(a.links, b.links);
    }

    /// A copy whose torrent left the engine after the catalogue was taken
    /// is not counted: no names, no answer.
    #[test]
    fn a_torrent_gone_since_the_catalogue_drops_out() {
        let mut gone = cat("gone", "hoard", "/d", &["/d/g"]);
        gone.source = CatalogueFiles::Torrent(std::sync::Weak::new());
        let catalogue = vec![cat("kept", "hoard", "/d", &["/d/k"]), gone];
        let rows = vec![
            ("kept", "hoard", "/d", 1, linkindex::pack(&[fid(1, 1)])),
            ("gone", "hoard", "/d", 1, linkindex::pack(&[fid(2, 1)])),
        ];
        let got = from_rows(&catalogue, &rows);
        assert_eq!(got.origin, vec![0]);
        assert!(!got.links.contains_key("gone"));
        assert!(catalogue[1].paths().is_none());
    }

    /// ⭐ The reason candidates are measured again: the library hardlinked one
    /// of them after the index saw it. The pass must drop it, and must not
    /// pick up a torrent that was never re-measured in its place.
    #[test]
    fn a_candidate_the_fresh_measurement_contradicts_drops_out() {
        let lf = |ext: u64| LinkFacts {
            external_links: ext,
            link_count: ext + 1,
            freeable_bytes: 0,
            data_missing: false,
            shared_blocks: None,
        };
        let mut facts = facts(3);
        let h: Vec<String> = facts.iter().map(|f| f.info_hash.clone()).collect();
        let mut indexed = HashMapFacts::new();
        indexed.insert(h[0].clone(), lf(0));
        indexed.insert(h[1].clone(), lf(0));
        indexed.insert(h[2].clone(), lf(1));
        let want_all: std::collections::HashSet<String> = h.iter().cloned().collect();
        patch_link_facts(&mut facts, &indexed, &want_all);

        let mut w = wf(
            vec![Action::AddTags {
                tags: vec!["noHL".into()],
            }],
            500,
        );
        w.when = Node::Cond(Cond {
            field: "external_links".into(),
            op: Op::Eq,
            value: "0".into(),
            hold: None,
            tag: None,
        });
        let (first, _) = evaluate(&w, &facts).unwrap();
        assert_eq!(first.len(), 2);

        // Fresh: torrent 0 gained an outside name; torrent 2 LOST its outside
        // name but was not a candidate, so it must not be let in.
        let want: std::collections::HashSet<String> =
            first.iter().map(|m| m.info_hash.clone()).collect();
        let mut fresh = HashMapFacts::new();
        fresh.insert(h[0].clone(), lf(1));
        fresh.insert(h[1].clone(), lf(0));
        fresh.insert(h[2].clone(), lf(0));
        patch_link_facts(&mut facts, &fresh, &want);
        let (second, _) = evaluate(&w, &facts).unwrap();
        let got: Vec<&str> = second.iter().map(|m| m.info_hash.as_str()).collect();
        assert_eq!(got, vec![h[1].as_str()]);
    }

    /// The whole road a fact now travels: stat, pack into the store's BLOB,
    /// unpack, count. Real files and a real outside hardlink, so a mistake in
    /// the encoding cannot hide behind a mock.
    #[test]
    fn facts_read_back_from_the_store_are_the_facts_the_scan_measured() {
        let root = std::env::temp_dir().join(format!("hyd-linkstore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let ours = root.join("ours.bin");
        let lib = root.join("lib.bin");
        let cross = root.join("cross.bin");
        for p in [&ours, &lib] {
            std::fs::write(p, b"x").unwrap();
        }
        std::fs::hard_link(&ours, &cross).unwrap(); // a cross-seed of ours
        let outside = root.join("library-copy.mkv");
        std::fs::hard_link(&lib, &outside).unwrap(); // the media library

        let s = |p: &std::path::Path| p.to_str().unwrap().to_string();
        let catalogue = vec![
            cat("ours", "hoard", &s(&root), &[&s(&ours)]),
            cat("cross", "hoard", &s(&root), &[&s(&cross)]),
            cat("lib", "hoard", &s(&root), &[&s(&lib)]),
            cat("gone", "hoard", &s(&root), &[&s(&root.join("gone.bin"))]),
        ];
        let plan = catalogue
            .iter()
            .map(|c| (c.info_hash.clone(), c.paths().unwrap()))
            .collect();
        let measured = stat_plan_with(plan, 4, false);
        let direct = linkindex::compute(&measured);

        let mut rows = Vec::new();
        for (c, (_, files)) in catalogue.iter().zip(&measured) {
            let stats: Vec<_> = files.iter().map(|(_, st)| *st).collect();
            rows.push((
                c.info_hash.as_str(),
                &*c.session,
                &*c.save_path,
                1,
                linkindex::pack(&stats),
            ));
        }
        let stored = from_rows(&catalogue, &rows).links;

        assert_eq!(
            direct.len(),
            stored.len(),
            "every measured torrent comes back"
        );
        for (h, f) in &direct {
            assert_eq!(stored.get(h), Some(f), "{h} read back differently");
        }
        assert_eq!(
            stored["ours"].external_links, 0,
            "a cross-seed of ours is not an outsider"
        );
        assert_eq!(stored["lib"].external_links, 1, "the library holds a name");
        assert!(stored["gone"].data_missing);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn facts(n: usize) -> Vec<Facts> {
        (0..n)
            .map(|i| Facts {
                info_hash: format!("{i:040x}"),
                name: format!("t{i}"),
                category: "in-progress".into(),
                engine: "hoard".into(),
                progress: 100.0,
                total_size: 1_000_000_000.0,
                seeding_time: 3.0 * 86400.0,
                ..Default::default()
            })
            .collect()
    }

    fn wf(then: Vec<Action>, cap: usize) -> Workflow {
        Workflow {
            id: "w1".into(),
            name: "test".into(),
            enabled: true,
            position: 0,
            trigger: rules::Trigger::Schedule,
            interval_secs: rules::DEFAULT_INTERVAL_SECS,
            when: Node::Cond(Cond {
                field: "progress".into(),
                op: Op::Ge,
                value: "100".into(),
                hold: None,
                tag: None,
            }),
            then,
            cap,
        }
    }

    /// ⭐ A rule that deletes on `tracker_error_class eq dead` must not match a
    /// torrent that is dead on one tracker and was never announced to on the
    /// other, whatever the last message says: through the real decision
    /// (`evaluate`), with a torrent that IS dead everywhere beside it so the
    /// test is not vacuous.
    #[test]
    fn dead_on_one_tracker_and_never_announced_on_the_other_is_not_matched_as_dead() {
        use typhon_engine::torrent::meta::{
            class_code, tracker_error_class, tracker_key, TrackerSlot,
        };
        const A: &str = "https://tracker-a/announce";
        const B: &str = "https://tracker-b/announce";
        let dead = |url: &str| TrackerSlot {
            key: tracker_key(url),
            last_class: class_code("dead"),
            ..Default::default()
        };
        // (name, the book): what the announcer left for each torrent.
        let books = [
            ("one-dead-one-unknown", vec![dead(A)]),
            ("dead-everywhere", vec![dead(A), dead(B)]),
            (
                "one-dead-one-ok",
                vec![
                    dead(A),
                    TrackerSlot {
                        key: tracker_key(B),
                        last_ok: 5,
                        ..Default::default()
                    },
                ],
            ),
        ];
        let facts: Vec<Facts> = books
            .iter()
            .enumerate()
            .map(|(i, (name, book))| Facts {
                info_hash: format!("{i:040x}"),
                name: (*name).into(),
                engine: "hoard".into(),
                // What the one-message fact says about all three: the last
                // tracker to answer said "unregistered".
                tracker_error: true,
                tracker_error_msg: "tracker: Torrent not registered with this tracker".into(),
                // Added a month ago, as a library torrent is.
                tracker_error_class: tracker_error_class(&[A, B], book, 1_000, 2_600_000).into(),
                ..Default::default()
            })
            .collect();
        let mut w = wf(
            vec![Action::AddTags {
                tags: vec!["gone".into()],
            }],
            500,
        );
        w.when = Node::Cond(Cond {
            field: "tracker_error_class".into(),
            op: Op::Eq,
            value: "dead".into(),
            hold: None,
            tag: None,
        });
        let (matches, report) = evaluate(&w, &facts).unwrap();
        let names: Vec<&str> = matches.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["dead-everywhere"], "matched: {names:?}");
        assert_eq!(report.matched, 1);
    }

    #[test]
    fn a_pass_reports_what_it_would_do() {
        let w = wf(vec![Action::SetCategory { to: "done".into() }], 500);
        let (matches, report) = evaluate(&w, &facts(3)).unwrap();
        assert_eq!(report.matched, 3);
        assert_eq!(matches.len(), 3);
        assert_eq!(report.skipped, 0);
        assert_eq!(report.workflow_id, "w1");
        assert_eq!(report.workflow_name, "test");
    }

    /// The convergence rule: a torrent already in the target category is
    /// matched but not acted on, so the second pass changes nothing.
    #[test]
    fn a_workflow_converges_instead_of_reapplying_itself() {
        let w = wf(
            vec![Action::SetCategory {
                to: "in-progress".into(),
            }],
            500,
        );
        let (matches, report) = evaluate(&w, &facts(3)).unwrap();
        assert_eq!(report.matched, 3, "they all match the condition");
        assert_eq!(report.skipped, 3, "and are all already where they belong");
        assert!(matches.is_empty(), "so nothing is left to do");
    }

    /// ⭐ On a timer, the webhook rides on the action that changes the
    /// torrent: sent in the pass that tags it, never again once it is tagged.
    #[test]
    fn a_scheduled_webhook_goes_out_once_with_the_change_that_converges() {
        let hook = Action::Webhook {
            url: "https://hooks.example/x".into(),
        };
        let w = wf(
            vec![
                Action::AddTags {
                    tags: vec!["told".into()],
                },
                hook.clone(),
            ],
            500,
        );
        let mut f = facts(1);
        let (m, _) = evaluate(&w, &f).unwrap();
        assert_eq!(
            m[0].actions,
            vec![
                Action::AddTags {
                    tags: vec!["told".into()]
                },
                hook
            ]
        );
        let p = m[0].payload.as_ref().expect("a payload for a webhook");
        assert_eq!(p["torrent"]["name"], "t0");
        assert_eq!(p["event"], "matched");
        assert!(
            p["content"].as_str().unwrap().contains("t0"),
            "Discord reads `content`"
        );

        f[0].tags.push("told".into());
        let (m, r) = evaluate(&w, &f).unwrap();
        assert!(m.is_empty(), "tagged: nothing left, the webhook included");
        assert_eq!(r.skipped, 1);
    }

    /// On a completion the webhook goes out even when the other actions
    /// have nothing to change: the event itself happens once.
    #[test]
    fn a_completion_webhook_goes_out_even_if_nothing_else_changes() {
        let hook = Action::Webhook {
            url: "https://hooks.example/x".into(),
        };
        let mut w = wf(
            vec![
                Action::SetCategory {
                    to: "in-progress".into(),
                },
                hook.clone(),
            ],
            500,
        );
        w.trigger = rules::Trigger::Completed;
        let (m, _) = evaluate(&w, &facts(1)).unwrap();
        assert_eq!(
            m[0].actions,
            vec![hook],
            "already in the category, still told"
        );
        assert_eq!(m[0].payload.as_ref().unwrap()["event"], "completed");
        // And no payload is built where no webhook asks for one.
        let plain = wf(vec![Action::SetCategory { to: "done".into() }], 500);
        assert!(evaluate(&plain, &facts(1)).unwrap().0[0].payload.is_none());
    }

    /// The cap is what stops a mistyped rule touching the whole catalogue in
    /// one pass, and it has to be visible in the report or nobody learns why
    /// only some torrents moved.
    #[test]
    fn the_cap_bounds_a_pass_and_says_so() {
        let w = wf(vec![Action::SetCategory { to: "done".into() }], 2);
        let (matches, report) = evaluate(&w, &facts(10)).unwrap();
        assert_eq!(matches.len(), 2);
        assert!(report.capped);
    }

    /// The decision does not bound a graduation by the number of places: a
    /// refusal is only known when it is tried, in phase two (see
    /// `GraduationBudget`, and the tests of `rulesapi`). The cap of the
    /// workflow is the one it always had, for graduate as for the rest.
    #[test]
    fn a_pass_that_graduates_keeps_the_cap_of_its_workflow() {
        let grad = Action::Graduate {
            to: "films".into(),
            engine: String::new(),
            allow_breaking_hardlinks: false,
        };
        let w = wf(vec![grad.clone()], 500);
        let (matches, report) = evaluate(&w, &facts(100)).unwrap();
        assert_eq!(matches.len(), 100, "nothing is dropped before it is tried");
        assert!(!report.capped);

        let w = wf(vec![grad], 3);
        let (matches, report) = evaluate(&w, &facts(100)).unwrap();
        assert_eq!(matches.len(), 3);
        assert!(report.capped);
    }

    /// The places and the tries are counted by what the graduation did.
    #[test]
    fn the_budget_counts_queued_places_and_all_tries() {
        let b = GraduationBudget::default();
        for _ in 0..50 {
            b.record(false);
        }
        assert!(!b.exhausted(), "refusals take no place");
        assert_eq!((b.queued(), b.attempts()), (0, 50));
        for _ in 0..rules::MAX_GRADUATIONS_PER_PASS {
            assert!(!b.exhausted());
            b.record(true);
        }
        assert!(b.exhausted());
        let b = GraduationBudget::default();
        for _ in 0..rules::MAX_GRADUATION_ATTEMPTS_PER_PASS {
            assert!(!b.exhausted());
            b.record(false);
        }
        assert!(b.exhausted());
    }

    /// ⭐ A delete pass that would take more than half of the catalogue is
    /// stopped whole; any other action, or a delete of a small share, is not.
    #[test]
    fn a_delete_of_most_of_the_catalogue_is_stopped_by_the_breaker() {
        let w = wf(vec![Action::Delete { with_files: true }], 500);
        let (matches, report) = evaluate(&w, &facts(40)).unwrap();
        assert!(matches.is_empty(), "nothing may be applied");
        assert!(report.breaker);
        assert_eq!(report.freed_bytes, 0.0);

        let tag = wf(vec![Action::SetCategory { to: "done".into() }], 500);
        let (matches, report) = evaluate(&tag, &facts(40)).unwrap();
        assert_eq!(matches.len(), 40);
        assert!(!report.breaker);

        // A delete of a small share of the catalogue goes through.
        let mut most_unfinished = facts(40);
        for f in most_unfinished.iter_mut().skip(10) {
            f.progress = 50.0;
        }
        let small = wf(vec![Action::Delete { with_files: true }], 500);
        let (matches, report) = evaluate(&small, &most_unfinished).unwrap();
        assert_eq!(matches.len(), 10);
        assert!(!report.breaker);
    }

    /// ⭐ The breaker counts every torrent the rule would delete, not only the
    /// ones under the cap: a rule matching the whole catalogue with a cap far
    /// below it would otherwise go through, a cap's worth per pass, until the
    /// catalogue is gone.
    #[test]
    fn the_breaker_sees_past_the_cap() {
        let w = wf(vec![Action::Delete { with_files: true }], 10);
        let (matches, report) = evaluate(&w, &facts(40)).unwrap();
        assert!(matches.is_empty(), "nothing may be applied");
        assert!(report.breaker);
        assert_eq!(report.freed_bytes, 0.0);
    }

    /// A stored workflow whose cap was set past the ceiling is held to it.
    #[test]
    fn a_pass_never_exceeds_the_cap_ceiling() {
        let w = wf(
            vec![Action::SetCategory { to: "done".into() }],
            1_000_000_000,
        );
        let (matches, report) = evaluate(&w, &facts(rules::MAX_CAP + 10)).unwrap();
        assert_eq!(matches.len(), rules::MAX_CAP);
        assert!(report.capped);
    }

    /// Free-space accounting: the report carries the bytes a delete would
    /// release, so a caller can stop once it has freed enough instead of
    /// deleting everything that matched.
    #[test]
    fn a_delete_pass_reports_the_bytes_it_would_free() {
        let w = wf(vec![Action::Delete { with_files: true }], 500);
        let (_, report) = evaluate(&w, &facts(3)).unwrap();
        assert_eq!(report.freed_bytes, 3_000_000_000.0);
    }

    /// A disabled workflow never runs, and an enabled one waits out its own
    /// interval rather than firing on every tick of the scheduler.
    #[test]
    fn only_enabled_workflows_past_their_interval_are_due() {
        let mut w = crate::store::StoredWorkflow {
            enabled: false,
            interval_secs: 900,
            last_run: 0,
            ..Default::default()
        };
        assert!(!is_due(&w, 10_000));
        w.enabled = true;
        assert!(is_due(&w, 10_000));
        w.last_run = 9_500;
        assert!(!is_due(&w, 10_000), "only 500s of a 900s interval");
        // A one-second interval is clamped to the floor, so a workflow cannot
        // become a load generator by typo.
        w.interval_secs = 1;
        w.last_run = 9_990;
        assert!(!is_due(&w, 10_000));
    }

    #[test]
    fn a_workflow_that_does_not_compile_reports_why_instead_of_running() {
        let mut w = wf(vec![Action::Pause], 500);
        w.when = Node::Cond(Cond {
            field: "nonesuch".into(),
            op: Op::Eq,
            value: "x".into(),
            hold: None,
            tag: None,
        });
        assert!(evaluate(&w, &facts(1)).unwrap_err().contains("nonesuch"));
    }

    // ---------------------------------------------------------------- the delete path
    //
    // `link_guard` and the `Delete` arm of `apply`, through the real engine
    // host: a torrent held by a real engine, real files in a temporary folder,
    // real hardlinks, and the delete route the API uses as the hook.

    use crate::api::testing::{state_from, TestState};

    /// A bencoded torrent: one file named `name` (`files` empty, `single_len`
    /// bytes), or a folder `name` holding `files`.
    fn guard_torrent(name: &str, single_len: usize, files: &[(&str, usize)]) -> Vec<u8> {
        let total = if files.is_empty() {
            single_len
        } else {
            files.iter().map(|f| f.1).sum()
        };
        let pieces = vec![0xEFu8; total.div_ceil(16384) * 20];
        let mut v = b"d4:infod".to_vec();
        if files.is_empty() {
            v.extend_from_slice(format!("6:lengthi{single_len}e").as_bytes());
        } else {
            v.extend_from_slice(b"5:filesl");
            for (path, len) in files {
                v.extend_from_slice(
                    format!("d6:lengthi{len}e4:pathl{}:{path}ee", path.len()).as_bytes(),
                );
            }
            v.push(b'e');
        }
        v.extend_from_slice(
            format!(
                "4:name{}:{name}12:piece lengthi16384e6:pieces{}:",
                name.len(),
                pieces.len()
            )
            .as_bytes(),
        );
        v.extend_from_slice(&pieces);
        v.extend_from_slice(b"ee");
        v
    }

    fn guard_state(tag: &str) -> TestState {
        let s = state_from(tag, "");
        std::fs::create_dir_all(s.dir.join("data")).unwrap();
        s
    }

    /// Adds the torrent to `engine` (paused: nothing downloads, nothing
    /// verifies) and returns its hash.
    fn guard_add(s: &TestState, engine: &str, bytes: &[u8]) -> String {
        crate::api::add_torrent_bytes(
            &s.state,
            bytes,
            "",
            s.dir.join("data").to_str().unwrap(),
            "",
            true,
            true,
            engine,
        )
        .unwrap_or_else(|e| panic!("add: {e}"))
        .0
    }

    /// Writes `len` bytes at `path`, parents included.
    fn put_file(path: &std::path::Path, len: usize) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![7u8; len]).unwrap();
    }

    fn guard_match(hash: &str, engine: &str) -> Match {
        Match {
            info_hash: hash.into(),
            name: "t".into(),
            engine: engine.into(),
            total_size: 0.0,
            actions: vec![Action::Delete { with_files: true }],
            payload: None,
        }
    }

    /// What the scan would have said for a torrent whose files each have
    /// `links` names, `external` of them held by someone else.
    fn measured(links: u64, external: u64) -> LinkFacts {
        LinkFacts {
            external_links: external,
            freeable_bytes: 0,
            link_count: links,
            data_missing: false,
            shared_blocks: None,
        }
    }

    fn in_engine(s: &TestState, engine: &str, hash: &str) -> bool {
        s.state
            .engines
            .get(engine)
            .and_then(|e| e.manager.get(&crate::store::hex20(hash).unwrap()))
            .is_some()
    }

    /// `apply` on one `Delete` match, with the API's own delete route as the
    /// hook (the one a workflow pass uses) and a count of how often it ran.
    fn run_delete(
        s: &TestState,
        m: &Match,
        facts: Option<&LinkFacts>,
        calls: &std::cell::Cell<usize>,
    ) -> Result<(), String> {
        let hook = |engine: &str, hash: &str, with_files: bool| {
            calls.set(calls.get() + 1);
            crate::api::remove_one_torrent(
                &s.state,
                hash,
                &[engine.to_string()],
                engine,
                with_files,
            )
            .map(|_| ())
        };
        apply(
            &s.state.engines,
            &s.state.store,
            &wf(vec![], 1),
            m,
            &|_, _, _| {},
            &hook,
            &|_, _, _, _| Ok(()),
            &|_, _, _, _, _| Ok(()),
            &|_, _| Ok(()),
            &|_, _, _| Ok(false),
            facts,
        )
    }

    /// Nothing changed since the scan: the guard lets the delete through.
    /// This is the witness the refusals below are measured against.
    #[tokio::test]
    async fn the_guard_allows_a_torrent_whose_links_have_not_changed() {
        let s = guard_state("guard-ok");
        let h = guard_add(&s, "hoard", &guard_torrent("one.bin", 16384, &[]));
        put_file(&s.dir.join("data/one.bin"), 16384);
        let host = &s.state.engines;
        assert_eq!(
            link_guard(host, &guard_match(&h, "hoard"), &measured(1, 0)),
            Ok(())
        );
        // A name held outside the catalogue at the scan, still just the one.
        std::fs::hard_link(s.dir.join("data/one.bin"), s.dir.join("outsider")).unwrap();
        assert_eq!(
            link_guard(host, &guard_match(&h, "hoard"), &measured(2, 1)),
            Ok(()),
            "a link that was already there is not a new one"
        );
    }

    /// A name that appeared since the scan refuses, by the numbers it gives.
    #[tokio::test]
    async fn the_guard_refuses_a_link_that_appeared_since_the_scan() {
        let s = guard_state("guard-new-link");
        let h = guard_add(&s, "hoard", &guard_torrent("one.bin", 16384, &[]));
        put_file(&s.dir.join("data/one.bin"), 16384);
        let host = &s.state.engines;
        let m = guard_match(&h, "hoard");
        assert_eq!(link_guard(host, &m, &measured(1, 0)), Ok(()));
        std::fs::hard_link(s.dir.join("data/one.bin"), s.dir.join("cross-seed")).unwrap();
        assert_eq!(
            link_guard(host, &m, &measured(1, 0)),
            Err("refused: 1 external link(s) now, 0 when the catalogue was scanned".into())
        );
        // A second new name on top of a known one refuses as well.
        std::fs::hard_link(s.dir.join("data/one.bin"), s.dir.join("another")).unwrap();
        assert_eq!(
            link_guard(host, &m, &measured(2, 1)),
            Err("refused: 2 external link(s) now, 1 when the catalogue was scanned".into())
        );
    }

    /// The guard reads the torrent it was asked about, not another one of the
    /// engine: a new link on B must neither refuse A nor be forgiven for B.
    #[tokio::test]
    async fn the_guard_looks_at_the_files_of_the_torrent_it_is_asked_about() {
        let s = guard_state("guard-which");
        let a = guard_add(&s, "hoard", &guard_torrent("a.bin", 16384, &[]));
        let b = guard_add(&s, "hoard", &guard_torrent("bb.bin", 16384, &[]));
        assert_ne!(a, b);
        put_file(&s.dir.join("data/a.bin"), 16384);
        put_file(&s.dir.join("data/bb.bin"), 16384);
        let host = &s.state.engines;
        let (ma, mb) = (guard_match(&a, "hoard"), guard_match(&b, "hoard"));
        assert_eq!(link_guard(host, &ma, &measured(1, 0)), Ok(()));
        assert_eq!(link_guard(host, &mb, &measured(1, 0)), Ok(()));

        // A new name on B only.
        std::fs::hard_link(s.dir.join("data/bb.bin"), s.dir.join("x-b")).unwrap();
        assert_eq!(
            link_guard(host, &ma, &measured(1, 0)),
            Ok(()),
            "A's files did not change"
        );
        assert!(link_guard(host, &mb, &measured(1, 0))
            .unwrap_err()
            .contains("1 external link(s) now"));

        // And the other way round: A gets one, B is cleaned.
        std::fs::remove_file(s.dir.join("x-b")).unwrap();
        std::fs::hard_link(s.dir.join("data/a.bin"), s.dir.join("x-a")).unwrap();
        assert!(link_guard(host, &ma, &measured(1, 0)).is_err());
        assert_eq!(link_guard(host, &mb, &measured(1, 0)), Ok(()));
    }

    /// One shared file among several is enough, wherever it sits in the
    /// folder: the files are the torrent's own, under `save_path/<name>/`.
    #[tokio::test]
    async fn the_guard_refuses_when_any_one_file_of_a_folder_torrent_gained_a_link() {
        let s = guard_state("guard-multi");
        let h = guard_add(
            &s,
            "hoard",
            &guard_torrent("pack", 0, &[("a.mkv", 16384), ("b.nfo", 100)]),
        );
        put_file(&s.dir.join("data/pack/a.mkv"), 16384);
        put_file(&s.dir.join("data/pack/b.nfo"), 100);
        let host = &s.state.engines;
        let m = guard_match(&h, "hoard");
        assert_eq!(link_guard(host, &m, &measured(1, 0)), Ok(()));
        std::fs::hard_link(s.dir.join("data/pack/b.nfo"), s.dir.join("nfo-copy")).unwrap();
        assert!(link_guard(host, &m, &measured(1, 0)).is_err());
    }

    /// The three ways to have no torrent to check each refuse, with their
    /// own words: engine not here, hash not held, hash held by ANOTHER engine.
    #[tokio::test]
    async fn the_guard_refuses_when_the_engine_or_the_torrent_is_not_there() {
        let s = guard_state("guard-absent");
        let h = guard_add(&s, "hoard", &guard_torrent("one.bin", 16384, &[]));
        put_file(&s.dir.join("data/one.bin"), 16384);
        let host = &s.state.engines;
        assert_eq!(
            link_guard(host, &guard_match(&h, "hoard"), &measured(1, 0)),
            Ok(()),
            "witness: it is checkable where it lives"
        );
        assert_eq!(
            link_guard(host, &guard_match(&h, "ghost"), &measured(1, 0)),
            Err("engine ghost is not running here".into())
        );
        assert_eq!(
            link_guard(
                host,
                &guard_match(&"ab".repeat(20), "hoard"),
                &measured(1, 0)
            ),
            Err("torrent is no longer in the engine".into())
        );
        assert_eq!(
            link_guard(host, &guard_match(&h, "race"), &measured(1, 0)),
            Err("torrent is no longer in the engine".into()),
            "the race engine does not hold it"
        );
    }

    /// No save path: nothing to measure against, so no delete.
    #[tokio::test]
    async fn the_guard_refuses_a_torrent_with_no_save_path() {
        let s = guard_state("guard-nosave");
        let h = guard_add(&s, "hoard", &guard_torrent("one.bin", 16384, &[]));
        put_file(&s.dir.join("data/one.bin"), 16384);
        let host = &s.state.engines;
        let m = guard_match(&h, "hoard");
        assert_eq!(link_guard(host, &m, &measured(1, 0)), Ok(()));
        let t = host
            .get("hoard")
            .unwrap()
            .manager
            .get(&crate::store::hex20(&h).unwrap())
            .unwrap();
        *t.save_path.write() = std::path::PathBuf::new();
        assert_eq!(
            link_guard(host, &m, &measured(1, 0)),
            Err("no save path to check the links against".into())
        );
    }

    /// Files that cannot be read now, when they could be at the scan, refuse.
    #[tokio::test]
    async fn the_guard_refuses_when_the_files_can_no_longer_be_read() {
        let s = guard_state("guard-unreadable");
        let h = guard_add(&s, "hoard", &guard_torrent("one.bin", 16384, &[]));
        put_file(&s.dir.join("data/one.bin"), 16384);
        let host = &s.state.engines;
        let m = guard_match(&h, "hoard");
        assert_eq!(link_guard(host, &m, &measured(1, 0)), Ok(()));
        std::fs::remove_file(s.dir.join("data/one.bin")).unwrap();
        assert_eq!(
            link_guard(host, &m, &measured(1, 0)),
            Err("refused: the files are no longer readable".into())
        );
    }

    /// A doubt about the numbers refuses too: a scan that recorded no link
    /// count, or one higher than the file has now, cannot vouch for anyone.
    #[tokio::test]
    async fn the_guard_refuses_when_the_scanned_numbers_cannot_vouch() {
        let s = guard_state("guard-doubt");
        let h = guard_add(&s, "hoard", &guard_torrent("one.bin", 16384, &[]));
        put_file(&s.dir.join("data/one.bin"), 16384);
        let host = &s.state.engines;
        let m = guard_match(&h, "hoard");
        assert_eq!(link_guard(host, &m, &measured(1, 0)), Ok(()), "witness");
        assert_eq!(
            link_guard(host, &m, &LinkFacts::default()),
            Err("refused: 1 external link(s) now, 0 when the catalogue was scanned".into()),
            "no measurement at all"
        );
        assert!(
            link_guard(host, &m, &measured(3, 0)).is_err(),
            "the scan saw three names, the file has one"
        );
    }

    /// A file that cannot be stat'd among others that can: the doubt is on
    /// that file, which may be held by a name nobody looked at.
    #[tokio::test]
    async fn the_guard_refuses_when_one_file_among_several_cannot_be_read() {
        let s = guard_state("guard-partial");
        let h = guard_add(
            &s,
            "hoard",
            &guard_torrent("pack", 0, &[("a.mkv", 16384), ("b.nfo", 100)]),
        );
        put_file(&s.dir.join("data/pack/a.mkv"), 16384);
        // b.nfo never written: not readable.
        assert!(link_guard(&s.state.engines, &guard_match(&h, "hoard"), &measured(1, 0)).is_err());
    }

    /// A zero-length file is never created by the engine: its absence says
    /// nothing, and a complete torrent that has one can still be deleted.
    #[tokio::test]
    async fn the_guard_does_not_ask_for_a_zero_length_file() {
        let s = guard_state("guard-empty");
        let h = guard_add(
            &s,
            "hoard",
            &guard_torrent("pack", 0, &[("a.mkv", 16384), ("empty.txt", 0)]),
        );
        put_file(&s.dir.join("data/pack/a.mkv"), 16384);
        assert_eq!(
            link_guard(&s.state.engines, &guard_match(&h, "hoard"), &measured(1, 0)),
            Ok(())
        );
    }

    /// A torrent whose one file is not there, under a folder that is: its hash
    /// after its recorded filesystem was set by `recorded` from the folder's.
    #[cfg(unix)]
    fn absent_file(tag: &str, recorded: impl Fn(u64) -> u64) -> (TestState, String) {
        let s = guard_state(tag);
        let h = guard_add(&s, "hoard", &guard_torrent("one.bin", 16384, &[]));
        let here = typhon_engine::torrent::volume::volume_id(&s.dir.join("data")).unwrap();
        let t = s
            .state
            .engines
            .get("hoard")
            .unwrap()
            .manager
            .get(&crate::store::hex20(&h).unwrap())
            .unwrap();
        t.data_vol.store(recorded(here), Relaxed);
        (s, h)
    }

    /// What the scan says of a torrent with no readable file.
    fn nothing_read() -> LinkFacts {
        LinkFacts {
            data_missing: true,
            ..Default::default()
        }
    }

    /// The folder is there and empty, but it is not the filesystem the files
    /// were on: a disk that is not mounted, not files that were deleted.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_guard_refuses_files_absent_from_a_mount_point_with_no_disk() {
        let (s, h) = absent_file("guard-unmounted", |here| here.wrapping_add(1));
        let m = guard_match(&h, "hoard");
        assert!(link_guard(&s.state.engines, &m, &nothing_read()).is_err());
        let calls = std::cell::Cell::new(0);
        assert!(run_delete(&s, &m, Some(&nothing_read()), &calls).is_err());
        assert_eq!(calls.get(), 0, "the delete was never asked for");
        assert!(in_engine(&s, "hoard", &h));
    }

    /// No filesystem was ever recorded: deleted or not mounted, nobody knows.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_guard_refuses_absent_files_whose_filesystem_is_not_known() {
        let (s, h) = absent_file("guard-unknown-vol", |_| 0);
        let m = guard_match(&h, "hoard");
        assert!(link_guard(&s.state.engines, &m, &nothing_read()).is_err());
    }

    /// A seed that never had a peer has no recorded filesystem: the link scan
    /// that finds its files records it, and a later deletion is recognised.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_link_scan_records_the_filesystem_of_the_files_it_finds() {
        let s = guard_state("guard-scan-vol");
        let h = guard_add(&s, "hoard", &guard_torrent("one.bin", 16384, &[]));
        let t = s
            .state
            .engines
            .get("hoard")
            .unwrap()
            .manager
            .get(&crate::store::hex20(&h).unwrap())
            .unwrap();
        let file = s.dir.join("data/one.bin");
        put_file(&file, 16384);
        t.data_vol.store(0, Relaxed);
        assert_eq!(
            crate::linkscan::walk_once(&s.state.engines, &s.state.store),
            1
        );
        assert_ne!(t.data_vol.load(Relaxed), 0, "recorded by the scan");
        std::fs::remove_file(&file).unwrap();
        let m = guard_match(&h, "hoard");
        assert_eq!(link_guard(&s.state.engines, &m, &nothing_read()), Ok(()));
    }

    /// Absent from the very filesystem they were on: deleted, and a rule on
    /// `data_missing` takes the torrent.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_guard_allows_files_deleted_from_the_disk_they_were_on() {
        let (s, h) = absent_file("guard-deleted", |here| here);
        let m = guard_match(&h, "hoard");
        let calls = std::cell::Cell::new(0);
        assert_eq!(
            run_delete(&s, &m, Some(&nothing_read()), &calls),
            Ok(()),
            "the disk is there and the files are not"
        );
        assert_eq!(calls.get(), 1);
        assert!(!in_engine(&s, "hoard", &h));
    }

    /// The delete runs through the API's own route: the torrent leaves its
    /// engine and its files leave the disk.
    #[tokio::test]
    async fn a_delete_on_the_engine_that_holds_the_torrent_removes_it_and_its_files() {
        let s = guard_state("apply-delete");
        let h = guard_add(&s, "hoard", &guard_torrent("one.bin", 16384, &[]));
        put_file(&s.dir.join("data/one.bin"), 16384);
        assert!(in_engine(&s, "hoard", &h));
        let calls = std::cell::Cell::new(0);
        assert_eq!(
            run_delete(&s, &guard_match(&h, "hoard"), None, &calls),
            Ok(())
        );
        assert_eq!(calls.get(), 1);
        assert!(!in_engine(&s, "hoard", &h), "the torrent is gone");
        assert!(!s.dir.join("data/one.bin").exists(), "and so are its bytes");
    }

    /// `with_files: false` removes the torrent and leaves the bytes.
    #[tokio::test]
    async fn a_delete_without_files_keeps_the_bytes() {
        let s = guard_state("apply-keep");
        let h = guard_add(&s, "hoard", &guard_torrent("one.bin", 16384, &[]));
        put_file(&s.dir.join("data/one.bin"), 16384);
        let mut m = guard_match(&h, "hoard");
        m.actions = vec![Action::Delete { with_files: false }];
        let calls = std::cell::Cell::new(0);
        assert_eq!(run_delete(&s, &m, None, &calls), Ok(()));
        assert!(!in_engine(&s, "hoard", &h));
        assert!(s.dir.join("data/one.bin").exists());
    }

    /// An engine this node does not run (stopped, or never here): refused
    /// BEFORE the hook, whether or not the rule armed the guard, and the
    /// torrent of the engine that does exist is untouched. The host has two
    /// engines, so a test of "any engine at all" would pass for the wrong
    /// reason.
    #[tokio::test]
    async fn a_delete_on_an_engine_that_is_not_running_here_is_refused_before_the_hook() {
        let s = guard_state("apply-ghost");
        let h = guard_add(&s, "hoard", &guard_torrent("one.bin", 16384, &[]));
        put_file(&s.dir.join("data/one.bin"), 16384);
        assert!(s.state.engines.engines().len() >= 2);
        let calls = std::cell::Cell::new(0);
        for facts in [None, Some(measured(1, 0))] {
            assert_eq!(
                run_delete(&s, &guard_match(&h, "ghost"), facts.as_ref(), &calls),
                Err("engine ghost is not running here".into())
            );
        }
        assert_eq!(calls.get(), 0, "the hook never ran");
        assert!(in_engine(&s, "hoard", &h));
        assert!(s.dir.join("data/one.bin").exists());
    }

    /// With several engines, the one named by the match is the one passed on
    /// to the hook, whichever of them it is.
    #[tokio::test]
    async fn a_delete_hands_the_hook_the_engine_the_match_names() {
        let s = guard_state("apply-which-engine");
        let seen = std::cell::RefCell::new(Vec::new());
        let hash = "cd".repeat(20);
        for engine in ["race", "hoard"] {
            let m = guard_match(&hash, engine);
            let hook = |e: &str, h: &str, files: bool| {
                seen.borrow_mut()
                    .push((e.to_string(), h.to_string(), files));
                Ok(())
            };
            apply(
                &s.state.engines,
                &s.state.store,
                &wf(vec![], 1),
                &m,
                &|_, _, _| {},
                &hook,
                &|_, _, _, _| Ok(()),
                &|_, _, _, _, _| Ok(()),
                &|_, _| Ok(()),
                &|_, _, _| Ok(false),
                None,
            )
            .unwrap();
        }
        assert_eq!(
            *seen.borrow(),
            vec![
                ("race".to_string(), hash.clone(), true),
                ("hoard".to_string(), hash, true)
            ]
        );
    }

    /// A hash that is not 40 hex digits never reaches the hook.
    #[tokio::test]
    async fn a_delete_with_a_malformed_hash_is_refused_before_the_hook() {
        let s = guard_state("apply-badhash");
        let calls = std::cell::Cell::new(0);
        assert_eq!(
            run_delete(&s, &guard_match("not-a-hash", "hoard"), None, &calls),
            Err("bad info hash".into())
        );
        assert_eq!(calls.get(), 0);
    }

    // `facts_of`, on torrents built the way the engine builds them. A rule
    // that deletes reads these values, so each is checked against a number
    // that nothing else in the test equals.

    use std::sync::atomic::Ordering::Relaxed;
    use typhon_engine::torrent::meta::{
        class_code, tracker_key, TorrentState, TorrentStatus, TrackerSlot,
    };

    /// A torrent as the engine holds it, not seeding, with no piece held:
    /// 16 KiB pieces, `added` / `completed` as fastresume would give them.
    fn held(bytes: &[u8], completed: Option<i64>) -> Arc<TorrentState> {
        let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(bytes).unwrap();
        Arc::new(TorrentState::new_with_times(
            meta,
            "/data".into(),
            false,
            None,
            completed,
            true,
        ))
    }

    fn store_row() -> crate::store::WorkflowFacts {
        crate::store::WorkflowFacts {
            category: "movies".into(),
            save_path: "/saved".into(),
            added_time: 400_000.0,
            tags: vec!["keep".into(), "x".into()],
            paused: false,
            ..Default::default()
        }
    }

    const NOW: f64 = 1_000_000.0;

    fn facts_now(t: &Arc<TorrentState>, s: crate::store::WorkflowFacts) -> Facts {
        facts_of(t, "ab".repeat(20), s, "hoard", None, 123.0, NOW, true)
    }

    #[test]
    fn a_tracker_error_is_read_from_the_last_message_and_a_torrent_error_from_the_status() {
        let t = held(&guard_torrent("a.bin", 40000, &[]), None);
        let quiet = facts_now(&t, store_row());
        assert!(!quiet.tracker_error, "no message, no error");
        assert_eq!(quiet.tracker_error_msg, "");
        assert!(!quiet.torrent_error);

        *t.last_announce_error.lock().unwrap() = "unregistered torrent".into();
        let loud = facts_now(&t, store_row());
        assert!(loud.tracker_error);
        assert_eq!(loud.tracker_error_msg, "unregistered torrent");
        assert!(
            !loud.torrent_error,
            "a tracker's complaint is not the torrent's"
        );

        for (status, error) in [
            (TorrentStatus::Stopped, false),
            (TorrentStatus::Checking, false),
            (TorrentStatus::Downloading, false),
            (TorrentStatus::Seeding, false),
            (TorrentStatus::Error, true),
        ] {
            t.status.store(status as u8, Relaxed);
            assert_eq!(
                facts_now(&t, store_row()).torrent_error,
                error,
                "{status:?}"
            );
        }
    }

    /// The class comes from what each listed tracker last said, the host from
    /// the first one, and the list only when the workflow asked for it.
    #[test]
    fn the_trackers_the_host_and_the_class_come_from_the_live_list() {
        let t = held(&guard_torrent("a.bin", 40000, &[]), None);
        let none = facts_now(&t, store_row());
        assert!(none.trackers.is_empty());
        assert_eq!(none.tracker_host, "");
        assert_eq!(
            none.tracker_error_class, "",
            "nothing listed, nothing in error"
        );

        const A: &str = "https://tk-a.example:443/announce";
        const B: &str = "udp://tk-b.example:1/announce";
        const C: &str = "http://tk-c.example/announce";
        *t.live_trackers.write() = vec![vec![A.into(), B.into()], vec![C.into()]];
        let f = facts_now(&t, store_row());
        assert_eq!(f.trackers, [A, B, C], "every tier, in order");
        assert_eq!(f.tracker_host, "tk-a.example");
        assert_eq!(f.tracker_error_class, "", "no tracker has answered");

        let unwanted = facts_of(
            &t,
            "ab".repeat(20),
            store_row(),
            "hoard",
            None,
            0.0,
            NOW,
            false,
        );
        assert!(
            unwanted.trackers.is_empty(),
            "not gathered unless asked for"
        );
        assert_eq!(
            unwanted.tracker_host, "tk-a.example",
            "the host is always read"
        );

        let dead = |url: &str| TrackerSlot {
            key: tracker_key(url),
            last_class: class_code("dead"),
            ..Default::default()
        };
        *t.announce_book.lock().unwrap() = vec![dead(A), dead(B), dead(C)];
        assert_eq!(facts_now(&t, store_row()).tracker_error_class, "dead");
        t.announce_book.lock().unwrap().pop();
        assert_eq!(
            facts_now(&t, store_row()).tracker_error_class,
            "",
            "one tracker unheard of: alive until proven otherwise"
        );
    }

    #[test]
    fn progress_is_the_share_of_bytes_held_whatever_this_client_downloaded() {
        // 40000 bytes in 16384-byte pieces: 16384 + 16384 + 7232.
        let t = held(&guard_torrent("a.bin", 40000, &[]), None);
        let progress = |t: &Arc<TorrentState>| facts_now(t, store_row()).progress;
        let near = |got: f64, want: f64| assert!((got - want).abs() < 1e-9, "{got} != {want}");

        near(progress(&t), 0.0);
        {
            let mut p = t.picker.get().unwrap().lock().unwrap();
            p.set_have(2);
        }
        near(progress(&t), 7232.0 / 40000.0 * 100.0);
        t.picker.get().unwrap().lock().unwrap().set_have(0);
        near(progress(&t), (7232.0 + 16384.0) / 40000.0 * 100.0);
        // Nothing was downloaded by this client: the counters do not enter.
        assert_eq!(facts_now(&t, store_row()).total_downloaded, 0.0);

        t.status.store(TorrentStatus::Seeding as u8, Relaxed);
        near(progress(&t), 100.0);
    }

    /// A torrent of no bytes has no share to be done: 0, not NaN (which no
    /// rule on progress would ever match, nor its negation).
    #[test]
    fn a_torrent_of_no_bytes_reads_zero_progress() {
        let t = held(&guard_torrent("empty.bin", 0, &[]), None);
        assert_eq!(t.meta.total_size, 0);
        let f = facts_now(&t, store_row());
        assert_eq!(f.progress, 0.0);
        assert_eq!(f.total_size, 0.0);
    }

    #[test]
    fn the_ages_count_from_the_stored_dates_and_never_happened_is_never() {
        let t = held(&guard_torrent("a.bin", 40000, &[]), Some(900_000));
        let f = facts_now(&t, store_row());
        assert_eq!(f.added_age, 600_000.0);
        assert_eq!(f.completed_age, 100_000.0);

        // One second after the epoch is a date; zero is "no date".
        let mut s = store_row();
        s.added_time = 1.0;
        assert_eq!(
            facts_now(&held(&guard_torrent("a.bin", 40000, &[]), Some(1)), s).completed_age,
            NOW - 1.0
        );
        let mut s = store_row();
        s.added_time = 0.0;
        let never = facts_now(&held(&guard_torrent("a.bin", 40000, &[]), None), s);
        assert!(
            never.added_age.is_nan(),
            "no added date: NEVER, not {}",
            never.added_age
        );
        assert!(
            never.completed_age.is_nan(),
            "never completed: NEVER, not {}",
            never.completed_age
        );
        // ... and so no ordering holds, which is what the rules rely on.
        assert!(!crate::rules::compile(&Node::Cond(Cond {
            field: "completed_age".into(),
            op: Op::Lt,
            value: "1d".into(),
            hold: None,
            tag: None,
        }))
        .unwrap()(&never));
    }

    #[test]
    fn a_swarm_nobody_measured_is_never_not_zero() {
        let t = held(&guard_torrent("a.bin", 40000, &[]), None);
        let f = facts_now(&t, store_row());
        assert!(f.swarm_seeds.is_nan() && f.swarm_leechers.is_nan() && f.num_seeds.is_nan());
        let dead = crate::rules::compile(&Node::Cond(Cond {
            field: "swarm_seeds".into(),
            op: Op::Eq,
            value: "0".into(),
            hold: None,
            tag: None,
        }))
        .unwrap();
        assert!(
            !dead(&f),
            "a never-measured swarm must not match a dead-swarm rule"
        );
        // A real measurement of zero still matches.
        t.scrape_known.store(true, Relaxed);
        assert!(dead(&facts_now(&t, store_row())));
    }

    // ⭐ A workflow rule reads the trackers' swarm and never the DHT's estimate
    // (BEP 33): a torrent with an estimate and no tracker answer is still a swarm
    // nobody measured, and `swarm_seeds` is the tracker's count when there is one.
    #[tokio::test]
    async fn a_rule_on_swarm_seeds_never_sees_the_dht_estimate() {
        let s = guard_state("rule-dht-estimate");
        let hash = guard_add(&s, "hoard", &guard_torrent("a.bin", 40000, &[]));
        let ih = typhon_engine::torrent::hex_decode(&hash).unwrap();
        let t = s
            .state
            .engines
            .get("hoard")
            .unwrap()
            .manager
            .get(&ih)
            .unwrap();
        t.record_dht_swarm(
            typhon_engine::dht::SwarmEstimate {
                seeds: 1225,
                leechers: 40,
                saturated: false,
            },
            std::time::Instant::now(),
        );
        assert!(
            t.dht_swarm(std::time::Instant::now()).is_some(),
            "the fixture: an estimate is held"
        );
        let on = |field: &str, value: &str| {
            crate::rules::compile(&Node::Cond(Cond {
                field: field.into(),
                op: Op::Eq,
                value: value.into(),
                hold: None,
                tag: None,
            }))
            .unwrap()
        };
        let f = facts_now(&t, store_row());
        assert!(f.swarm_seeds.is_nan() && f.swarm_leechers.is_nan() && f.num_seeds.is_nan());
        for (field, value) in [
            ("swarm_seeds", "1225"),
            ("swarm_seeds", "0"),
            ("swarm_leechers", "40"),
            ("num_seeds", "1225"),
        ] {
            assert!(
                !on(field, value)(&f),
                "{field} == {value} matched the DHT estimate"
            );
        }

        t.scrape_seeders.store(3, Relaxed);
        t.scrape_leechers.store(5, Relaxed);
        t.scrape_known.store(true, Relaxed);
        let f = facts_now(&t, store_row());
        assert_eq!((f.swarm_seeds, f.swarm_leechers), (3.0, 5.0));
        assert!(on("swarm_seeds", "3")(&f) && !on("swarm_seeds", "1225")(&f));
    }

    #[test]
    fn the_counters_and_the_seeding_time_are_read_as_they_stand() {
        let t = held(&guard_torrent("a.bin", 40000, &[]), None);
        t.total_downloaded.store(1000, Relaxed);
        t.total_uploaded.store(3000, Relaxed);
        t.peers_connected.store(7, Relaxed);
        t.scrape_seeders.store(3, Relaxed);
        t.scrape_leechers.store(5, Relaxed);
        t.scrape_known.store(true, Relaxed);
        t.seed_secs.store(500, Relaxed);
        let f = facts_now(&t, store_row());
        assert_eq!((f.total_downloaded, f.total_uploaded), (1000.0, 3000.0));
        assert_eq!(f.total_size, 40000.0);
        assert_eq!(f.ratio, 3.0, "the row's ratio");
        assert_eq!((f.num_peers, f.num_seeds), (7.0, 3.0));
        assert_eq!((f.swarm_seeds, f.swarm_leechers), (3.0, 5.0));
        assert_eq!(f.seeding_time, 500.0, "no interval open");
        assert_eq!(f.free_space, 123.0);
        assert_eq!((f.upload_rate, f.download_rate), (0.0, 0.0));

        // An interval still open counts up to `now`, and not past it.
        t.seed_since.store(990_000, Relaxed);
        assert_eq!(facts_now(&t, store_row()).seeding_time, 10_500.0);
    }

    #[test]
    fn the_store_row_and_the_engine_say_what_the_torrent_is() {
        let single = held(&guard_torrent("a.bin", 40000, &[]), None);
        let f = facts_now(&single, store_row());
        assert_eq!(f.info_hash, "ab".repeat(20));
        assert_eq!(f.name, "a.bin");
        assert_eq!(f.category, "movies");
        assert_eq!(f.tags, ["keep", "x"]);
        assert_eq!(f.engine, "hoard");
        assert_eq!(f.save_path, "/saved", "the store's, not the engine's /data");
        assert!(!f.multi_file && !f.private && !f.user_paused);

        // One file inside a folder is still one file.
        let lone = held(&guard_torrent("dir", 0, &[("a", 16384)]), None);
        assert!(!facts_now(&lone, store_row()).multi_file);
        let two = held(
            &guard_torrent("dir", 0, &[("a", 20000), ("b", 20000)]),
            None,
        );
        assert!(facts_now(&two, store_row()).multi_file);

        // What a person clicked, against what the engine is doing.
        let state = |status: TorrentStatus, stopped: bool| {
            single.status.store(status as u8, Relaxed);
            let mut s = store_row();
            s.paused = stopped;
            let f = facts_now(&single, s);
            assert_eq!(f.user_paused, stopped);
            f.state
        };
        assert_eq!(state(TorrentStatus::Seeding, false), "seeding");
        assert_eq!(state(TorrentStatus::Downloading, true), "downloading");
        assert_eq!(state(TorrentStatus::Stopped, true), "stopped");
        assert_eq!(state(TorrentStatus::Stopped, false), "queued");
        assert_eq!(state(TorrentStatus::Error, true), "stopped");
        assert_eq!(state(TorrentStatus::Error, false), "error");
    }

    #[test]
    fn the_link_facts_are_never_before_a_scan_and_the_scan_s_numbers_after() {
        let t = held(&guard_torrent("a.bin", 40000, &[]), None);
        let none = facts_now(&t, store_row());
        for (name, v) in [
            ("link_count", none.link_count),
            ("external_links", none.external_links),
            ("freeable_bytes", none.freeable_bytes),
        ] {
            assert!(v.is_nan(), "{name} is NEVER before a scan, not {v}");
        }
        assert!(!none.data_missing);

        let scan = LinkFacts {
            external_links: 2,
            freeable_bytes: 4096,
            link_count: 3,
            data_missing: true,
            shared_blocks: None,
        };
        let f = facts_of(
            &t,
            "ab".repeat(20),
            store_row(),
            "hoard",
            Some(&scan),
            0.0,
            NOW,
            true,
        );
        assert_eq!(
            (
                f.link_count,
                f.external_links,
                f.freeable_bytes,
                f.data_missing
            ),
            (3.0, 2.0, 4096.0, true)
        );
        let f = facts_of(
            &t,
            "ab".repeat(20),
            store_row(),
            "hoard",
            Some(&measured(1, 0)),
            0.0,
            NOW,
            true,
        );
        assert_eq!(
            (
                f.link_count,
                f.external_links,
                f.freeable_bytes,
                f.data_missing
            ),
            (1.0, 0.0, 0.0, false)
        );
    }

    /// The guard is armed by the scan's answer: a link that appeared since
    /// refuses the delete, and torrent and files stay. Then the same torrent
    /// with nothing changed goes, so the refusal is the guard's and not a
    /// test that could never delete.
    #[tokio::test]
    async fn an_armed_delete_is_refused_on_a_new_link_and_goes_through_without_one() {
        let s = guard_state("apply-armed");
        let h = guard_add(&s, "hoard", &guard_torrent("one.bin", 16384, &[]));
        put_file(&s.dir.join("data/one.bin"), 16384);
        let m = guard_match(&h, "hoard");
        let calls = std::cell::Cell::new(0);

        std::fs::hard_link(s.dir.join("data/one.bin"), s.dir.join("cross-seed")).unwrap();
        let err = run_delete(&s, &m, Some(&measured(1, 0)), &calls).unwrap_err();
        assert!(err.starts_with("refused: 1 external link(s) now"), "{err}");
        assert_eq!(calls.get(), 0, "refused before the hook");
        assert!(in_engine(&s, "hoard", &h));
        assert!(s.dir.join("data/one.bin").exists());
        assert!(s.dir.join("cross-seed").exists());

        // The scan now knows about that name: nothing new, the delete goes.
        assert_eq!(run_delete(&s, &m, Some(&measured(2, 1)), &calls), Ok(()));
        assert_eq!(calls.get(), 1);
        assert!(!in_engine(&s, "hoard", &h));
        assert!(!s.dir.join("data/one.bin").exists());
        assert!(
            s.dir.join("cross-seed").exists(),
            "the outsider's name is not ours to remove"
        );
    }
}

#[cfg(test)]
#[path = "rulesrun_lot5_tests.rs"]
mod lot5_tests;

#[cfg(test)]
#[path = "rulesrun_lot5b_tests.rs"]
mod lot5b_tests;

#[cfg(test)]
#[path = "rulesrun_lot5c_tests.rs"]
mod lot5c_tests;

#[cfg(test)]
mod webhook_redirect_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    /// A server on `ip` answering every request with `reply`, noting it was
    /// asked.
    fn serve(ip: &str, reply: String) -> (u16, Arc<AtomicBool>) {
        let l = std::net::TcpListener::bind((ip, 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        let hit = Arc::new(AtomicBool::new(false));
        let seen = hit.clone();
        std::thread::spawn(move || {
            while let Ok((mut sock, _)) = l.accept() {
                seen.store(true, Ordering::SeqCst);
                let mut chunk = [0u8; 4096];
                let _ = sock.read(&mut chunk);
                let _ = sock.write_all(reply.as_bytes());
            }
        });
        (port, hit)
    }

    /// A receiver on a public name redirects to an internal address: nothing
    /// is sent there.
    #[test]
    fn a_public_receiver_cannot_redirect_the_webhook_inside() {
        let ok = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let (inside, reached) = serve("127.0.0.1", ok.to_string());
        let (public, asked) = serve(
            "127.0.0.1",
            format!(
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:{inside}/\r\n\
                 Content-Length: 0\r\nConnection: close\r\n\r\n"
            ),
        );
        // `hook.test` stands for a host on the internet.
        let url = format!("http://hook.test:{public}/");
        let client = webhook_client(&url, &[("hook.test", [127, 0, 0, 1].into())], |_| false)
            .expect("client");
        let out = post_webhook(&client, &url, &serde_json::json!({}));
        assert!(asked.load(Ordering::SeqCst));
        assert!(out.is_err(), "{out:?}");
        assert!(!reached.load(Ordering::SeqCst), "the redirect was followed");
    }
}
