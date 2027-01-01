//! What was set on a torrent, and follows it to another node or from one.
//!
//! A handoff and a fetch used to take the .torrent alone: the tags, the speed
//! and share limits, the order of the files and their names stayed behind, and
//! a move then deleted the only copy that had them.
//!
//! Everything goes through routes a node already has, so that it does not have
//! to run this version. The torrent is added stopped and started once it has
//! its settings: what it downloads first depends on them.

use crate::sharelimits::TorrentShareLimits;
use axum::http::Method;
use serde_json::{json, Value};
use typhon_engine::torrent::meta::{TorrentMeta, TorrentState};
use typhon_engine::torrent::piece_picker::PRIO_NORMAL;

/// How long a file name waits for the check of an add to end: a file is not
/// renamed under it.
const RENAME_TRIES: u32 = if cfg!(test) { 50 } else { 20 };
const RENAME_PAUSE: std::time::Duration =
    std::time::Duration::from_millis(if cfg!(test) { 20 } else { 250 });

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Carried {
    pub tags: Vec<String>,
    /// KiB/s, 0 for no cap.
    pub up_kib: u64,
    pub down_kib: u64,
    pub share: TorrentShareLimits,
    pub sequential: bool,
    pub first_last: bool,
    /// One per file, in the order of the .torrent. Empty: all normal.
    pub priorities: Vec<u8>,
    /// Exempt from the queue ("force download").
    pub pinned: bool,
    /// Not written with the rest: a seed-only torrent fetches nothing, and it
    /// has all its data to fetch. Set once it holds it.
    pub seed_only: bool,
    pub renames: Vec<Rename>,
}

/// A file that no longer has the name the .torrent gives it. The folder is
/// `None` for a single-file torrent.
#[derive(Debug, Clone, PartialEq)]
pub struct Rename {
    from_folder: Option<String>,
    from: String,
    folder: Option<String>,
    to: String,
}

fn kib(bytes: u64) -> u64 {
    // 0 lifts the cap: one under a KiB stays a cap.
    bytes.div_ceil(1024)
}

fn renames(original: &TorrentMeta, now: &[(Option<String>, String)]) -> Vec<Rename> {
    (0..original.files.len())
        .zip(now)
        .filter_map(|(i, (folder, to))| {
            let (from_folder, from) = crate::api::file_folder_and_path(original, i);
            ((&from_folder, &from) != (folder, to)).then(|| Rename {
                from_folder,
                from,
                folder: folder.clone(),
                to: to.clone(),
            })
        })
        .collect()
}

/// Empty when every file is normal.
fn unless_normal(priorities: Vec<u8>) -> Vec<u8> {
    if priorities.iter().all(|&p| p == PRIO_NORMAL) {
        Vec::new()
    } else {
        priorities
    }
}

/// Where a torrent is written to or read from.
pub enum At<'a> {
    Here(&'a crate::selection::Caller),
    Node { url: &'a str, key: &'a str },
}

impl At<'_> {
    async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<(u16, Value), String> {
        match self {
            At::Here(caller) => {
                let (status, v) = caller.call(method, path, body).await;
                Ok((status.as_u16(), v))
            }
            At::Node { url, key } => {
                let body = body.map(|b| b.to_string().into_bytes()).unwrap_or_default();
                let path = path.trim_start_matches('/');
                let (status, bytes, _) =
                    crate::nodes::forward(url, key, method, path, body).await?;
                let v = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                Ok((status.as_u16(), v))
            }
        }
    }

    async fn post(&self, path: &str, body: Value) -> Result<(), (u16, String)> {
        let (status, v) = self
            .call(Method::POST, path, Some(body))
            .await
            .map_err(|e| (0, e))?;
        if (200..300).contains(&status) {
            return Ok(());
        }
        let why = v["error"].as_str().map(str::to_string);
        Err((status, why.unwrap_or_else(|| format!("HTTP {status}"))))
    }
}

impl Carried {
    /// The names only, as `now` has them.
    pub fn renamed(original: &TorrentMeta, now: &TorrentMeta) -> Self {
        let now: Vec<_> = (0..now.files.len())
            .map(|i| crate::api::file_folder_and_path(now, i))
            .collect();
        Carried {
            renames: renames(original, &now),
            ..Default::default()
        }
    }

