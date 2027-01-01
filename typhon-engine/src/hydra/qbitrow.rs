//! The torrent row as qBittorrent clients expect it.
//!
//! This is the single most consequential conversion in the shim. Sonarr,
//! Radarr, cross-seed and autobrr all poll /api/v2/torrents/info and act on
//! what it says, and none of them reports a mismatch: a wrong state makes an
//! import wait forever, a wrong content_path makes cross-seed link into a
//! directory that does not exist.
//!
//! Ported from hydraToQbitTorrent + hydraStateToQbit.

use std::borrow::Cow;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;

use serde::ser::{Serialize, SerializeMap, Serializer};
use serde_json::Value;
use typhon_engine::torrent::meta::TorrentState;

use crate::row::StoreFacts;
use crate::sharelimits::{EngineShareLimits, TorrentShareLimits};

/// qBittorrent's "infinite" ETA.
const ETA_INFINITE: i64 = 8_640_000;

fn s(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

fn i(v: &Value, key: &str) -> i64 {
    v.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn f(v: &Value, key: &str) -> f64 {
    v.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

fn b(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// Translate Hydra's state into qBittorrent's vocabulary.
///
/// The distinction between "stopped" and "queued" is the one that matters to a
/// client: stopped means a human said so and the client should leave it alone;
/// queued means a scheduler is holding it and it will move on its own.
pub fn state_to_qbit(
    state: &str,
    progress: f64,
    upload_rate: i64,
    download_rate: i64,
    user_paused: bool,
) -> &'static str {
    let complete = progress >= 1.0;

    // A check outranks the user's stop: the disk is being read whatever the
    // intent, and qBittorrent reports checkingUP/checkingDL for a stopped
    // torrent being rechecked too. The stop comes back with the check's end.
    if matches!(state, "checking" | "checking_files") {
        return if complete { "checkingUP" } else { "checkingDL" };
    }
    if user_paused {
        return if complete { "stoppedUP" } else { "stoppedDL" };
    }
    match state {
        "downloading" => {
            if download_rate > 0 {
                "downloading"
            } else {
                "stalledDL"
            }
        }
        "seeding" => {
            if upload_rate > 0 {
                "uploading"
            } else {
                "stalledUP"
            }
        }
        "stopped" => {
            if complete {
                "stoppedUP"
            } else {
                "stoppedDL"
            }
        }
        "queued" | "paused" => {
            if complete {
                "queuedUP"
            } else {
                "queuedDL"
            }
        }
        // Barred from downloading and incomplete. Never an *UP state: the
        // *arr clients read those as "completed" and import the files, and
        // these are not whole. A download-side state that is not a transfer,
        // the one a stopped incomplete torrent already shows.
        "seed_only" => "stoppedDL",
        "error" => "error",
        "moving" => "moving",
        "allocating" => "allocating",
        _ => {
            if complete {
                "stalledUP"
            } else {
                "stalledDL"
            }
        }
    }
}

/// The facts a listing row is made from, whoever supplies them.
///
/// `torrents/info` fills it straight from the engine (`from_torrent`), the
/// panel from the native row it already has (`from_native`). It used to go
/// through that row for both: two JSON maps of forty keys built, read back by
/// name and dropped for every torrent of every poll, which was most of what
/// the listing cost.
#[derive(Debug, Default)]
pub struct Facts {
    pub hash: String,
    pub name: String,
    pub state: Cow<'static, str>,
    pub user_paused: bool,
    pub files_absent: bool,
    pub progress: f64,
    pub total_size: i64,
    /// Bytes of the files not skipped, while some of those skipped are lacking.
    pub wanted_size: Option<i64>,
    pub total_download: i64,
    pub total_upload: i64,
    pub download_rate: i64,
    pub upload_rate: i64,
    pub num_peers: i64,
    pub swarm_seeds: i64,
    pub swarm_leechers: i64,
    pub added_time: i64,
    pub completed_time: i64,
    pub seeding_time: i64,
    pub category: String,
    pub save_path: String,
    pub tags: String,
}

/// A counter as the JSON rows read it back: one past `i64` reads as 0.
fn int(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(0)
}

impl Facts {
    /// From the engine and the store, with the same choices as `row::build`
    /// (the shared ones are its own functions); a test holds the two together.
    pub fn from_torrent(t: &Arc<TorrentState>, hash: String, stored: StoreFacts, now: i64) -> Self {
        let core = typhon_engine::rpc::dispatch::torrent_core(t);
        // The engine's directory first: see `save_path` in `Row::new`.
        let engine_save_path = t.save_path.read().to_string_lossy().into_owned();
        Facts {
            hash,
            name: t.meta.content_name(),
            state: crate::row::derive_state_static(core.state, stored.user_paused).into(),
            user_paused: stored.user_paused,
            files_absent: t.files_absent.load(Relaxed),
            progress: crate::row::shown_progress(core.state, core.progress),
            total_size: int(t.meta.total_size),
            wanted_size: typhon_engine::rpc::dispatch::wanted_size_of(t, &core).map(int),
            total_download: int(t.total_downloaded.load(Relaxed)),
            total_upload: int(t.total_uploaded.load(Relaxed)),
            download_rate: int(t.download_rate.get()),
            upload_rate: int(t.upload_rate.get()),
            num_peers: int(t.peers_connected.load(Relaxed) as u64),
            swarm_seeds: t.scrape_seeders.load(Relaxed).into(),
            swarm_leechers: t.scrape_leechers.load(Relaxed).into(),
            added_time: stored.added_time_or(t.added_time),
            completed_time: stored.completed_time_or(t.completed_time.load(Relaxed)),
            seeding_time: stored.seeding_time_under(t.seed_time_now(now)),
            category: stored.category,
            save_path: if engine_save_path.is_empty() {
                stored.save_path
            } else {
                engine_save_path
            },
            tags: stored.tags.join(","),
        }
    }

    pub fn from_native(native: &Value) -> Self {
        Facts {
            hash: s(native, "info_hash"),
            name: s(native, "name"),
            state: s(native, "state").into(),
            user_paused: b(native, "user_paused"),
            files_absent: b(native, "files_absent"),
            progress: f(native, "progress"),
            total_size: i(native, "total_size"),
            wanted_size: native.get("wanted_size").and_then(Value::as_i64),
            total_download: i(native, "total_download"),
            total_upload: i(native, "total_upload"),
            download_rate: i(native, "download_rate"),
            upload_rate: i(native, "upload_rate"),
            num_peers: i(native, "num_peers"),
            swarm_seeds: i(native, "num_seeds"),
            swarm_leechers: i(native, "swarm_leechers"),
            added_time: i(native, "added_time"),
            completed_time: i(native, "completed_time"),
            seeding_time: i(native, "seeding_time"),
            category: s(native, "category"),
            save_path: match s(native, "engine_save_path") {
                p if p.is_empty() => s(native, "save_path"),
                p => p,
            },
            tags: native
                .get("tags")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .unwrap_or_default(),
        }
    }
}

/// A float published the way `row::num_json` does: no decimal point on a whole
/// number.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Num(pub f64);

impl Serialize for Num {
    fn serialize<S: Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
        crate::row::num_json(self.0).serialize(out)
    }
}

/// Declares the row with its three views, so a field cannot be in one and not
/// in another: what is written, what is written under a key that already is
/// the hash, and the value `sort=` names.
macro_rules! listing_row {
    ($($(#[$doc:meta])* $name:ident: $ty:ty,)*) => {
        /// One torrent as `torrents/info` lists it. The fields are in
        /// alphabetical order, which is the order they are written in: this
        /// was a JSON map, and those are sorted.
        #[derive(Debug)]
        pub struct Row {
            $($(#[$doc])* pub $name: $ty,)*
        }

        impl Row {
            #[cfg(test)]
            const FIELDS: &'static [&'static str] = &[$(stringify!($name)),*];

            fn write<S: Serializer>(&self, out: S, with_hash: bool) -> Result<S::Ok, S::Error> {
                let mut map = out.serialize_map(None)?;
                $(if with_hash || stringify!($name) != "hash" {
                    map.serialize_entry(stringify!($name), &self.$name)?;
                })*
                map.end()
            }

            /// The value listed under `name`, null when there is no such
            /// field, as the row's JSON would give it.
            pub fn field(&self, name: &str) -> Value {
                match name {
                    $(stringify!($name) => serde_json::json!(self.$name),)*
                    _ => Value::Null,
                }
            }
        }
    };
}

listing_row! {
    added_on: i64,
    amount_left: i64,
    auto_tmm: bool,
    /// Not measured: always 0.
    availability: i64,
    category: String,
    completed: i64,
    completion_on: i64,
    content_path: String,
    /// This torrent's own caps, bytes/s, -1 = none (qBittorrent's spelling).
    /// The listing fills them from the engine; a row built without one
    /// reports none. `up_limit` likewise.
    dl_limit: i64,
    dlspeed: i64,
    downloaded: i64,
    eta: i64,
    f_l_piece_prio: bool,
    force_start: bool,
    hash: String,
    inactive_seeding_time_limit: i64,
    magnet_uri: &'static str,
    max_inactive_seeding_time: i64,
    max_ratio: Num,
    max_seeding_time: i64,
    name: String,
    num_complete: i64,
    /// The tracker's leechers, as `num_complete` is its seeders:
    /// qBittorrent's swarm totals. Was the connected peers, which made a
    /// swarm of 7 leechers read 0 on any torrent with no connection open.
    num_incomplete: i64,
    num_leechs: i64,
    num_seeds: i64,
    priority: i64,
    progress: Num,
    ratio: Num,
    ratio_limit: Num,
    save_path: String,
    seeding_time: i64,
    seeding_time_limit: i64,
    seen_complete: i64,
    seq_dl: bool,
    size: i64,
    state: &'static str,
    super_seeding: bool,
    tags: String,
    time_active: i64,
    total_size: i64,
    /// The tracker qBittorrent reports: the first one announced to. 4.3 left
    /// it empty, so cross-seed and the *arrs could not tell which tracker a
    /// torrent belonged to.
    tracker: String,
    up_limit: i64,
    uploaded: i64,
    upspeed: i64,
}

impl Serialize for Row {
    fn serialize<S: Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
        self.write(out, true)
    }
}

/// Rows as `sync/maindata` lists them: keyed by hash, which the row itself
/// then does not repeat.
pub struct ByHash<'a>(pub &'a [Row]);

impl Serialize for ByHash<'_> {
    fn serialize<S: Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
        struct Keyed<'a>(&'a Row);
        impl Serialize for Keyed<'_> {
            fn serialize<S: Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
                self.0.write(out, false)
            }
        }
        out.collect_map(self.0.iter().map(|row| (&row.hash, Keyed(row))))
    }
}

