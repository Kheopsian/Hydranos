//! Which files of a torrent are not where it looks for them, and which files
//! under its save path could be those: `GET /api/torrents/:info_hash/files/matches`.
//!
//! Reads names and sizes only, and changes nothing. `POST .../files/rename` then
//! points the torrent at the one chosen, and a recheck says whether it is the
//! same data: an equal size is a guess, never a proof. A file of the same name and
//! another size is named apart: it can only be a changed copy.

use crate::api::{authorised, guard, unauthorised, AppState};
use axum::{
    extract::{Path as UrlPath, RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use typhon_engine::torrent::meta::{TorrentMeta, TorrentState};

/// Most files named for one file of the torrent: sizes such as 0 or a common
/// `.nfo` length match half a library.
const MOST_FOUND: usize = 20;

/// A relative path as the API writes one, `None` when it is not text.
fn slashed(rel: &Path) -> Option<String> {
    let parts: Option<Vec<&str>> = rel.components().map(|c| c.as_os_str().to_str()).collect();
    parts.map(|p| p.join("/"))
}

/// Nothing is there. A path that cannot be read for another reason counts as
/// taken, as the rename itself has it.
fn is_absent(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// What a walk looks for.
#[derive(Default)]
struct Wanted {
    sizes: HashSet<u64>,
    /// File names as `plain_name` writes them.
    names: HashSet<OsString>,
}

/// What it found, relative to where it started. A file can be in both.
#[derive(Default)]
struct Found {
    sized: HashMap<u64, Vec<PathBuf>>,
    /// With their sizes. An empty file holds nothing of any other: left out.
    named: HashMap<OsString, Vec<(u64, PathBuf)>>,
}

/// A file name without its case.
fn plain_name(path: &Path) -> Option<OsString> {
    path.file_name().map(|n| n.to_ascii_lowercase())
}

/// The files below `root`, relative to it, whose size or name is `wanted`, and
/// whether the walk stopped before the end. `first` is a folder to read before
/// the others: the torrent's own, where its files most likely are. Links are
/// not followed, so the walk cannot leave `root` nor turn in circles. `kept`:
/// folders not to enter, resolved as `root` is.
fn walk(
    root: &Path,
    first: Option<&Path>,
    kept: &[PathBuf],
    wanted: &Wanted,
    most_entries: usize,
    budget: std::time::Duration,
) -> (Found, bool) {
    let started = std::time::Instant::now();
    let mut found = Found::default();
    let mut todo: VecDeque<PathBuf> = VecDeque::from([PathBuf::new()]);
    let first = first
        .filter(|f| std::fs::symlink_metadata(root.join(f)).is_ok_and(|m| m.file_type().is_dir()));
    if let Some(f) = first {
        todo.push_front(f.to_path_buf());
    }
    let mut seen = 0usize;
    while let Some(dir) = todo.pop_front() {
        let Ok(entries) = std::fs::read_dir(root.join(&dir)) else {
            continue;
        };
        for e in entries.filter_map(Result::ok) {
            if seen >= most_entries || started.elapsed() >= budget {
                return (found, true);
            }
            seen += 1;
            let Ok(kind) = e.file_type() else { continue };
            let rel = dir.join(e.file_name());
            if kind.is_dir() {
                // Already read, before the others.
                if Some(rel.as_path()) != first && !kept.contains(&root.join(&rel)) {
                    todo.push_back(rel);
                }
            } else if kind.is_file() {
                if let Ok(size) = e.metadata().map(|m| m.len()) {
                    let name = plain_name(&rel).filter(|n| size > 0 && wanted.names.contains(n));
                    if let Some(name) = name {
                        found
                            .named
                            .entry(name)
                            .or_default()
                            .push((size, rel.clone()));
                    }
                    if wanted.sizes.contains(&size) {
                        found.sized.entry(size).or_default().push(rel);
                    }
                }
            }
        }
    }
    (found, false)
}

/// The order the candidates for a file are offered in: the same name first,
/// then the same kind of file, then by path.
fn likeness(missing: &Path, other: &Path) -> u8 {
    let same = |a: Option<&std::ffi::OsStr>, b: Option<&std::ffi::OsStr>| {
        a.is_some() && a.map(|a| a.to_ascii_lowercase()) == b.map(|b| b.to_ascii_lowercase())
    };
    if same(missing.file_name(), other.file_name()) {
        0
    } else if same(missing.extension(), other.extension()) {
        1
    } else {
        2
    }
}

/// The missing files of a torrent, each with the files of its exact size, and
/// apart those of its name and another size.
fn matches(
    meta: &TorrentMeta,
    root: &Path,
    kept: &[PathBuf],
    most_entries: usize,
    budget: std::time::Duration,
) -> (Vec<serde_json::Value>, bool) {
    let rels = meta.disk_rels();
    let missing: Vec<usize> = (0..rels.len())
        .filter(|&i| meta.files[i].length > 0 && is_absent(&root.join(&rels[i])))
        .collect();
    if missing.is_empty() {
        return (Vec::new(), false);
    }
    let wanted = Wanted {
        sizes: missing.iter().map(|&i| meta.files[i].length).collect(),
        names: missing
            .iter()
            .filter_map(|&i| plain_name(&rels[i]))
            .collect(),
    };
    let own = meta.common_root().map(PathBuf::from);
    let (found, cut) = walk(root, own.as_deref(), kept, &wanted, most_entries, budget);
    // Without the case, as the rename compares two paths.
    let taken: HashSet<String> = rels
        .iter()
        .filter_map(|r| slashed(r).map(|s| s.to_lowercase()))
        .collect();
    // The path of one a rename would take.
    let usable = |p: &Path| {
        // A multi-file torrent keeps its files in a folder.
        if meta.multi_file && p.components().count() < 2 {
            return None;
        }
        // `\` is a plain character on Linux, and no path of a rename.
        slashed(p).filter(|p| !p.contains('\\') && !taken.contains(&p.to_lowercase()))
    };
    let files = missing
        .into_iter()
        .map(|i| {
            let size = meta.files[i].length;
            let mut near: Vec<(u8, String)> = found
                .sized
                .get(&size)
                .into_iter()
                .flatten()
                .filter_map(|p| Some((likeness(&rels[i], p), usable(p)?)))
                .collect();
            near.sort();
            near.truncate(MOST_FOUND);
            // The nearest size first: an edit changes little.
            let mut changed: Vec<&(u64, PathBuf)> = plain_name(&rels[i])
                .and_then(|n| found.named.get(&n))
                .into_iter()
                .flatten()
                .filter(|(s, _)| *s != size)
                .collect();
            changed.sort_by_key(|(s, p)| (s.abs_diff(size), p));
            let changed: Vec<_> = changed
                .into_iter()
                .filter_map(|(s, p)| Some(serde_json::json!({"path": usable(p)?, "size": s})))
                .take(MOST_FOUND)
                .collect();
            let (folder, path) = meta.folder_split(i);
            serde_json::json!({
                "index": i,
                "folder": folder.as_deref().and_then(slashed),
                "path": slashed(&path),
                "size": size,
                "found": near.into_iter().map(|(_, p)| p).collect::<Vec<_>>(),
                "changed": changed,
            })
        })
        .collect();
    (files, cut)
}

/// Would a rename be taken now? The same states `plan_rename` refuses.
fn can_rename(t: &TorrentState) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    use typhon_engine::torrent::meta::TorrentStatus;
    t.is_paused.load(Relaxed)
        && !t.rechecking.load(Relaxed)
        && !t.held_for_proof()
        && t.status.load(Relaxed) != TorrentStatus::Checking as u8
}

pub(crate) async fn get_file_matches(
    State(state): State<AppState>,
    UrlPath(info_hash): UrlPath<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    guard!(state, headers, query);
    let Some((_, torrent)) = crate::api::find_selected(&state, &query, &info_hash) else {
        return crate::api::not_found();
    };
    let Some(slot) = crate::fslist::slot(&state).await else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({"error": crate::fslist::BUSY})),
        )
            .into_response();
    };
    let st = state.clone();
    let answer = crate::fslist::holding(slot, move || {
        let save = torrent.save_path.read().clone();
        let root = match crate::pathroots::within_download_dirs(&st, &save.to_string_lossy()) {
            Ok(root) => root,
            // The folder is not there: every file is missing, and none is found.
            Err(_) if is_absent(&save) => save.clone(),
            Err(why) => return Err(why),
        };
        // The folders of the daemon itself, which a save path can hold.
        let kept: Vec<PathBuf> = crate::pathroots::excluded_dirs(&st)
            .iter()
            .filter_map(|d| std::fs::canonicalize(d).ok())
            .collect();
        let (files, cut) = matches(
            &torrent.meta,
            &root,
            &kept,
            crate::fslist::MAX_ENTRIES,
            crate::fslist::LIST_BUDGET,
        );
        let mut out = serde_json::json!({
            "save_path": save.to_string_lossy(),
            "can_rename": can_rename(&torrent),
            "seed_only": torrent.is_seed_only(),
            "files": files,
        });
        if cut {
            out["truncated"] = true.into();
        }
        Ok::<_, String>(out)
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()));
    match answer {
        Ok(v) => Json(v).into_response(),
        Err(why) => (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({"error": why})),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hyd-match-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }
    fn put(root: &Path, rel: &str, len: usize) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, vec![1; len]).unwrap();
    }

    /// ⭐ The torrent's own folder is read first, so a cut walk of a large
    /// library still finds what lies there.
    #[test]
    fn a_cut_walk_has_read_the_torrents_folder_first() {
        let root = dir("first");
        for i in 0..50 {
            put(&root, &format!("a{i}"), 7);
        }
        put(&root, "zz/mine", 7);
        let sizes = Wanted {
            sizes: HashSet::from([7]),
            ..Wanted::default()
        };
        let long = Duration::from_secs(60);
        let (found, cut) = walk(&root, Some(Path::new("zz")), &[], &sizes, 1, long);
        assert!(cut);
        assert_eq!(found.sized[&7], vec![Path::new("zz").join("mine")]);
        let (found, cut) = walk(&root, Some(Path::new("zz")), &[], &sizes, 1000, long);
        assert!(!cut);
        assert_eq!(found.sized[&7].len(), 51, "and it is not read twice");
        let (found, _) = walk(&root, None, &[root.join("zz")], &sizes, 1000, long);
        assert_eq!(found.sized[&7].len(), 50, "a kept folder is not entered");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_same_name_comes_before_the_same_kind() {
        let missing = Path::new("pack/Film.mkv");
        assert_eq!(likeness(missing, Path::new("other/film.MKV")), 0);
        assert_eq!(likeness(missing, Path::new("other/else.mkv")), 1);
        assert_eq!(likeness(missing, Path::new("other/else.nfo")), 2);
        assert_eq!(likeness(Path::new("a"), Path::new("b")), 2, "no extension");
    }
}
