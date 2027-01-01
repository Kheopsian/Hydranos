//! How a torrent reads out as JSON, and the host a tracker URL names: the
//! helpers the daemon shares across its routes, its rules and its stats.
//!
//! The name is a leftover. These used to back the verbs of a JSON-RPC socket
//! served by a standalone engine binary; that binary and its socket are gone,
//! and what the daemon still calls stayed here.

use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use crate::torrent::hex_encode;
use crate::torrent::meta::TorrentStatus;

/// The subset the scheduling loops read. Field names and values match
/// `torrent_to_json` exactly -- both derive them from `torrent_core`, so a
/// change to how state or progress is computed cannot make the two disagree.
pub fn torrent_to_json_slim(t: &Arc<crate::torrent::meta::TorrentState>) -> Value {
    let c = torrent_core(t);
    json!({
        "info_hash": hex_encode(&t.info_hash),
        "state": c.state,
        "progress": c.progress,
        "total_size": t.meta.total_size,
        "total_done": c.total_done,
        "download_rate": t.download_rate.get(),
        "is_paused": c.is_paused,
        "is_finished": c.progress >= 1.0,
    })
}

/// State, progress and bytes-done, shared by the full and slim projections so
/// they cannot drift apart.
pub struct TorrentCore {
    pub state: &'static str,
    pub progress: f64,
    /// Pieces the engine counts as held. `progress` is this over the pieces
    /// in all, unless files are skipped: it then counts the wanted ones only.
    pub num_have: u32,
    pub total_done: u64,
    pub is_paused: bool,
    pub status_u8: u8,
}

/// The state string, from the two flags that decide it.
///
/// Split out of `torrent_core` so a caller that wants only the state does not
/// pay for the progress it also computes -- `torrent_core` takes the picker
/// lock, and a workflow pass asking 300 000 torrents what state they are in
/// would take it 300 000 times. One definition either way: two places deciding
/// separately what "paused" means is how a view starts contradicting another.
///
/// `rechecking` outranks everything: a torrent being verified is read as such
/// whether it is running or stopped. A stopped one keeps its `Stopped` status
/// and its pause flag (nothing in the engine may take the check for a start);
/// only what is shown changes, and it goes back by itself when the check ends.
pub fn state_str(status_u8: u8, is_paused: bool, rechecking: bool) -> &'static str {
    if rechecking {
        "checking_files"
    } else if status_u8 == TorrentStatus::Error as u8 {
        "error"
    } else if is_paused {
        "paused"
    } else {
        match status_u8 {
            0 => "stopped",
            1 => "checking_files",
            2 => "downloading",
            3 => "seeding",
            4 => "error",
            _ => "unknown",
        }
    }
}

/// `state_str` for a torrent: an incomplete one barred from downloading
/// (`TorrentState::seed_only`) is not "downloading" to anybody who reads the
/// state, whatever status it keeps inside. It reads `seed_only`: a client that
/// takes "downloading" for a transfer under way, or "seeding" for a finished
/// file, would be told something false either way.
pub fn state_of(
    t: &crate::torrent::meta::TorrentState,
    status_u8: u8,
    is_paused: bool,
    rechecking: bool,
) -> &'static str {
    match state_str(status_u8, is_paused, rechecking) {
        // Every file that is not skipped is held: it seeds what it holds.
        "downloading" if t.selection_done() => "seeding",
        "downloading" if t.is_seed_only() => "seed_only",
        other => other,
    }
}

/// How many pieces the engine counts as held, and out of how many.
///
/// The detail panel's `pieces_have` / `pieces_total`. It is `torrent_core`'s
/// own count, not a second walk of the picker with its own rules, so the panel
/// cannot say 80 % in `progress` and something else here. Costs one picker
/// scan: for the panel of ONE torrent, never for the catalogue listing.
pub fn pieces_held(t: &Arc<crate::torrent::meta::TorrentState>) -> (u32, u32) {
    (torrent_core(t).num_have, t.meta.num_pieces())
}

/// The bytes `num_have` pieces hold: full pieces, but the last one, when it
/// is among them, only as long as what is left of the torrent after the
/// others.
fn bytes_held(num_have: u32, last_held: bool, piece_length: u64, total_size: u64) -> u64 {
    let full = num_have as u64 * piece_length;
    let short = match total_size % piece_length.max(1) {
        r if last_held && r > 0 => piece_length - r,
        _ => 0,
    };
    full.saturating_sub(short).min(total_size)
}