/// Convert one native row into the qBittorrent shape: `Row::new`, for a caller
/// that has the row and wants a few fields of the answer.
pub fn build(native: &Value, engine_name: &str, now: i64) -> Row {
    Row::new(Facts::from_native(native), engine_name, now)
}

impl Row {
    /// `engine_name` is the fallback category: a torrent with no category of
    /// its own is reported under its engine, because *arr refuses to import a
    /// torrent whose category it does not recognise.
    pub fn new(facts: Facts, engine_name: &str, now: i64) -> Row {
        let progress = facts.progress;
        let download_rate = facts.download_rate;
        let upload_rate = facts.upload_rate;
        let state = match state_to_qbit(
            &facts.state,
            progress,
            upload_rate,
            download_rate,
            facts.user_paused,
        ) {
            // Parked because its disk is not mounted: what qBittorrent reports
            // for the same case, and what the *arrs show as missing files rather
            // than a failure.
            "error" if facts.files_absent => "missingFiles",
            other => other,
        };

        let total_size = facts.total_size;
        // qBittorrent's `size`, `completed` and `amount_left` leave out the files
        // that are not downloaded, as `progress` does; `total_size` does not.
        let size = facts.wanted_size.unwrap_or(total_size);
        // The real lifetime figures. 3.x read "total_downloaded" / "total_uploaded"
        // off a native row that carries "total_download" / "total_upload", so
        // every qBittorrent client saw uploaded = 0 and ratio = 0 for the whole
        // library (measured on 486 torrents whose true ratio was 4.2). 4.x kept
        // the zeros on purpose so an upgrade would change no client's behaviour;
        // 4.4 publishes the truth, on the maintainer's call and with a changelog
        // note, because *arr seeding goals and autobrr's ratio rules act on it.
        let mut downloaded = facts.total_download;
        let uploaded = facts.total_upload;

        // What the torrent holds, as qBittorrent means `completed`, and what it
        // still lacks. Not the bytes downloaded: those count a piece fetched again
        // after it failed its hash twice, and data held from before (an import, a
        // recheck) not at all. A torrent missing one piece it had re-downloaded
        // read one piece OVER its size, with a negative amount left.
        let (completed, amount_left) = if progress >= 1.0 {
            (size, 0)
        } else {
            // `max(0)`: `clamp` panics on a range upside down, and this is the
            // row every *arr polls.
            let held = ((progress.max(0.0) * size as f64) as i64).clamp(0, size.max(0));
            // Never 0 left on a torrent that is not complete: a client reads that
            // as done.
            (held, (size - held).max(i64::from(size > 0)))
        };
        // A finished torrent reports zero bytes downloaded, because the engine only
        // counts this session. Left alone, *arr sees a complete torrent that never
        // downloaded anything and refuses to import it.
        if progress >= 1.0 && downloaded == 0 {
            downloaded = size;
        }

        let ratio = if downloaded > 0 {
            ((uploaded as f64 / downloaded as f64) * 100.0).round() / 100.0
        } else {
            0.0
        };

        let eta = if download_rate > 0 && total_size > 0 {
            if amount_left > 0 {
                amount_left / download_rate
            } else {
                0
            }
        } else {
            ETA_INFINITE
        };

        let added_on = match facts.added_time {
            0 => now,
            value => value,
        };

        let category = if facts.category.is_empty() {
            engine_name.to_string()
        } else {
            facts.category
        };

        // save_path is the ENGINE's directory and name is the torrent's own, so
        // that content_path is the two joined. Deriving the name from the save path
        // instead yields the parent folder for a single-file torrent, and every
        // cross-seed link built from the listing then points at the wrong place.
        let name = facts.name;
        let save_path = facts.save_path;
        let content_path = if save_path.is_empty() {
            name.clone()
        } else {
            format!("{}/{}", save_path.trim_end_matches('/'), name)
        };

        let own = TorrentShareLimits::default();
        Row {
            added_on,
            amount_left,
            auto_tmm: false,
            availability: 0,
            category,
            completed,
            completion_on: facts.completed_time,
            content_path,
            dl_limit: -1,
            dlspeed: download_rate,
            downloaded,
            eta,
            f_l_piece_prio: false,
            force_start: false,
            hash: facts.hash,
            inactive_seeding_time_limit: own.inactive_minutes,
            magnet_uri: "",
            max_inactive_seeding_time: -1,
            max_ratio: Num(-1.0),
            max_seeding_time: -1,
            name,
            num_complete: facts.swarm_seeds,
            num_incomplete: facts.swarm_leechers,
            num_leechs: facts.num_peers,
            num_seeds: facts.swarm_seeds,
            priority: 0,
            progress: Num(progress),
            ratio: Num(ratio),
            ratio_limit: Num(own.ratio),
            save_path,
            seeding_time: facts.seeding_time,
            seeding_time_limit: own.seeding_minutes,
            seen_complete: 0,
            seq_dl: false,
            size,
            state,
            super_seeding: false,
            tags: facts.tags,
            time_active: now - added_on,
            total_size,
            tracker: String::new(),
            up_limit: -1,
            uploaded,
            upspeed: upload_rate,
        }
    }

