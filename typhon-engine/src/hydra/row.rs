//! The torrent row the API publishes.
//!
//! This is a faithful port of `engine.TorrentStats` and the two functions that
//! fill it, `LtStatusToTorrentStats` and `DeriveState`. Three things about it
//! are contractual and none of them are guessable:
//!
//!   * **Field order.** Go's encoding/json writes a struct in DECLARATION
//!     order, not sorted. serde does the same, so the fields below are kept in
//!     exactly the order the Go struct declares them. (A map is different: Go
//!     sorts map keys, which is why /api/settings, built from a map, matches
//!     while being alphabetical.)
//!   * **omitempty.** In Go it drops the field when the value is the zero
//!     value. An absent field and a field set to "" are different bytes, and
//!     clients written against 3.x see the difference.
//!   * **Where each value comes from.** Several fields are the STORE's value
//!     with the engine's as a fallback -- added_time, completed_time,
//!     save_path. Taking the engine's first would have been the obvious
//!     reading and it is wrong: the bench caught completed_time doing exactly
//!     that on 486 real torrents.

use serde_json::Value;

pub const STATE_STOPPED: &str = "stopped";
pub const STATE_QUEUED: &str = "queued";

/// What the store knows about a torrent, which the engine does not.
///
/// Category, tags and the rest are the front's business: the engine moves
/// bytes and has no opinion about how a user filed the result.
#[derive(Debug, Clone, Default)]
pub struct StoreFacts {
    pub category: String,
    pub save_path: String,
    pub added_time: i64,
    pub completed_time: i64,
    pub seeding_time: i64,
    pub tags: Vec<String>,
    pub user_paused: bool,
    pub content_folder: Option<bool>,
}

impl StoreFacts {
    /// The store's date, or the engine's when the store has none.
    pub fn added_time_or(&self, engine: i64) -> i64 {
        if self.added_time > 0 {
            self.added_time
        } else {
            engine
        }
    }

    pub fn completed_time_or(&self, engine: i64) -> i64 {
        if self.completed_time > 0 {
            self.completed_time
        } else {
            engine
        }
    }

    /// The engine's live counter wins over the store's copy. The store is
    /// written once an hour -- enough for a rule that asks about 48 hours, far
    /// too coarse for a panel a person is looking at, which would sit on a
    /// stale number for up to an hour and show 0 for the first one.
    ///
    /// The store value is the fallback, for a torrent the engines no longer
    /// hold: there the last synced figure is all there is.
    pub fn seeding_time_under(&self, live: i64) -> i64 {
        if live > 0 {
            live
        } else {
            self.seeding_time
        }
    }
}

/// A seeding torrent is complete by definition; the engine's own progress can
/// sit a hair under 1.0 and the UI would render 99% forever.
pub fn shown_progress(raw_state: &str, progress: f64) -> f64 {
    if raw_state == "seeding" {
        1.0
    } else {
        progress
    }
}

/// Lifetime bytes over the seconds from `from` to `to`, so a restart does not
/// reset it to the session's. 0 before a full second has passed.
pub fn average_rate(bytes: i64, from: i64, to: i64) -> i64 {
    let elapsed = to - from;
    if elapsed > 0 {
        bytes.max(0) / elapsed
    } else {
        0
    }
}

/// When the download stopped counting: at completion for a finished torrent,
/// so one fetched in ten minutes a year ago does not average near zero; now
/// for one still downloading (or never seen complete).
pub fn download_end(added: i64, completed: i64, now: i64) -> i64 {
    if completed > added {
        completed
    } else {
        now
    }
}

/// Go emits a float64 the way encoding/json does: an integral value prints
/// without a decimal point. serde_json would print 1.0 where Go prints 1, which
/// changes the bytes of every row.
pub fn num_json(value: f64) -> Value {
    num(value)
}

fn num(value: f64) -> Value {
    if value.fract() == 0.0 && value.is_finite() && value.abs() < 9.0e15 {
        Value::from(value as i64)
    } else {
        Value::from(value)
    }
}