pub fn torrent_core(t: &Arc<crate::torrent::meta::TorrentState>) -> TorrentCore {
    let status_u8 = t.status.load(Ordering::Relaxed);
    let is_paused = t.is_paused.load(Ordering::Relaxed);
    // A torrent held for proof is read as checking too: it is stopped at 0 %
    // only until its files are in place, and a client that sees "stopped"
    // would verify it over a folder not yet there.
    let rechecking = t.rechecking.load(Ordering::Relaxed) || t.held_for_proof();
    let state = state_of(t, status_u8, is_paused, rechecking);
    // Real progress from picker's have count (was a 0.0/1.0 placeholder).
    // Whether the last piece, shorter than the others, is among those held.
    let mut last_held = false;
    let (num_have, progress) = if status_u8 == TorrentStatus::Seeding as u8 {
        (t.meta.num_pieces(), 1.0_f64)
    } else if let Some(picker) = t.picker.get() {
        let total = t.meta.num_pieces();
        let (n, last, (held, wanted)) = {
            let p = picker.lock().unwrap();
            (
                p.num_have(),
                total > 0 && p.has_piece(total - 1),
                p.wanted_progress(),
            )
        };
        last_held = last;
        let p = if wanted > 0 {
            held as f64 / wanted as f64
        } else {
            0.0
        };
        (n, p)
    } else {
        // No picker = added in seed_mode = its data is trusted whole (that is
        // what makes 100k seeders cheap). Stopped before it ever ran it still
        // holds the files, so report it complete instead of a bogus 0 % --
        // start_torrent draws the same conclusion from the same fact.
        (t.meta.num_pieces(), 1.0)
    };
    // Exact: every piece held is a full piece but the last, which is shorter.
    // It was counted full, so a torrent missing one piece in the middle could
    // read as holding all of its bytes.
    let total_done: u64 = if num_have >= t.meta.num_pieces() {
        t.meta.total_size
    } else {
        bytes_held(
            num_have,
            last_held,
            t.meta.piece_length as u64,
            t.meta.total_size,
        )
    };
    TorrentCore {
        state,
        progress,
        num_have,
        total_done,
        is_paused,
        status_u8,
    }
}

/// Bytes of the files not skipped, while the torrent lacks some it skips.
pub fn wanted_size_of(
    t: &Arc<crate::torrent::meta::TorrentState>,
    core: &TorrentCore,
) -> Option<u64> {
    (core.num_have < t.meta.num_pieces())
        .then(|| t.wanted_size())
        .flatten()
}

/// The live peer table for one torrent: one row per connected peer, carrying
/// the flags that say what each connection is actually doing.
///
/// Split out of `get_peers` so the HTTP layer can serve it too. 4.0.0 left the
/// detail panel's `"peers"` hard-coded to `[]` and wired no route to this code,
/// so the one instrument that separates "the peer is interested and we are
/// choking it" from "the peer is a seed with nothing to ask for" did not exist
/// on a running node. The upload collapse of 2026-09-08 was diagnosed blind for
/// want of it: 87% of inbound peers received under 10 KB and never requested a
/// block, and nothing on the node could say why.
pub fn peers_json(t: &Arc<crate::torrent::meta::TorrentState>) -> Value {
    let now = std::time::SystemTime::now();
    let total_pieces = t.meta.num_pieces();
    // A snapshot, called on demand when the user opens the peer panel.
    let peers: Vec<Value> = t
        .peers
        .snapshot()
        .iter()
        .map(|p| {
            let dur = now
                .duration_since(p.connected_at)
                .unwrap_or_default()
                .as_secs();
            let interested = p.interested.load(Ordering::Relaxed);
            let choked = p.choked.load(Ordering::Relaxed);
            let peer_choking = p.peer_choking.load(Ordering::Relaxed);
            let am_interested = p.am_interested.load(Ordering::Relaxed);
            let is_seed = p.is_seed.load(Ordering::Relaxed);
            let num_pieces = p.num_pieces_have.load(Ordering::Relaxed);
            let mut flags = String::new();
            if interested {
                flags.push('i');
            }
            if !choked {
                flags.push('U');
            }
            if p.is_encrypted {
                flags.push('E');
            }
            if p.fast_ext {
                flags.push('F');
            }
            if is_seed {
                flags.push('S');
            }
            // qBittorrent's letters for the download direction: `d` = we want
            // data and the peer will not send it, `D` = we want it and it is
            // flowing. (`u`/`U` are the upload side; ours keep their older
            // meaning, see `i` and `U` above.)
            if am_interested {
                flags.push(if peer_choking { 'd' } else { 'D' });
            }
            let progress = if total_pieces > 0 {
                num_pieces as f64 / total_pieces as f64
            } else {
                0.0
            };
            // Sample the rates here rather than from a background tick: this call
            // only happens while someone is looking at the peer panel, so the delta
            // lands over the caller's own polling interval and costs nothing the
            // rest of the time. The first sample for a freshly connected peer
            // reports 0 by design — RateTracker seeds its reference point before it
            // will emit anything, which is what stops a peer that arrives with a
            // resumed byte count from reporting an absurd one-off spike.
            let dl_total = p.total_downloaded.load(Ordering::Relaxed);
            let ul_total = p.total_uploaded.load(Ordering::Relaxed);
            p.dl_rate.update(dl_total);
            p.ul_rate.update(ul_total);
            json!({
                "ip": p.addr.ip().to_string(),
                "port": p.addr.port(),
                "client": p.client,
                "dl_rate": p.dl_rate.get(),
                "ul_rate": p.ul_rate.get(),
                "total_download": dl_total,
                "total_upload": ul_total,
                "progress": progress,
                "flags": flags,
                // The two directions `flags` did not say: the peer chokes us,
                // we want its pieces, and what is on the wire to it.
                "peer_choking": peer_choking,
                "am_interested": am_interested,
                "requests_in_flight": p.requests_in_flight.load(Ordering::Relaxed),
                "num_pieces": num_pieces,
                "connection_duration": dur,
            })
        })
        .collect();
    Value::Array(peers)
}