    /// Lay the torrent's share limits over the row, the fields of
    /// `sharelimits::qbit_fields`.
    pub fn set_share_limits(&mut self, own: &TorrentShareLimits, engine: &EngineShareLimits) {
        let eff = crate::sharelimits::effective(own, engine);
        self.ratio_limit = Num(own.ratio);
        self.seeding_time_limit = own.seeding_minutes;
        self.inactive_seeding_time_limit = own.inactive_minutes;
        self.max_ratio = Num(eff.ratio);
        self.max_seeding_time = eff.seeding_minutes;
        self.max_inactive_seeding_time = eff.inactive_minutes;
    }
}

/// The three facts `torrents/properties` reads off the .torrent itself:
/// `creation date`, `created by`, `comment`. Absent keys are `None`, not
/// invented: 4.3 answered the addition date as the creation date and empty
/// strings for the rest, whatever the file said.
pub fn metainfo_extras(blob: &[u8]) -> (Option<i64>, String, String) {
    let Ok(v) = typhon_engine::torrent::metainfo::bencode_decode(blob) else {
        return (None, String::new(), String::new());
    };
    let Some(d) = v.as_dict() else {
        return (None, String::new(), String::new());
    };
    // Latin-1 for a non-UTF-8 comment, as the name decoder does: dropping it
    // would read as "no comment".
    let text = |k: &str| {
        d.get(k)
            .and_then(|x| x.as_bytes())
            .map(|b| match std::str::from_utf8(b) {
                Ok(s) => s.to_string(),
                Err(_) => b.iter().map(|&c| c as char).collect(),
            })
            .unwrap_or_default()
    };
    let created = d
        .get("creation date")
        .and_then(|x| x.as_int())
        .filter(|t| *t > 0);
    (created, text("created by"), text("comment"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The row as a client reads it.
    fn build(native: &Value, engine_name: &str, now: i64) -> Value {
        json!(super::build(native, engine_name, now))
    }

    /// The three views of a row agree, and the keys come out sorted: a client
    /// may not care, but the answer is the one it has always had.
    #[test]
    fn a_row_writes_sorts_and_names_the_same_fields() {
        let native = json!({"info_hash": "ab", "name": "x", "progress": 0.25,
            "total_size": 1000, "tags": ["a", "b"], "total_upload": 7});
        let row = super::build(&native, "hoard", 50);
        let text = serde_json::to_string(&row).unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(text, value.to_string(), "sorted, as the map it was");
        assert_eq!(value.as_object().unwrap().len(), Row::FIELDS.len());
        for name in Row::FIELDS {
            assert_eq!(row.field(name), value[*name], "{name}");
        }
        assert_eq!(row.field("no_such_field"), Value::Null);
        assert_eq!(value["tags"], "a,b");
    }

    #[test]
    fn the_metainfo_extras_come_from_the_file_and_absent_ones_stay_absent() {
        let with = b"d7:comment5:hello10:created by9:mktorrent13:creation datei1700000000e4:infod4:name1:xee";
        assert_eq!(
            metainfo_extras(with),
            (Some(1_700_000_000), "mktorrent".into(), "hello".into())
        );
        let without = b"d4:infod4:name1:xee";
        assert_eq!(
            metainfo_extras(without),
            (None, String::new(), String::new())
        );
        assert_eq!(
            metainfo_extras(b"not bencode"),
            (None, String::new(), String::new())
        );
    }

    // The pair a client acts on: stopped means a human decided, queued means a
    // scheduler is holding it. Confusing them makes an *arr either give up on a
    // torrent or wait forever for one.
    #[test]
    fn stopped_and_queued_are_not_the_same_thing() {
        assert_eq!(state_to_qbit("seeding", 1.0, 0, 0, true), "stoppedUP");
        assert_eq!(state_to_qbit("queued", 1.0, 0, 0, false), "queuedUP");
        assert_eq!(state_to_qbit("queued", 0.5, 0, 0, false), "queuedDL");
        assert_eq!(state_to_qbit("stopped", 0.5, 0, 0, false), "stoppedDL");
    }

    /// ⭐ An incomplete seed-only torrent is never an *UP state (Sonarr and
    /// Radarr import on those) nor a transfer under way: `stoppedDL`, whether
    /// it is serving a peer or not, running or stopped.
    #[test]
    fn an_incomplete_seed_only_torrent_reads_as_stopped_download() {
        for (upload, user_paused) in [(0, false), (9000, false), (0, true), (9000, true)] {
            assert_eq!(
                state_to_qbit("seed_only", 0.6, upload, 0, user_paused),
                "stoppedDL",
                "upload {upload} paused {user_paused}"
            );
        }
        // Complete: the normal seeding states, untouched.
        assert_eq!(state_to_qbit("seeding", 1.0, 5000, 0, false), "uploading");
        assert_eq!(state_to_qbit("seeding", 1.0, 0, 0, false), "stalledUP");
    }

    #[test]
    fn a_check_reads_as_checking_even_on_a_stopped_torrent() {
        assert_eq!(
            state_to_qbit("checking_files", 1.0, 0, 0, true),
            "checkingUP"
        );
        assert_eq!(
            state_to_qbit("checking_files", 0.5, 0, 0, true),
            "checkingDL"
        );
        assert_eq!(
            state_to_qbit("checking_files", 0.5, 0, 0, false),
            "checkingDL"
        );
    }

    /// A torrent parked because its disk is not mounted reads as qBittorrent
    /// reads the same case; any other error stays an error.
    #[test]
    fn files_absent_reads_as_missing_files() {
        let row = build(&json!({"state": "error", "files_absent": true}), "hoard", 0);
        assert_eq!(row["state"], "missingFiles");
        let row = build(
            &json!({"state": "error", "files_absent": false}),
            "hoard",
            0,
        );
        assert_eq!(row["state"], "error");
    }

    #[test]
    fn activity_decides_between_stalled_and_moving() {
        assert_eq!(state_to_qbit("seeding", 1.0, 0, 0, false), "stalledUP");
        assert_eq!(state_to_qbit("seeding", 1.0, 5000, 0, false), "uploading");
        assert_eq!(state_to_qbit("downloading", 0.5, 0, 0, false), "stalledDL");
        assert_eq!(
            state_to_qbit("downloading", 0.5, 0, 5000, false),
            "downloading"
        );
    }

    // Without this fixup a finished torrent claims it downloaded nothing, and
    // *arr refuses to import it.
    #[test]
    fn a_finished_torrent_reports_its_full_size_as_downloaded() {
        let row = build(
            &json!({"progress": 1.0, "total_size": 1000, "total_download": 0, "state": "seeding"}),
            "race",
            0,
        );
        assert_eq!(row["downloaded"], 1000);
        assert_eq!(row["completed"], 1000);
        assert_eq!(row["amount_left"], 0);
    }

    /// ⭐ A torrent missing one piece of 2 006, which it had downloaded a
    /// second time after the piece failed its hash, read `completed` one piece
    /// over its size and `amount_left` negative: the bytes downloaded, not the
    /// bytes held. Seen on a FLAC album with one damaged piece and no seed.
    #[test]
    fn completed_is_what_the_torrent_holds_not_what_it_downloaded() {
        let size = 131_405_858_i64;
        let row = build(
            &json!({
                "progress": 2005.0 / 2006.0,
                "total_size": size,
                "total_download": size + 65_536,
                "state": "downloading",
            }),
            "hoard",
            0,
        );
        let completed = row["completed"].as_i64().unwrap();
        let left = row["amount_left"].as_i64().unwrap();
        assert!(completed < size, "{completed}: not all of it is held");
        assert_eq!(completed + left, size);
        assert!(
            (60_000..70_000).contains(&left),
            "about one piece left: {left}"
        );
        assert_eq!(
            row["downloaded"],
            size + 65_536,
            "what was downloaded stays"
        );

        // Almost there is never "nothing left".
        let row = build(
            &json!({"progress": 0.999_999_99, "total_size": 1000, "state": "downloading"}),
            "hoard",
            0,
        );
        assert_eq!(row["amount_left"], 1);
    }

    #[test]
    fn eta_is_infinite_when_nothing_is_moving() {
        let row = build(
            &json!({"total_size": 1000, "total_download": 10}),
            "race",
            0,
        );
        assert_eq!(row["eta"], ETA_INFINITE);

        let row = build(
            // What is left is what the torrent lacks (10 % held), not the
            // size less the bytes downloaded.
            &json!({"total_size": 1000, "progress": 0.1, "total_download": 100, "download_rate": 90}),
            "race",
            0,
        );
        assert_eq!(row["eta"], 10, "900 bytes left at 90 per second");
    }

    // content_path is save_path + name, and cross-seed hard-links from it.
    #[test]
    fn content_path_joins_the_engine_directory_and_the_torrent_name() {
        let row = build(
            &json!({"name": "Release.2160p", "engine_save_path": "/race/torrents",
                    "save_path": "/ignored"}),
            "race",
            0,
        );
        assert_eq!(row["content_path"], "/race/torrents/Release.2160p");
        assert_eq!(row["save_path"], "/race/torrents");
    }

    #[test]
    fn an_empty_category_falls_back_to_the_engine_name() {
        let row = build(&json!({"category": ""}), "hoard", 0);
        assert_eq!(row["category"], "hoard");
        let row = build(&json!({"category": "Movies"}), "hoard", 0);
        assert_eq!(row["category"], "Movies");
    }

    #[test]
    fn the_swarm_totals_are_the_trackers_not_the_connections() {
        let row = build(
            &json!({"num_seeds": 42, "swarm_leechers": 7, "num_peers": 0}),
            "hoard",
            0,
        );
        assert_eq!(
            (row["num_complete"].clone(), row["num_incomplete"].clone()),
            (json!(42), json!(7))
        );
        assert_eq!(
            row["num_leechs"], 0,
            "connected leechers stay the connections"
        );
    }

    #[test]
    fn ratio_is_rounded_to_two_decimals() {
        let row = build(
            &json!({"total_upload": 1000, "total_download": 300}),
            "race",
            0,
        );
        assert_eq!(row["ratio"], json!(3.33));
    }

    // ⭐ The real figures reach the client: a native row's total_upload /
    // total_download become uploaded / downloaded and the ratio, which 3.x and
    // 4.x up to 4.3 reported as zeros (they read the "-ed" spellings).
    #[test]
    fn the_shim_reports_the_real_upload_and_ratio() {
        let row = build(
            &json!({"total_upload": 1500, "total_download": 500, "total_size": 500,
                    "progress": 1.0, "seeding_time": 7200}),
            "race",
            0,
        );
        assert_eq!(row["uploaded"], 1500);
        assert_eq!(row["downloaded"], 500);
        assert_eq!(row["ratio"], json!(3));
        assert_eq!(row["seeding_time"], 7200);
        // A cross-seeded torrent downloaded nothing: its ratio is against its
        // size, as qBittorrent computes it, not a division by zero.
        let row = build(
            &json!({"total_upload": 2000, "total_download": 0, "total_size": 1000, "progress": 1.0}),
            "race",
            0,
        );
        assert_eq!(row["ratio"], json!(2));
    }
}
