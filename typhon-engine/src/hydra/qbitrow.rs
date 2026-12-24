//! The torrent row as qBittorrent clients expect it.
//!
//! This is the single most consequential conversion in the shim. Sonarr,
//! Radarr, cross-seed and autobrr all poll /api/v2/torrents/info and act on
//! what it says, and none of them reports a mismatch: a wrong state makes an
//! import wait forever, a wrong content_path makes cross-seed link into a
//! directory that does not exist.
//!
//! Ported from hydraToQbitTorrent + hydraStateToQbit.

use serde_json::Value;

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

/// Convert one native row into the qBittorrent shape.
///
/// `engine_name` is the fallback category: a torrent with no category of its
/// own is reported under its engine, because *arr refuses to import a torrent
/// whose category it does not recognise.
pub fn build(native: &Value, engine_name: &str, now: i64) -> Value {
    let progress = f(native, "progress");
    let download_rate = i(native, "download_rate");
    let upload_rate = i(native, "upload_rate");
    let state = match state_to_qbit(
        &s(native, "state"),
        progress,
        upload_rate,
        download_rate,
        b(native, "user_paused"),
    ) {
        // Parked because its disk is not mounted: what qBittorrent reports
        // for the same case, and what the *arrs show as missing files rather
        // than a failure.
        "error" if b(native, "files_absent") => "missingFiles",
        other => other,
    };

    let total_size = i(native, "total_size");
    // qBittorrent's `size`, `completed` and `amount_left` leave out the files
    // that are not downloaded, as `progress` does; `total_size` does not.
    let size = native
        .get("wanted_size")
        .and_then(Value::as_i64)
        .unwrap_or(total_size);
    // The real lifetime figures. 3.x read "total_downloaded" / "total_uploaded"
    // off a native row that carries "total_download" / "total_upload", so
    // every qBittorrent client saw uploaded = 0 and ratio = 0 for the whole
    // library (measured on 486 torrents whose true ratio was 4.2). 4.x kept
    // the zeros on purpose so an upgrade would change no client's behaviour;
    // 4.4 publishes the truth, on the maintainer's call and with a changelog
    // note, because *arr seeding goals and autobrr's ratio rules act on it.
    let mut downloaded = i(native, "total_download");
    let uploaded = i(native, "total_upload");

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

    let added_on = match i(native, "added_time") {
        0 => now,
        value => value,
    };

    let category = match s(native, "category") {
        c if c.is_empty() => engine_name.to_string(),
        c => c,
    };

    // save_path is the ENGINE's directory and name is the torrent's own, so
    // that content_path is the two joined. Deriving the name from the save path
    // instead yields the parent folder for a single-file torrent, and every
    // cross-seed link built from the listing then points at the wrong place.
    let name = s(native, "name");
    let save_path = match s(native, "engine_save_path") {
        p if p.is_empty() => s(native, "save_path"),
        p => p,
    };
    let content_path = if save_path.is_empty() {
        name.clone()
    } else {
        format!("{}/{}", save_path.trim_end_matches('/'), name)
    };

    let tags = native
        .get("tags")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default();

    serde_json::json!({
        "hash": s(native, "info_hash"),
        "name": name,
        "state": state,
        "progress": crate::row::num_json(progress),
        "size": size,
        "total_size": total_size,
        "dlspeed": download_rate,
        "upspeed": upload_rate,
        "num_seeds": i(native, "num_seeds"),
        "num_leechs": i(native, "num_peers"),
        "num_complete": i(native, "num_seeds"),
        // The tracker's leechers, as num_complete is its seeders: qBittorrent's
        // swarm totals. Was the connected peers, which made a swarm of 7
        // leechers read 0 on any torrent with no connection open.
        "num_incomplete": i(native, "swarm_leechers"),
        "ratio": crate::row::num_json(ratio),
        "seeding_time": i(native, "seeding_time"),
        // This torrent's own caps, bytes/s, -1 = none (qBittorrent's
        // spelling). The listing fills them from the engine; a row built
        // without one reports none.
        "up_limit": -1,
        "dl_limit": -1,
        "eta": eta,
        "added_on": added_on,
        "completion_on": i(native, "completed_time"),
        "category": category,
        "tags": tags,
        "save_path": save_path,
        "content_path": content_path,
        "downloaded": downloaded,
        "uploaded": uploaded,
        "amount_left": amount_left,
        "completed": completed,
        "seen_complete": 0,
        "priority": 0,
        "seq_dl": false,
        "f_l_piece_prio": false,
        "auto_tmm": false,
        "super_seeding": false,
        "force_start": false,
        "magnet_uri": "",
        "time_active": now - added_on,
        "tracker": s(native, "tracker"),
        "availability": crate::row::num_json(f(native, "availability")),
    })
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