/// The state the API reports, from the engine's raw state and the user's intent.
///
/// The engine says "paused" for anything halted, and cannot tell a scheduler
/// hold from a user pressing stop: the intent decides between "stopped" and
/// "queued". It does NOT override an engine that is moving bytes. The stop
/// sets the engine's pause flag synchronously and `state_str` reads that flag
/// first, so an engine still reporting downloading, seeding or checking for a
/// torrent the user stopped is not a tick late -- it is running. Folding that
/// into "stopped" (until 2026-10-15) hid a stopped torrent downloading 449 MB
/// from a private tracker behind a row that said "stopped". The engine's word
/// is shown, and `workers::enforce_queue` stops it and logs the mismatch.
/// An errored torrent the user stopped still reads "stopped", as before.
/// `derive_state` without the allocation.
///
/// Every value it can return is one of a fixed set, so the list pass -- which
/// runs this 300k times per request -- has no reason to build a String each
/// time. The owned version stays for the row builders, which need one anyway.
pub fn derive_state_static(raw: &'static str, user_stopped: bool) -> &'static str {
    match raw {
        "paused" | STATE_STOPPED | STATE_QUEUED | "" => {
            if user_stopped {
                STATE_STOPPED
            } else {
                STATE_QUEUED
            }
        }
        "error" if user_stopped => STATE_STOPPED,
        other => other,
    }
}

pub fn derive_state(raw: &str, user_stopped: bool) -> String {
    match raw {
        "paused" | STATE_STOPPED | STATE_QUEUED | "" => if user_stopped {
            STATE_STOPPED
        } else {
            STATE_QUEUED
        }
        .to_string(),
        "error" if user_stopped => STATE_STOPPED.to_string(),
        other => other.to_string(),
    }
}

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

/// A torrent's share ratio. The ONE definition: the row, the list's sort and
/// filter key, the qBittorrent shim, the detail panel and the workflow facts
/// all call this.
///
/// qBittorrent's rule (`TorrentImpl::realRatio`): when what was downloaded is
/// under 1% of what is held, the torrent is one we were handed whole -- a
/// cross-seed, our own upload, an import -- and what it uploaded is measured
/// against the bytes we hold instead. Otherwise uploaded / downloaded.
///
/// ⚠️ Why it exists (02/10/2026): two definitions coexisted. The UI divided
/// by the bytes held, the server by the bytes downloaded, so a cross-seed
/// (downloaded 0) showed 3.2 in the table while the sort, the filters and the
/// workflows all saw 0 -- a rule "ratio > 2" would never have matched the row
/// the operator was looking at.
///
/// Two deliberate differences from qBittorrent: nothing held and nothing
/// downloaded is 0 here, where qBittorrent answers 9999 ("infinite") when
/// something was uploaded anyway; and there is no 9999 cap.
pub fn share_ratio(uploaded: u64, downloaded: u64, total_done: u64) -> f64 {
    // Compared as floats, as qBittorrent does (`total_done * 0.01`): integer
    // division would round the 1% threshold down and disagree on small torrents.
    let download = if (downloaded as f64) < total_done as f64 * 0.01 {
        total_done
    } else {
        downloaded
    };
    if download > 0 {
        uploaded as f64 / download as f64
    } else {
        0.0
    }
}

/// `share_ratio` of a live torrent, for the callers that walk the catalogue.
///
/// `total_done` costs the picker lock on a torrent that is still downloading
/// (`torrent_core`), and a pass over a million torrents should not take it a
/// million times. It is only needed when downloaded is under 1% of what could
/// be held, and what is held is never more than `total_size` -- so above that
/// line the answer is uploaded / downloaded without asking.
pub fn torrent_ratio(t: &std::sync::Arc<typhon_engine::torrent::meta::TorrentState>) -> f64 {
    let (up, base) = ratio_parts(t);
    if base > 0 {
        up as f64 / base as f64
    } else {
        0.0
    }
}

/// The two halves of `torrent_ratio`: what was uploaded, and what it is
/// measured against (the bytes downloaded, or the bytes held when almost
/// nothing was downloaded). Summed over an engine, they give the engine's
/// ratio by the same rule as each row's.
pub fn ratio_parts(t: &std::sync::Arc<typhon_engine::torrent::meta::TorrentState>) -> (u64, u64) {
    use std::sync::atomic::Ordering;
    let up = t.total_uploaded.load(Ordering::Relaxed);
    let down = t.total_downloaded.load(Ordering::Relaxed);
    // Fast path without the picker lock: once downloaded reaches 1% of the
    // total size it is at least 1% of total_done too (done <= size), so
    // `share_ratio` would keep `down` as well -- the two already agree.
    if (down as f64) >= t.meta.total_size as f64 * 0.01 {
        return (up, down);
    }
    // Downloaded is tiny: measure against total_done by the SAME rule as
    // `share_ratio` (down < 1% of total_done), so a row's ratio never diverges
    // from `torrent_ratio` used by sort, filters, the shim and workflows.
    let total_done = typhon_engine::rpc::dispatch::torrent_core(t).total_done;
    if (down as f64) < total_done as f64 * 0.01 {
        (up, total_done)
    } else {
        (up, down)
    }
}

/// Project one engine torrent, plus what the store knows, into an API row.
///
/// The shape is a MAP, not a struct, and that is not a detail: encoding/json
/// sorts map keys, so the wire order is alphabetical, and a map has no
/// omitempty -- every key below is always present, `tags` and `content_folder`
/// included, as JSON null when they have no value. Building this from a struct
/// with omitempty produced a row missing eight keys and ordered differently,
/// which the bench caught against 486 real torrents.
///
/// The key set was read off a live 3.x answer rather than inferred from the Go
/// types: the engine publishes list_seeds, list_peers, total_done, is_announced
/// and active_time, and the front deliberately does not forward any of them.
pub fn build(engine: &Value, facts: &StoreFacts, agent: &str) -> Value {
    let raw_state = s(engine, "state");
    let state = derive_state(&raw_state, facts.user_paused);

    let progress = shown_progress(&raw_state, f(engine, "progress"));

    let total_download = i(engine, "total_download");
    let total_upload = i(engine, "total_upload");
    // Against the bytes held when next to nothing was downloaded, see
    // `share_ratio`. `total_done` is read and not published: the 3.x key set
    // below does not carry it.
    let ratio = share_ratio(
        total_upload.max(0) as u64,
        total_download.max(0) as u64,
        i(engine, "total_done").max(0) as u64,
    );

    let engine_save_path = s(engine, "save_path");
    let save_path = if facts.save_path.is_empty() {
        engine_save_path.clone()
    } else {
        facts.save_path.clone()
    };

    let added_time = facts.added_time_or(i(engine, "added_time"));
    let completed_time = facts.completed_time_or(i(engine, "completed_time"));

    let mut row = serde_json::Map::new();
    row.insert("added_time".into(), added_time.into());
    row.insert("agent".into(), agent.into());
    row.insert("category".into(), facts.category.clone().into());
    // A check waiting for its turn on the disk, not yet reading.
    row.insert(
        "check_queued".into(),
        engine
            .get("check_queued")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            .into(),
    );
    // Parked because its disk is not mounted: the pieces are kept, and the
    // park lifts by itself when the disk is back.
    row.insert(
        "files_absent".into(),
        engine
            .get("files_absent")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            .into(),
    );
    // How far a running recheck has got, 0..1, null when none is: its own
    // field, because `progress` keeps meaning what the torrent holds.
    row.insert(
        "checking_progress".into(),
        engine
            .get("checking_progress")
            .and_then(Value::as_f64)
            .map(num)
            .unwrap_or(Value::Null),
    );
    row.insert("completed_time".into(), completed_time.into());
    row.insert(
        "content_folder".into(),
        match facts.content_folder {
            Some(v) => Value::Bool(v),
            None => Value::Null,
        },
    );
    row.insert("download_rate".into(), i(engine, "download_rate").into());
    row.insert("engine_save_path".into(), engine_save_path.into());
    row.insert("info_hash".into(), s(engine, "info_hash").into());
    row.insert("injected_peers".into(), 0.into());
    row.insert("injection_hit".into(), false.into());
    row.insert("multi_file".into(), b(engine, "multi_file").into());
    row.insert("name".into(), s(engine, "name").into());
    row.insert("num_peers".into(), i(engine, "num_peers").into());
    // Not the engine's num_seeds: 3.x publishes the tracker's seed count here.
    row.insert("num_seeds".into(), i(engine, "list_seeds").into());
    row.insert("progress".into(), num(progress));
    row.insert("ratio".into(), num(ratio));
    row.insert("save_path".into(), save_path.into());
    // Barred from downloading by the user: serves what it holds, asks for
    // nothing. Its `state` says so too.
    row.insert("seed_only".into(), b(engine, "seed_only").into());
    row.insert(
        "seeding_time".into(),
        facts.seeding_time_under(i(engine, "seeding_time")).into(),
    );
    row.insert("state".into(), state.into());
    // Whether a tracker gave the two counts below: a 0 without it is unknown.
    row.insert("swarm_counted".into(), b(engine, "swarm_counted").into());
    row.insert("swarm_leechers".into(), i(engine, "list_peers").into());
    row.insert("swarm_seeds".into(), i(engine, "list_seeds").into());
    // The DHT's own estimate (BEP 33), beside the tracker figures and never in
    // them. Only when the engine has a fresh one: the key is absent otherwise,
    // so the rows of an engine without a DHT are what they were.
    for key in [
        "dht_swarm_seeds",
        "dht_swarm_leechers",
        "dht_swarm_saturated",
    ] {
        if let Some(v) = engine.get(key) {
            row.insert(key.into(), v.clone());
        }
    }
    row.insert(
        "tags".into(),
        if facts.tags.is_empty() {
            Value::Null
        } else {
            Value::Array(
                facts
                    .tags
                    .iter()
                    .map(|t| Value::String(t.clone()))
                    .collect(),
            )
        },
    );
    row.insert("torrent_error".into(), (raw_state == "error").into());
    row.insert("torrent_error_msg".into(), s(engine, "error_msg").into());
    row.insert("total_download".into(), total_download.into());
    row.insert("total_size".into(), i(engine, "total_size").into());
    // Bytes of the files not skipped: only on a torrent that lacks some it skips.
    if let Some(v) = engine.get("wanted_size") {
        row.insert("wanted_size".into(), v.clone());
    }
    row.insert("total_upload".into(), total_upload.into());
    row.insert("tracker_error".into(), b(engine, "tracker_error").into());
    row.insert(
        "tracker_error_msg".into(),
        s(engine, "tracker_error_msg").into(),
    );
    row.insert(
        "tracker_error_class".into(),
        s(engine, "tracker_error_class").into(),
    );
    // The class of that one message, as the `error_class` filter and its counts
    // read it. `tracker_error_class` is the verdict on every tracker instead.
    let message = s(engine, "tracker_error_msg");
    row.insert(
        "tracker_message_class".into(),
        crate::errclass::classify(&message).into(),
    );
    row.insert("tracker_host".into(), s(engine, "tracker_host").into());
    row.insert("upload_rate".into(), i(engine, "upload_rate").into());
    row.insert("uploader".into(), "".into());
    row.insert("user_paused".into(), facts.user_paused.into());
    Value::Object(row)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn halted_states_depend_on_intent() {
        assert_eq!(derive_state("paused", false), "queued");
        assert_eq!(derive_state("paused", true), "stopped");
        assert_eq!(derive_state("", false), "queued");
        // An engine moving bytes is shown as it is, whatever the intent: the
        // stop sets its pause flag at once, so this is a torrent that runs.
        assert_eq!(derive_state("seeding", true), "seeding");
        assert_eq!(derive_state("downloading", true), "downloading");
        assert_eq!(derive_state_static("downloading", true), "downloading");
        // A stopped torrent in error still reads stopped.
        assert_eq!(derive_state("error", true), "stopped");
        assert_eq!(derive_state("error", false), "error");
        assert_eq!(derive_state("seeding", false), "seeding");
    }

    #[test]
    fn seeding_is_reported_complete() {
        let row = build(
            &json!({"state": "seeding", "progress": 0.9997}),
            &StoreFacts::default(),
            "",
        );
        assert_eq!(row["progress"], json!(1));
    }

    // The bench caught this on 486 real torrents: reading completed_time from
    // the engine rather than the store is the obvious implementation and the
    // wrong one.
    #[test]
    fn the_store_wins_over_the_engine_for_dates_and_path() {
        let engine = json!({
            "added_time": 111, "completed_time": 222, "save_path": "/engine",
        });
        let facts = StoreFacts {
            added_time: 999,
            completed_time: 888,
            save_path: "/store".into(),
            ..Default::default()
        };
        let row = build(&engine, &facts, "");
        assert_eq!(row["added_time"], 999);
        assert_eq!(row["completed_time"], 888);
        assert_eq!(row["save_path"], "/store");
        assert_eq!(
            row["engine_save_path"], "/engine",
            "the engine path is still published"
        );

        // and the engine is the fallback when the store says nothing
        let row = build(&engine, &StoreFacts::default(), "");
        assert_eq!(row["added_time"], 111);
        assert_eq!(row["completed_time"], 222);
        assert_eq!(row["save_path"], "/engine");
    }

    #[test]
    fn ratio_is_zero_rather_than_infinite_without_downloads() {
        let row = build(
            &json!({"total_upload": 500, "total_download": 0}),
            &StoreFacts::default(),
            "",
        );
        assert_eq!(row["ratio"], json!(0));
        let row = build(
            &json!({"total_upload": 500, "total_download": 250}),
            &StoreFacts::default(),
            "",
        );
        assert_eq!(row["ratio"], json!(2));
    }

    // 02/10/2026: the table showed 3.2 for a cross-seed while the sort, the
    // filters and the workflows saw 0. A torrent we were handed whole is
    // measured against what it holds.
    #[test]
    fn a_cross_seed_is_measured_against_the_bytes_it_holds() {
        let n = 1_000_000;
        let row = build(
            &json!({"total_upload": 3 * n, "total_download": 0, "total_done": n}),
            &StoreFacts::default(),
            "",
        );
        assert_eq!(row["ratio"], json!(3));
        assert_eq!(share_ratio(3 * n as u64, 0, n as u64), 3.0);
    }

    #[test]
    fn a_normal_download_is_still_uploaded_over_downloaded() {
        // Downloaded more than it holds (wasted pieces, a re-check): the
        // download is the denominator, as before.
        assert_eq!(share_ratio(500, 250, 200), 2.0);
        // Downloaded exactly what it holds.
        assert_eq!(share_ratio(300, 100, 100), 3.0);
    }

    // A row's ratio (`ratio_parts`, hence `torrent_ratio`) and `share_ratio`
    // are one definition. The 1% line is against what is HELD, not against the
    // torrent's size: 6400 pieces of 16 KiB (about 100 MiB), 3 pieces held
    // (49152 bytes), 20000 downloaded. 20000 is over 1% of what is held, so
    // the ratio is up / downloaded; it is under 1% of the size, which once
    // sent it to up / held.
    #[test]
    fn a_row_ratio_uses_the_one_percent_line_of_the_bytes_held() {
        use std::sync::atomic::Ordering::Relaxed;
        use typhon_engine::torrent::meta::TorrentState;
        const PIECE: u64 = 16384;
        const PIECES: usize = 6400;
        let mut bytes = format!(
            "d4:infod6:lengthi{}e4:name1:t12:piece lengthi16384e6:pieces{}:",
            PIECE as usize * PIECES,
            PIECES * 20
        )
        .into_bytes();
        bytes.extend(vec![0xEFu8; PIECES * 20]);
        bytes.extend_from_slice(b"ee");
        let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(&bytes).unwrap();
        let t = std::sync::Arc::new(TorrentState::new(meta, "/tmp".into(), false));
        {
            let mut p = t.picker.get().unwrap().lock().unwrap();
            for i in 0..3 {
                p.set_have(i);
            }
        }
        let held = 3 * PIECE;
        t.total_uploaded.store(40_000, Relaxed);
        t.total_downloaded.store(20_000, Relaxed);
        let want = share_ratio(40_000, 20_000, held);
        assert_eq!(want, 2.0);
        assert_eq!(torrent_ratio(&t), want);
        assert_eq!(ratio_parts(&t), (40_000, 20_000));
        // Under 1% of what is held (100 of 49152): against the held bytes.
        t.total_downloaded.store(100, Relaxed);
        assert_eq!(ratio_parts(&t), (40_000, held));
        assert_eq!(torrent_ratio(&t), share_ratio(40_000, 100, held));
    }

    #[test]
    fn nothing_held_and_nothing_downloaded_is_zero() {
        assert_eq!(share_ratio(0, 0, 0), 0.0);
        assert_eq!(
            share_ratio(999, 0, 0),
            0.0,
            "qBittorrent says 9999 here; we say 0"
        );
    }

    // The 1% line, compared as qBittorrent compares it: in floats. 1 byte of
    // 150 held is under 1.5, so the held bytes are the denominator; integer
    // division (150 / 100 = 1) would have kept the 1 and answered 300.
    #[test]
    fn the_one_percent_line_is_not_rounded_down() {
        assert_eq!(share_ratio(300, 1, 150), 2.0);
        assert_eq!(
            share_ratio(300, 2, 150),
            150.0,
            "2 is past 1.5: downloaded wins"
        );
    }

    // The exact key set of a 3.x row, read off a live answer. Both halves
    // matter: a missing key breaks a client, and an extra one (the engine
    // publishes several the front hides) leaks internals the UI never showed.
    #[test]
    fn the_key_set_matches_a_live_3x_row() {
        let row = build(
            &json!({"info_hash": "abc", "name": "x"}),
            &StoreFacts::default(),
            "local-race",
        );
        let keys: Vec<&str> = row
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            vec![
                "added_time",
                "agent",
                "category",
                "check_queued",
                "checking_progress",
                "completed_time",
                "content_folder",
                "download_rate",
                "engine_save_path",
                "files_absent",
                "info_hash",
                "injected_peers",
                "injection_hit",
                "multi_file",
                "name",
                "num_peers",
                "num_seeds",
                "progress",
                "ratio",
                "save_path",
                "seed_only",
                "seeding_time",
                "state",
                "swarm_counted",
                "swarm_leechers",
                "swarm_seeds",
                "tags",
                "torrent_error",
                "torrent_error_msg",
                "total_download",
                "total_size",
                "total_upload",
                "tracker_error",
                "tracker_error_class",
                "tracker_error_msg",
                "tracker_host",
                "tracker_message_class",
                "upload_rate",
                "uploader",
                "user_paused",
            ]
        );
    }

    /// The filter counts a torrent by its message, so its row says the same.
    #[test]
    fn a_row_carries_the_class_of_its_tracker_message() {
        let class = |msg: &str| {
            let row = build(
                &json!({"tracker_error_msg": msg}),
                &StoreFacts::default(),
                "",
            );
            row["tracker_message_class"].clone()
        };
        assert_eq!(class(""), "");
        assert_eq!(class("tracker: Unregistered torrent"), "dead");
        assert_eq!(class("tracker: Invalid passkey"), "auth");
    }

    // Absent values are null, not omitted: a 3.x row always carries the key.
    #[test]
    fn unset_tags_and_content_folder_are_null() {
        let row = build(&json!({}), &StoreFacts::default(), "");
        assert_eq!(row["tags"], Value::Null);
        assert_eq!(row["content_folder"], Value::Null);
    }

    // encoding/json prints an integral float64 without a decimal point.
    #[test]
    fn integral_floats_print_as_integers() {
        assert_eq!(serde_json::to_string(&num(1.0)).unwrap(), "1");
        assert_eq!(serde_json::to_string(&num(17.5)).unwrap(), "17.5");
    }
}
