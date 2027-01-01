//! A torrent changing node: received stopped, piece by piece, then given the
//! history it had on the node it comes from.
//!
//! While it moves it is held (`TorrentManager::set_moving`): nothing starts it,
//! on either side, so no tracker ever sees it in two places.

use super::meta::TorrentState;
use super::piece_picker::DownloadOrder;
use super::{InfoHash, TorrentManager};
use std::sync::atomic::Ordering;

/// What a torrent brings from the node it leaves.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct History {
    pub uploaded: u64,
    pub downloaded: u64,
    /// Unix seconds, 0 for "not known": what the torrent has here stays.
    pub added_time: i64,
    pub completed_time: i64,
    pub seed_secs: i64,
}

/// What was set on it, as the node it leaves had it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Setup {
    pub up_limit: u64,
    pub down_limit: u64,
    pub order: DownloadOrder,
    /// Empty: those of the .torrent.
    pub trackers: Vec<Vec<String>>,
    pub seed_only: bool,
}

/// Why a piece sent by another node was not kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PieceRefused {
    /// The torrent is not here, or is not being received.
    Gone,
    /// Its files are being checked: what it holds is about to change.
    Checking,
    /// No such piece, or not its length.
    Invalid,
    /// The bytes do not match the .torrent.
    Damaged,
    Disk(String),
}

impl TorrentState {
    /// True while the torrent changes node: it does not start.
    pub fn is_moving(&self) -> bool {
        self.live_trackers.link().is_some_and(|l| {
            l.moving_n.load(Ordering::Acquire) > 0 && l.moving.contains(&self.info_hash)
        })
    }

    /// The pieces held, one bit each, first piece in the high bit.
    pub fn held_bitfield(&self) -> Vec<u8> {
        match self.picker.get() {
            Some(p) => p
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .export_bitfield(),
            None => super::full_bitfield(self.meta.num_pieces()),
        }
    }

    /// A check or a proof of its files is asked or under way.
    pub fn is_being_checked(&self) -> bool {
        self.rechecking.load(Ordering::SeqCst) || self.proof_held()
    }
}

impl TorrentManager {
    /// Hold a torrent while it changes node, or let it go. The torrent need not
    /// be loaded: at a start the holds come before anything can run.
    pub fn set_moving(&self, info_hash: &InfoHash, on: bool) {
        if on {
            if self.link.moving.insert(*info_hash) {
                self.link.moving_n.fetch_add(1, Ordering::AcqRel);
            }
        } else if self.link.moving.remove(info_hash).is_some() {
            self.link.moving_n.fetch_sub(1, Ordering::AcqRel);
        }
        self.link.dirty.store(true, Ordering::Release);
    }

    /// Write the record of a torrent now, its data on disk first.
    pub fn persist_now(&self, info_hash: &InfoHash) -> Result<(), String> {
        self.try_persist_live(info_hash)
    }

    /// Keep a piece another node sent, once it matches the .torrent. Nothing is
    /// counted as downloaded: no peer sent it.
    pub async fn receive_piece(
        &self,
        info_hash: &InfoHash,
        index: u32,
        data: Vec<u8>,
    ) -> Result<(), PieceRefused> {
        let t = self.get(info_hash).ok_or(PieceRefused::Gone)?;
        let moving = t.is_moving() && t.is_paused.load(Ordering::Relaxed);
        let Some(picker) = t.picker.get().filter(|_| moving) else {
            return Err(PieceRefused::Gone);
        };
        if t.is_being_checked() {
            return Err(PieceRefused::Checking);
        }
        if index >= t.meta.num_pieces() || data.len() as u64 != t.meta.piece_size(index) as u64 {
            return Err(PieceRefused::Invalid);
        }
        let held = |p: &std::sync::Mutex<super::piece_picker::PiecePicker>| {
            p.lock().unwrap_or_else(|e| e.into_inner()).has_piece(index)
        };
        if held(picker) {
            return Ok(());
        }
        match self.disk.write_piece(&t, index, data).await {
            Ok(true) => {
                let whole = {
                    let mut p = picker.lock().unwrap_or_else(|e| e.into_inner());
                    p.set_have(index);
                    p.is_complete()
                };
                if whole {
                    t.release_piece_hashes();
                }
                t.note_status_changed();
                Ok(())
            }
            Ok(false) => Err(PieceRefused::Damaged),
            Err(e) if e == crate::disk::LEFT => Err(PieceRefused::Gone),
            Err(e) => Err(PieceRefused::Disk(e)),
        }
    }

    /// Give a torrent still held the history and the settings it had on the
    /// node it leaves, and write them down. Doing it twice changes nothing.
    pub fn take_over(
        &self,
        info_hash: &InfoHash,
        history: Option<&History>,
        setup: &Setup,
    ) -> Result<(), String> {
        let t = self.get(info_hash).ok_or("torrent not found")?;
        if let Some(h) = history {
            t.restore_lifetime(h.uploaded, h.downloaded);
            t.seed_secs.store(h.seed_secs, Ordering::Relaxed);
            set_dates(&t, h);
        }
        t.begin_announce_session();
        t.set_rate_limits(Some(setup.up_limit), Some(setup.down_limit));
        t.set_download_order(setup.order.clone());
        if !setup.trackers.is_empty() && *t.live_trackers.read() != setup.trackers {
            *t.live_trackers.write() = setup.trackers.clone();
        }
        t.seed_only.store(setup.seed_only, Ordering::SeqCst);
        t.note_status_changed();
        self.try_persist_live(info_hash)
    }

    /// Add to a torrent that already runs here the history it had on the node
    /// it leaves. What its trackers are told of this session does not move.
    pub fn add_history(&self, info_hash: &InfoHash, h: &History) -> Result<(), String> {
        let t = self.get(info_hash).ok_or("torrent not found")?;
        // The marks first: read in between, a session or a tick is short for an
        // instant, never long by the whole history.
        for (total, marks, n) in [
            (
                &t.total_uploaded,
                [&t.session_base_up, &t.last_counted_up],
                h.uploaded,
            ),
            (
                &t.total_downloaded,
                [&t.session_base_down, &t.last_counted_down],
                h.downloaded,
            ),
        ] {
            for mark in marks {
                mark.fetch_add(n, Ordering::SeqCst);
            }
            total.fetch_add(n, Ordering::SeqCst);
        }
        t.seed_secs.fetch_add(h.seed_secs, Ordering::Relaxed);
        set_dates(&t, h);
        t.note_status_changed();
        self.try_persist_live(info_hash)
    }
}

fn set_dates(t: &TorrentState, h: &History) {
    if h.added_time > 0 {
        t.added_time.store(h.added_time, Ordering::Relaxed);
    }
    if h.completed_time > 0 {
        t.completed_time.store(h.completed_time, Ordering::Relaxed);
    }
}