/// tracker_host_of extracts the bare host from a tracker announce URL, e.g.
/// "https://tracker.example/announce/KEY" -> "tracker.example". Lets the list
/// view label each torrent with its (static) tracker without a per-torrent call.
pub fn tracker_host_of(url: &str) -> String {
    tracker_host_str(url).to_string()
}

/// `tracker_host_of` without the copy, for loops over the whole catalogue that
/// only look the host up.
pub fn tracker_host_str(url: &str) -> &str {
    let s = url.split("://").nth(1).unwrap_or(url);
    s.split(['/', ':']).next().unwrap_or("")
}

/// How far the running recheck has got, 0..1; `None` when none is running.
///
/// Not `progress`: that is what the torrent holds and stays so until the
/// verdict lands (the *arr read it), whereas this only says how much of the
/// disk the check has read.
pub fn checking_progress(t: &Arc<crate::torrent::meta::TorrentState>) -> Option<f64> {
    if !t.rechecking.load(Ordering::SeqCst) {
        return None;
    }
    // Over the pieces the check reads: a check of one file is done when that
    // file's pieces are.
    let total = t
        .recheck_scope()
        .map_or(t.meta.num_pieces(), |s| s.end - s.start);
    let done = t.recheck_done.load(Ordering::SeqCst);
    Some(if total == 0 {
        0.0
    } else {
        (done as f64 / total as f64).min(1.0)
    })
}