    /// Of a copy held here. `original`: its .torrent, as it was added.
    pub fn here(
        state: &crate::api::AppState,
        engine: &str,
        hash: &str,
        torrent: &TorrentState,
        original: &TorrentMeta,
    ) -> Self {
        let ((tags, pinned), share) = {
            let store = state.store.read().unwrap_or_else(|p| p.into_inner());
            (
                store.tags_and_pin(hash, engine),
                store.share_limits_of(hash),
            )
        };
        let (up, down) = torrent.rate_limits();
        let order = torrent.download_order();
        let files = 0..torrent.meta.files.len();
        let now: Vec<_> = files
            .clone()
            .map(|i| crate::api::file_folder_and_path(&torrent.meta, i))
            .collect();
        Carried {
            tags,
            up_kib: kib(up),
            down_kib: kib(down),
            share,
            sequential: order.sequential,
            first_last: order.first_last,
            priorities: unless_normal(files.map(|i| order.file_priority(i)).collect()),
            pinned,
            seed_only: torrent.is_seed_only(),
            renames: renames(original, &now),
        }
    }

    /// Of the copy a node's `engine` holds. A route an older node does not have
    /// is a setting it does not have either.
    pub async fn of_node(
        url: &str,
        key: &str,
        engine: &str,
        hash: &str,
        original: &TorrentMeta,
    ) -> Result<Self, String> {
        let at = At::Node { url, key };
        let get = |path: String| {
            let at = &at;
            async move {
                let (status, v) = at.call(Method::GET, &path, None).await?;
                match status {
                    200..=299 => Ok(v),
                    404 | 405 | 410 => Ok(Value::Null),
                    _ => Err(format!(
                        "the node did not say how the torrent is set: HTTP {status}"
                    )),
                }
            }
        };
        let of = |what: &str| format!("/api/torrents/{hash}/{what}?engine={engine}");
        let (page, pinned, limits, share, order, seed_only, files) = tokio::try_join!(
            get(format!("/api/engines/{engine}/page?limit=1&search={hash}")),
            get(format!("/api/engines/{engine}/pinned")),
            get(of("limits")),
            get(of("share-limits")),
            get(of("download-order")),
            get(of("seed-only")),
            get(of("files")),
        )?;
        let is_it = |v: &Value| v.as_str().is_some_and(|h| h.eq_ignore_ascii_case(hash));
        let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
        let row = list(&page["rows"])
            .into_iter()
            .find(|r| is_it(&r["info_hash"]))
            .unwrap_or_default();
        let (limits, share) = (&limits["copies"][0], &share["copies"][0]);
        let order = &order["copies"][0];
        let follow = TorrentShareLimits::default();
        let priorities: Vec<u8> = list(&order["file_priorities"])
            .iter()
            .map(|p| {
                p.as_u64()
                    .and_then(|p| u8::try_from(p).ok())
                    .unwrap_or(PRIO_NORMAL)
            })
            .collect();
        let now: Vec<_> = list(&files["files"])
            .iter()
            .filter_map(|f| {
                let folder = f["folder"].as_str().map(str::to_string);
                Some((folder, f["path"].as_str()?.to_string()))
            })
            .collect();
        Ok(Carried {
            tags: list(&row["tags"])
                .iter()
                .filter_map(|t| t.as_str().map(str::to_string))
                .collect(),
            up_kib: kib(limits["upload_limit"].as_u64().unwrap_or(0)),
            down_kib: kib(limits["download_limit"].as_u64().unwrap_or(0)),
            share: TorrentShareLimits {
                ratio: share["ratio_limit"].as_f64().unwrap_or(follow.ratio),
                seeding_minutes: share["seeding_time_limit"]
                    .as_i64()
                    .unwrap_or(follow.seeding_minutes),
                inactive_minutes: share["inactive_seeding_time_limit"]
                    .as_i64()
                    .unwrap_or(follow.inactive_minutes),
            },
            sequential: order["sequential"].as_bool().unwrap_or(false),
            first_last: order["first_last_piece"].as_bool().unwrap_or(false),
            priorities: unless_normal(priorities),
            pinned: list(&pinned["pinned"]).iter().any(is_it),
            seed_only: seed_only["copies"][0]["seed_only"]
                .as_bool()
                .unwrap_or(false),
            // A list of another length names other files.
            renames: if now.len() == original.files.len() {
                renames(original, &now)
            } else {
                Vec::new()
            },
        })
    }

    /// Whether the torrent has to be added stopped, to be given them. The tags
    /// go with the add itself.
    pub fn after_add(&self) -> bool {
        let plain = Carried {
            tags: self.tags.clone(),
            seed_only: self.seed_only,
            ..Default::default()
        };
        *self != plain
    }