pub fn torrent_to_json(t: &Arc<crate::torrent::meta::TorrentState>) -> Value {
    // Shared with the slim projection so the two cannot disagree on what a
    // torrent's state or progress is.
    let core = torrent_core(t);
    let is_paused = core.is_paused;
    let state = core.state;
    let progress = core.progress;
    let total_done = core.total_done;

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let active_time = (now - t.added_time).max(0);
    let completed = t.completed_time.load(Ordering::Relaxed);
    // The ACCUMULATED seed time, not the age of the completion. Those two used
    // to be the same expression here, which meant a torrent completed 50 hours
    // ago and stopped for 40 of them reported 50 hours of seeding. A minimum
    // seed obligation measured against that is satisfied early, and early is
    // the direction that costs a hit-and-run.
    let seeding_time = t.seed_time_now(now);
    let current_tracker = t
        .current_tracker
        .lock()
        .ok()
        .and_then(|s| s.as_deref().map(str::to_string))
        .unwrap_or_default();
    let scrape_seeders = t.scrape_seeders.load(Ordering::Relaxed);
    let scrape_leechers = t.scrape_leechers.load(Ordering::Relaxed);
    let announce_ok = t.last_announce_ok.load(Ordering::Relaxed);
    let tracker_error = t
        .last_announce_error
        .lock()
        .map(|s| s.clone())
        .unwrap_or_default();
    let tracker_host = t
        .live_trackers
        .read()
        .iter()
        .flatten()
        .next()
        .map(|u| tracker_host_of(u))
        .unwrap_or_default();
    let error_msg = t.error_msg.lock().map(|g| g.clone()).unwrap_or_default();

    let mut row = json!({
        "info_hash": hex_encode(&t.info_hash),
        "name": t.meta.content_name(),
        "state": state,
        "progress": progress,
        "checking_progress": checking_progress(t),
        // Under a check that is still waiting for its turn on the disk, not
        // reading: shown "Waiting for check" rather than "Checking 0 %".
        "check_queued": state == "checking_files" && t.waiting_for_check(),
        // Parked because its files are absent as a whole (a disk not
        // mounted): qBittorrent's `missingFiles`, not a plain error.
        "files_absent": t.files_absent.load(Ordering::Relaxed),
        "total_size": t.meta.total_size,
        "multi_file": t.meta.multi_file,
        "total_done": total_done,
        "total_upload": t.total_uploaded.load(Ordering::Relaxed),
        "total_download": t.total_downloaded.load(Ordering::Relaxed),
        "upload_rate": t.upload_rate.get(),
        "download_rate": t.download_rate.get(),
        "num_peers": t.peers_connected.load(Ordering::Relaxed),
        "num_seeds": scrape_seeders,
        "list_seeds": scrape_seeders,
        "list_peers": scrape_leechers,
        "save_path": t.save_path.read().to_string_lossy(),
        "added_time": t.added_time,
        "completed_time": completed,
        "num_pieces": t.meta.num_pieces(),
        "piece_length": t.meta.piece_length,
        "seeding_time": seeding_time,
        "active_time": active_time,
        "current_tracker": current_tracker,
        "tracker_host": tracker_host,
        "is_paused": is_paused,
        "seed_only": t.is_seed_only(),
        "is_finished": progress >= 1.0,
        "is_seeding": state == "seeding",
        "is_announced": announce_ok,
        "tracker_error": !tracker_error.is_empty(),
        "tracker_error_msg": tracker_error,
        "tracker_error_class": t.tracker_error_class(),
        "error_msg": error_msg,
        // Whether a tracker has answered with a count: without it, the 0 of
        // `list_seeds` and `list_peers` is "not known", not "nobody".
        "swarm_counted": t.scrape_known.load(Ordering::Relaxed),
    });
    // Only while skipped files are lacking: what `progress` is a share of.
    if let Some(wanted) = wanted_size_of(t, &core) {
        row["wanted_size"] = wanted.into();
    }
    dht_swarm_into(&mut row, t, std::time::Instant::now());
    row
}

/// Add the DHT's estimate of this torrent's swarm (BEP 33), when there is a
/// fresh one: `dht_swarm_seeds`, `dht_swarm_leechers`, `dht_swarm_saturated`.
/// Keys of their own, display only: `num_seeds`, `list_seeds` and `list_peers` stay the
/// trackers' figures, and a torrent without an estimate (every one on an
/// engine without a DHT) carries none of these keys, so a list of a million
/// rows grows by nothing.
pub fn dht_swarm_into(
    row: &mut Value,
    t: &crate::torrent::meta::TorrentState,
    now: std::time::Instant,
) {
    let Some(e) = t.dht_swarm(now) else {
        return;
    };
    if let Some(o) = row.as_object_mut() {
        o.insert("dht_swarm_seeds".into(), e.seeds.into());
        o.insert("dht_swarm_leechers".into(), e.leechers.into());
        o.insert("dht_swarm_saturated".into(), e.saturated.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ⭐ The last piece is shorter than the others. Counted full, a FLAC
    /// album missing one piece in the middle (2 005 of 2 006 held, 64 KiB
    /// pieces, last piece 6 178 bytes) read as holding nearly every byte.
    #[test]
    fn the_bytes_held_count_the_short_last_piece_as_what_it_is() {
        let (plen, size) = (65_536u64, 131_405_858u64);
        let last = size - 2005 * plen;
        assert_eq!(last, 6_178);
        assert_eq!(
            bytes_held(2005, true, plen, size),
            size - plen,
            "one full piece missing"
        );
        assert_eq!(
            bytes_held(2005, false, plen, size),
            2005 * plen,
            "the short one missing"
        );
        assert_eq!(bytes_held(2006, true, plen, size), size, "all of it");
        assert_eq!(bytes_held(0, false, plen, size), 0);
        assert_eq!(
            bytes_held(2, true, 16_384, 32_768),
            32_768,
            "no short piece at all"
        );
    }

    /// `tracker_host_of` is what keys every per-tracker counter and the
    /// breaker; getting it wrong splits one tracker into several.
    #[test]
    fn the_tracker_host_is_the_host_and_nothing_else() {
        assert_eq!(
            tracker_host_of("https://tracker.example/announce"),
            "tracker.example"
        );
        assert_eq!(
            tracker_host_of("http://tracker.example:8080/x"),
            "tracker.example"
        );
        assert_eq!(
            tracker_host_of("udp://tracker.example:1337"),
            "tracker.example"
        );
        assert_eq!(
            tracker_host_of("tracker.example/announce"),
            "tracker.example"
        );
        assert_eq!(tracker_host_of(""), "");
    }
}