    /// Give them to the torrent added stopped in `engine`, then start it.
    ///
    /// `Err`: one was refused, and the torrent was taken out again: moved
    /// without it, it would be lost with the copy it was set on. `Ok` names
    /// what does not stop a move and was left behind.
    pub async fn give(
        &self,
        at: &At<'_>,
        engine: &str,
        hash: &str,
    ) -> Result<Vec<&'static str>, String> {
        let of = |what: &str| format!("/api/torrents/{hash}/{what}?engine={engine}");
        for (what, name, body) in self.calls() {
            if let Err((_, why)) = at.post(&of(what), body).await {
                let undo = format!("/api/torrents/{hash}?engine={engine}&delete_files=false");
                let undone = at.call(Method::DELETE, &undo, None).await;
                let left = match undone {
                    Ok((200..=299 | 404, _)) => "",
                    _ => "; it is still there, stopped",
                };
                return Err(format!("the {name} could not be set there: {why}{left}"));
            }
        }
        let mut left = Vec::new();
        if !self.rename(at, &of("files/rename")).await {
            left.push("file names");
        }
        let start = if self.pinned { "pin" } else { "resume" };
        let start = format!("/api/hoard/torrents/{hash}/{start}?engine={engine}");
        at.post(&start, json!({}))
            .await
            .map_err(|(_, why)| format!("it is there, but could not be started: {why}"))?;
        Ok(left)
    }

    fn calls(&self) -> Vec<(&'static str, &'static str, Value)> {
        let mut calls = Vec::new();
        if self.up_kib > 0 || self.down_kib > 0 {
            calls.push((
                "limits",
                "speed limits",
                json!({"up_kib": self.up_kib, "down_kib": self.down_kib}),
            ));
        }
        if self.share != TorrentShareLimits::default() {
            calls.push((
                "share-limits",
                "share limits",
                json!({
                    "ratio_limit": self.share.ratio,
                    "seeding_time_limit": self.share.seeding_minutes,
                    "inactive_seeding_time_limit": self.share.inactive_minutes,
                }),
            ));
        }
        let order = "download order";
        if self.sequential || self.first_last {
            calls.push((
                "download-order",
                order,
                json!({"sequential": self.sequential, "first_last_piece": self.first_last}),
            ));
        }
        let mut kinds: Vec<u8> = self.priorities.clone();
        kinds.sort_unstable();
        kinds.dedup();
        for p in kinds.into_iter().filter(|&p| p != PRIO_NORMAL) {
            let ids: Vec<usize> = (0..self.priorities.len())
                .filter(|&i| self.priorities[i] == p)
                .collect();
            calls.push((
                "download-order",
                order,
                json!({"file_ids": ids, "priority": p}),
            ));
        }
        calls
    }

    /// Whether every file got its name. One can wait for another to leave the
    /// name it takes, hence the rounds.
    pub async fn rename(&self, at: &At<'_>, path: &str) -> bool {
        let mut todo: Vec<&Rename> = self.renames.iter().collect();
        for _ in 0..RENAME_TRIES {
            let (before, mut later) = (todo.len(), Vec::new());
            for r in todo {
                let mut body = json!({"from": r.from, "to": r.to});
                for (key, folder) in [("from_folder", &r.from_folder), ("folder", &r.folder)] {
                    if let Some(f) = folder {
                        body[key] = json!(f);
                    }
                }
                match at.post(path, body).await {
                    Ok(()) => {}
                    Err((409, _)) => later.push(r),
                    Err((_, why)) => {
                        tracing::warn!("a file keeps the name of the .torrent after a move: {why}");
                        return false;
                    }
                }
            }
            todo = later;
            if todo.is_empty() {
                return true;
            }
            if todo.len() == before {
                tokio::time::sleep(RENAME_PAUSE).await;
            }
        }
        tracing::warn!(
            files = todo.len(),
            "files keep the names of the .torrent after a move: the torrent was being checked, or the names are taken"
        );
        false
    }
}

/// Bar the node's copy from downloading, once it holds everything.
pub async fn give_seed_only(url: &str, key: &str, engine: &str, hash: &str) -> Result<(), String> {
    let only = if engine.is_empty() {
        String::new()
    } else {
        format!("?engine={engine}")
    };
    At::Node { url, key }
        .post(
            &format!("/api/torrents/{hash}/seed-only{only}"),
            json!({"seed_only": true}),
        )
        .await
        .map_err(|(_, why)| why)
}
