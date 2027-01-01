//! Peer session loop — runs after the BT handshake has succeeded.
//!
//! Shared by both the incoming (`peer::handle_incoming`) and outgoing
//! (`tracker::dial_peer`) paths. The caller is responsible for:
//!   * negotiating the handshake (MSE or plaintext)
//!   * extracting the remote peer_id and the fast/lt_ext bits
//!
//! This function then:
//!   * wires a `PeerStats` + `PeerGuard` (RAII registration in the torrent)
//!   * sends the initial Bitfield/HaveAll then Unchoke (the choking engine
//!     may re-choke later via `choking_gen`)
//!   * runs the bidirectional message loop until the peer disconnects

/// A peer that sends us nothing for this long is dropped.
///
/// Note this now actually fires on downloading sessions. It could not before:
/// the deadline was rebuilt on every turn of the loop, and the 10s choke tick
/// Do we hold every piece of this torrent right now?
///
/// Read live rather than reusing the `is_seeding` snapshot taken when the
/// session opened: a torrent that completed since then is a seeder too, and
/// keeping its useless connections is exactly what we are trying to stop.
/// Whether a peer may hand us other peers on this torrent -- PEX, or a BEP 55
/// `connect` naming somebody to dial.
///
/// ⭐ BEP 27: a private torrent takes peers from its tracker and from nowhere
/// else. Not advertising `ut_pex` / `ut_holepunch` in our handshake is not
/// enough, because nothing stops a peer from SENDING the message anyway, and
/// a `connect` was acted on -- we dialled an address a peer chose, on a
/// torrent whose tracker is the only permitted source. The guard sits on what
/// we RECEIVE, where the leak actually is.
pub fn peer_sources_allowed(torrent: &crate::torrent::meta::TorrentState) -> bool {
    torrent.meta.allows_peer_discovery() && torrent.policy().pex()
}

/// Who a peer could be told about over PEX: the other peers of this torrent
/// we know how to reach.
///
/// A peer we dialled is named by the address we reached it on. One that came
/// in only has the port it claims, so each such host is named once however
/// many ports its connections claim. What we would not dial if told
/// (`is_plausible_peer`) is not passed on, and a local-network address is only
/// told to a peer that is on the local network itself.
fn pex_swarm(torrent: &TorrentState, to: &Arc<PeerStats>) -> std::collections::HashSet<SocketAddr> {
    let recipient_is_local = crate::webseed::is_internal_ip(to.addr.ip());
    let worth_telling = |a: &SocketAddr| {
        extension::is_plausible_peer(a)
            && (recipient_is_local || !crate::webseed::is_internal_ip(a.ip()))
    };
    let mut reached = std::collections::HashSet::new();
    let mut claimed = std::collections::HashMap::new();
    torrent.peers.for_each(|p| {
        if Arc::ptr_eq(p, to) {
            return;
        }
        if p.outbound {
            if worth_telling(&p.addr) {
                reached.insert(p.addr);
            }
        } else if let Some(a) = p.listen_addr().filter(|a| worth_telling(a)) {
            let port = claimed.entry(a.ip()).or_insert(a.port());
            *port = (*port).min(a.port());
        }
    });
    for (ip, port) in claimed {
        if !reached.iter().any(|a: &SocketAddr| a.ip() == ip) {
            reached.insert(SocketAddr::new(ip, port));
        }
    }
    reached
}

fn we_are_complete(t: &std::sync::Arc<crate::torrent::meta::TorrentState>) -> bool {
    t.status.load(Ordering::Relaxed) == TorrentStatus::Seeding as u8
}

/// Does this frame count as the peer being alive, for the idle timeout?
///
/// Everything except a keep-alive. BEP 3 has a client send one every ~2 min to
/// hold a connection open, which is well inside the idle timeout; treating
/// it as activity made the deadline unreachable and every peer immortal. The
/// timeout exists to drop peers that do nothing, and a peer whose entire
/// contribution is "still here" is doing nothing.
///
/// The one exception is a peer the choker holds: interested, and choked by
/// us while it waits for its turn. Keep-alives are all such a peer has to
/// say, and it is not idle -- we are the ones making it wait. Dropping it
/// after `peer_timeout` would cut it off before its turn came round.
///
/// Split out of the loop so the rule can be tested without standing up a
/// session, and so restoring the bug means deleting a test.
fn pushes_idle_deadline(m: &Message, held_by_choker: bool) -> bool {
    held_by_choker || !matches!(m, Message::KeepAlive)
}

/// Is this peer waiting on the choker: interested in us, and choked by us?
fn held_by_choker(stats: &crate::torrent::meta::PeerStats) -> bool {
    stats.interested.load(Ordering::Relaxed) && stats.choked.load(Ordering::Relaxed)
}

/// turned the loop, so a non-seeding session reset its own 300s timeout every
/// 10 seconds and never hit it. Seeding sessions are unaffected -- their choke
/// arm is disabled, so only peer traffic ever turned their loop.
///
/// The length is the engine's `peer_timeout`. It was a constant 300 s while
/// the config key was read by nobody; it is now read on every reset, so a new
/// value reaches the connections already open.
fn peer_idle_timeout(torrent: &TorrentState) -> Duration {
    torrent.policy().idle_timeout()
}
/// Granularity for pushing out the idle deadline.
///
/// Resetting a `tokio::time::Sleep` removes and re-inserts an entry in the
/// timer wheel behind a sharded mutex. Doing it per inbound message meant
/// ~39k wheel operations per second at 640 MB/s of download -- visible as
/// `Sleep::poll` plus `parking_lot::lock_slow` in a profile. The deadline
/// guards a 300 s idle timeout, so moving it at most once per second is
/// indistinguishable in behaviour and drops the wheel traffic by ~4 orders
/// of magnitude on a busy peer.
const DEADLINE_GRANULARITY: Duration = Duration::from_secs(1);
/// Cadence at which a downloading session wakes to flush choking decisions.
const CHOKE_TICK: Duration = Duration::from_secs(10);
/// Most block requests a session holds back while an upload cap makes them
/// wait: as many as our handshake says we take, so a peer that keeps to the
/// number is never refused for asking too much. Beyond it one is refused
/// rather than queued, so a peer that floods requests cannot make us buffer an
/// unbounded list on its behalf.
const MAX_DEFERRED_REQUESTS: usize = crate::peer::extension::REQUESTS_TAKEN as usize;
/// Room an empty queue keeps, so that a peer asking a few blocks at a time
/// does not allocate for each.
const UL_QUEUE_KEPT: usize = 64;

/// A queue that was long and is empty gives its memory back: it grows to what
/// the peer asked once, and a session can last for days.
fn give_back_if_empty(queue: &mut std::collections::VecDeque<(u32, u32, u32)>) {
    if queue.is_empty() && queue.capacity() > UL_QUEUE_KEPT {
        *queue = std::collections::VecDeque::new();
    }
}

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::stream::FuturesUnordered;
use futures::{SinkExt, StreamExt};
use librqbit_utp::UtpSocketUdp;
use tokio_util::codec::Framed;

use crate::crypto::stream::CryptoStream;
use crate::disk::DiskManager;
use crate::peer::choking;
use crate::peer::download::{self, DownloadState, Landed};
use crate::peer::extension::{self, PeerExt, OUR_UT_PEX_ID};
use crate::peer::message::Message;
use crate::torrent::meta::{PeerGuard, PeerStats, TorrentState, TorrentStatus};
use crate::torrent::ratelimit::{Admit, Dir, Gate};
use crate::wire::codec::{give_back_read_buffer, holds_a_message, BtCodec};

/// Build the BEP 9 reply for one requested block, or a reject if we cannot
/// serve it.
///
/// A private torrent's metainfo comes from its site, never from peers (BEP 27):
/// its info dict is not ours to hand to whoever connects with the hash. And
/// a block that does not exist is refused before anything is read.
fn serve_metadata_block(torrent: &Arc<TorrentState>, piece: u32) -> Vec<u8> {
    let total = torrent.meta.info_dict_len as usize;
    if total == 0 || !torrent.meta.allows_peer_discovery() {
        return extension::build_metadata_reject(piece);
    }
    let offset = piece as usize * extension::METADATA_BLOCK;
    if offset >= total {
        return extension::build_metadata_reject(piece);
    }
    let dict = match served_info_dict(torrent, total) {
        Some(d) => d,
        None => return extension::build_metadata_reject(piece),
    };
    let end = (offset + extension::METADATA_BLOCK).min(total);
    extension::build_metadata_data(piece, total, &dict[offset..end])
}

/// What a peer's extension handshake says about it, published on its stats
/// rather than kept in this task alone: another peer's task has to know
/// whether this one can be introduced to anybody. Overwrites on every
/// handshake, so a later `upload_only` of 0 clears the flag.
fn record_ext_handshake(stats: &PeerStats, parsed: &extension::ExtHandshake) {
    stats
        .supports_holepunch
        .store(parsed.ut_holepunch_id.is_some(), Ordering::Relaxed);
    stats
        .listen_port
        .store(parsed.listen_port.unwrap_or(0), Ordering::Relaxed);
    stats
        .upload_only
        .store(parsed.upload_only, Ordering::Relaxed);
}

/// What one session has told its peer about pieces we lost (BEP 54).
#[derive(Default)]
struct ToldLost {
    /// The last loss this session has dealt with (`PiecePicker::lost_seq`).
    seen: u64,
    /// Pieces the peer was told we no longer hold.
    missing: std::collections::HashSet<u32>,
}

impl ToldLost {
    /// Taken BEFORE the bitfield is read: a loss in between is then told twice
    /// (in the bitfield and by message) rather than never.
    fn now(torrent: &TorrentState) -> Self {
        Self {
            seen: torrent
                .picker
                .get()
                .map_or(0, |p| p.lock().unwrap().lost_seq()),
            missing: Default::default(),
        }
    }

    /// What the peer has to hear now: the pieces lost since the last look, and
    /// those it was told were lost that we hold again.
    fn news(&mut self, torrent: &TorrentState) -> (Vec<u32>, Vec<u32>) {
        let Some(picker) = torrent.picker.get() else {
            return Default::default();
        };
        let p = picker.lock().unwrap();
        let lost = p.lost_since(self.seen);
        self.seen = p.lost_seq();
        let back: Vec<u32> = self
            .missing
            .iter()
            .copied()
            .filter(|&i| p.has_piece(i))
            .collect();
        drop(p);
        for i in &back {
            self.missing.remove(i);
        }
        self.missing.extend(&lost);
        (lost, back)
    }

    /// Whether a Have from the torrent's broadcast is out of date: the piece
    /// was lost after it was sent, and the peer already knows.
    fn overtaken(&mut self, torrent: &TorrentState, piece: u32) -> bool {
        if !self.missing.contains(&piece) {
            return false;
        }
        let held = torrent
            .picker
            .get()
            .is_none_or(|p| p.lock().unwrap().has_piece(piece));
        if held {
            self.missing.remove(&piece);
        }
        !held
    }
}

/// Whether a session that has sent `served` metadata blocks may be sent one more.
///
/// A peer resolving a magnet asks for each block once; a few retries are
/// normal. Every answer is a 16 KiB message that no upload cap or choke ever
/// saw, so a peer asking for the same block without end would be an upload
/// channel outside the budget. Past this the request is rejected, which is
/// the valid answer and costs a few bytes.
fn metadata_requests_allowed(served: u32, total: usize) -> bool {
    let blocks = total.div_ceil(extension::METADATA_BLOCK) as u32;
    // The whole dict three times over, and a few more.
    served < blocks.saturating_mul(3).saturating_add(8)
}

/// Bytes of info dict kept for the torrents most recently served by BEP 9.
/// A peer fetching a dict asks for every block of it, often more than once:
/// without this, each request read the whole metainfo from the store and
/// parsed it again. Keeping every dict resident is out of the question; a
/// bounded handful of recent ones costs little.
const SERVED_DICTS_BUDGET: usize = 32 << 20;

struct ServedDicts {
    lru: lru::LruCache<[u8; 20], Arc<Vec<u8>>>,
    bytes: usize,
}

/// Our BEP 10 extension handshake payload, or `None` when we send none
/// (extensions off, or no listen port). A private torrent's names no extension
/// (BEP 27); without a listen port it still says BEP 21's `upload_only`, which
/// names no port and so needs none.
fn our_ext_handshake(
    torrent: &TorrentState,
    lt_ext: bool,
    listen_port: u16,
    is_seeding: bool,
) -> Option<Vec<u8>> {
    if !lt_ext {
        return None;
    }
    // BEP 21: a torrent that is not complete and will not fetch the rest tells
    // the swarm so: a seed-only one, or one whose missing files are skipped.
    let upload_only = !is_seeding && (torrent.is_seed_only() || torrent.is_partial_seed());
    if !torrent.meta.allows_peer_discovery() {
        return match listen_port {
            0 => upload_only.then(extension::build_upload_only_handshake),
            port => Some(extension::build_private_handshake(port, upload_only)),
        };
    }
    if listen_port == 0 {
        return None;
    }
    // Advertise the info dict size so peers know they can fetch it from us.
    let meta_size = if torrent.meta.info_dict_len > 0 {
        Some(torrent.meta.info_dict_len as usize)
    } else {
        None
    };
    Some(extension::build_extension_handshake_with(
        listen_port,
        meta_size,
        torrent.policy(),
        upload_only,
    ))
}

fn served_dicts() -> &'static parking_lot::Mutex<ServedDicts> {
    static DICTS: std::sync::OnceLock<parking_lot::Mutex<ServedDicts>> = std::sync::OnceLock::new();
    DICTS.get_or_init(|| {
        parking_lot::Mutex::new(ServedDicts {
            lru: lru::LruCache::unbounded(),
            bytes: 0,
        })
    })
}

/// Whether the dict for this torrent is already resident, so a block can be
/// answered without touching the store.
fn info_dict_cached(torrent: &TorrentState) -> bool {
    served_dicts().lock().lru.contains(&torrent.info_hash)
}

fn served_info_dict(torrent: &TorrentState, total: usize) -> Option<Arc<Vec<u8>>> {
    if let Some(d) = served_dicts().lock().lru.get(&torrent.info_hash) {
        return Some(d.clone());
    }
    let bytes = torrent.metainfo_bytes()?;
    let dict = crate::torrent::metainfo::info_dict_from_bytes(&bytes).ok()?;
    // What the store holds must still be the torrent we advertised; serving a
    // mismatched slice would corrupt the peer's dict.
    if dict.len() != total {
        return None;
    }
    let dict = Arc::new(dict);
    // Any dict that fits the budget is kept, however large: one that is not
    // cached costs a blob read and a parse for every block a peer asks for.
    if total <= SERVED_DICTS_BUDGET {
        let mut cache = served_dicts().lock();
        if let Some(old) = cache.lru.put(torrent.info_hash, dict.clone()) {
            cache.bytes -= old.len();
        }
        cache.bytes += total;
        // Older entries go first; the one just stored stays.
        while cache.bytes > SERVED_DICTS_BUDGET && cache.lru.len() > 1 {
            match cache.lru.pop_lru() {
                Some((_, d)) => cache.bytes -= d.len(),
                None => break,
            }
        }
    }
    Some(dict)
}

/// Whether a block request may be served now.
///
/// Checked when the request arrives AND again when a deferred one finally goes
/// out: a torrent paused, or a peer choked, while a request waited behind the
/// upload cap must not be served it afterwards.
fn may_serve(
    torrent: &TorrentState,
    stats: &PeerStats,
    index: u32,
    begin: u32,
    length: u32,
) -> bool {
    // A peer must not name a piece past the end, nor a block past the end of its
    // piece: a seeding torrent "has" every index, so without this an out-of-range
    // Request reaches the disk layer, where begin/length drive the read size and
    // a forged offset underflows into a multi-gigabyte allocation.
    let piece_size = torrent.meta.piece_size(index);
    if index >= torrent.meta.num_pieces()
        || length == 0
        || length as u64 + begin as u64 > piece_size as u64
    {
        return false;
    }
    // Serve a piece we actually have, even while still downloading
    // (tit-for-tat). Seeding => we have all; downloading => check the
    // picker (verified pieces only). Without this, leechers on a hot
    // release we're still racing get every Request rejected until we
    // hit 100% — huge lost upload/ratio on exactly the hottest swarms.
    let have_requested = torrent.status.load(Ordering::Relaxed) == TorrentStatus::Seeding as u8
        || torrent
            .picker
            .get()
            .is_some_and(|pk| pk.lock().unwrap().has_piece(index));
    // While the choker rations a seeding torrent's upload, a block goes only
    // to a peer that said it is interested: slots are granted to interested
    // peers, and a peer that skips the message is outside the ranking.
    let rationed = torrent.status.load(Ordering::Relaxed) == TorrentStatus::Seeding as u8
        && choking::limits(torrent.policy()).is_some();
    have_requested
        && length <= 16384
        && !stats.choked.load(Ordering::Relaxed)
        && (!rationed || stats.interested.load(Ordering::Relaxed))
        && !torrent.serving_suspended.load(Ordering::Relaxed)
        // A paused torrent serves nothing either. Same gap as the request
        // side: the flag was set and never read here, so a paused seed kept
        // uploading to the peers it was already connected to.
        && !torrent.is_paused.load(Ordering::Relaxed)
}

/// Slowest rate, in bytes per second, at which a peer may take a block before
/// it is dropped: 1 KiB/s, so a 16 KiB block has 16 s, raised to the floor.
const MIN_SERVE_RATE: u64 = 1024;
/// Least time any single block write is given, whatever its size: a peer on a
/// bad link (a few KiB/s, with stalls) still gets through.
const MIN_WRITE_WINDOW: Duration = Duration::from_secs(30);

/// Time one block write of `len` bytes may take: `len / MIN_SERVE_RATE`, at
/// least `MIN_WRITE_WINDOW`, at most the idle timeout. A peer that reads
/// faster than about 550 B/s (16 KiB in 30 s) is never cut off by it.
fn write_window(len: u32, idle: Duration) -> Duration {
    Duration::from_secs(len as u64 / MIN_SERVE_RATE)
        .max(MIN_WRITE_WINDOW)
        .min(idle)
}

/// Longest any write of a session may wait on a peer that takes nothing at
/// all, blocks aside (`write_window` is shorter). The loop sees a removal, a
/// pause, an eviction or the idle deadline only between two writes, so a write
/// without an end is a session without one. Four times what a whole block is
/// given at least: a peer slow enough to meet this has met that before.
const WRITE_STALL: Duration = Duration::from_secs(120);

/// Time a session may spend writing blocks before its service rate is judged.
const METER_WINDOW: Duration = Duration::from_secs(60);
/// Least average rate, bytes per second of time spent writing, a session must
/// have served over a `METER_WINDOW`: 1 KiB/s, below any link that really
/// downloads pieces. A reader just above the per-write floor (~550 B/s) would
/// otherwise keep its slot for ever.
const MIN_AVG_RATE: u64 = 1024;

/// What a session has served, against the time it spent writing. Only time
/// inside a write counts, so a peer that asks rarely, or one our own upload
/// limit makes wait, is never charged for the gaps.
#[derive(Default)]
struct ServeMeter {
    busy: Duration,
    bytes: u64,
}

impl ServeMeter {
    /// Account one finished block write. False when the window is full and
    /// the peer took blocks slower than `MIN_AVG_RATE` over it.
    fn record(&mut self, took: Duration, bytes: u64) -> bool {
        self.busy += took;
        self.bytes += bytes;
        if self.busy < METER_WINDOW {
            return true;
        }
        let ok = self.bytes as f64 >= MIN_AVG_RATE as f64 * self.busy.as_secs_f64();
        *self = ServeMeter::default();
        ok
    }
}

fn meter_ok(meter: &mut ServeMeter, t0: tokio::time::Instant, len: u64, addr: SocketAddr) -> bool {
    let ok = meter.record(t0.elapsed(), len);
    if !ok {
        tracing::debug!("[peer-debug] {} BREAK serving below the minimum rate", addr);
    }
    ok
}

/// Read one block and put it on the wire, by sendfile when it can and the
/// buffered path otherwise. Answers false when the connection is broken and
/// the session must end. A buffered read that follows the peer's last request
/// also reads the next slice ahead (`DiskManager::prefetch_next`).
#[allow(clippy::too_many_arguments)]
async fn serve_block(
    framed: &mut Framed<CryptoStream, BtCodec>,
    torrent: &Arc<TorrentState>,
    disk: &DiskManager,
    stats: &PeerStats,
    addr: SocketAddr,
    serve_zerocopy: bool,
    fast_ext: bool,
    walk: &mut crate::disk::readcache::Walk,
    meter: &mut ServeMeter,
    index: u32,
    begin: u32,
    length: u32,
) -> bool {
    // A peer that stops reading, or only takes a few bytes at a time, parks
    // every write below once the socket buffers are full. A block must go out
    // at no less than `MIN_SERVE_RATE` (floor `MIN_WRITE_WINDOW`, cap the idle
    // timeout), so a trickling reader loses its slot as a silent one does.
    let write_deadline = write_window(length, peer_idle_timeout(torrent));
    // Before either path below: a piece never checked since it was added, or
    // since its file changed, is checked before its first byte goes out.
    if !crate::torrent::proof::may_send(torrent, index).await {
        if fast_ext {
            framed
                .send(Message::Reject {
                    index,
                    begin,
                    length,
                })
                .await
                .ok();
        }
        return true;
    }
    let in_order = walk.step(index, begin, length);
    // Zero-copy sendfile fast-path: plaintext TCP peer whose
    // block lives in a single file. Splices from the page cache
    // to the socket, skipping the userspace copies the buffered
    // path pays. Any decline falls back to read_block below.
    if serve_zerocopy {
        if let Some((file, foff)) = disk.block_file(torrent, index, begin, length) {
            if crate::disk::is_block_resident(&file, foff, length as u64) {
                let t0 = tokio::time::Instant::now();
                if !matches!(
                    tokio::time::timeout(write_deadline, framed.flush()).await,
                    Ok(Ok(()))
                ) {
                    tracing::debug!(
                        "[peer-debug] {} BREAK flush-before-sendfile failed or stalled",
                        addr
                    );
                    return false;
                }
                let served = match framed.get_ref().plain_tcp() {
                    Some(sock) => match tokio::time::timeout(
                        write_deadline,
                        crate::disk::serve_block_sendfile(
                            sock,
                            &file,
                            foff,
                            index,
                            begin,
                            length as usize,
                        ),
                    )
                    .await
                    {
                        Ok(r) => r,
                        Err(_) => Err(std::io::Error::from(std::io::ErrorKind::TimedOut)),
                    },
                    None => Ok(false),
                };
                match served {
                    Ok(true) => {
                        let len = length as u64;
                        torrent.total_uploaded.fetch_add(len, Ordering::Relaxed);
                        // Almost always already hot; not when the session was
                        // evicted a moment ago and is still draining.
                        torrent.mark_hot();
                        stats.total_uploaded.fetch_add(len, Ordering::Relaxed);
                        stats.uploaded_last_tick.fetch_add(len, Ordering::Relaxed);
                        return meter_ok(meter, t0, len, addr);
                    }
                    Ok(false) => {}
                    Err(_) => {
                        tracing::debug!("[peer-debug] {} BREAK sendfile mid-stream", addr);
                        return false;
                    }
                }
            }
        }
    }
    match disk.read_block(torrent, index, begin, length).await {
        Ok(data) => {
            if in_order {
                disk.prefetch_next(walk, torrent, index, begin);
            }
            let len = data.len() as u64;
            let t0 = tokio::time::Instant::now();
            if !matches!(
                tokio::time::timeout(
                    write_deadline,
                    framed.send(Message::Piece { index, begin, data })
                )
                .await,
                Ok(Ok(()))
            ) {
                tracing::debug!(
                    "[peer-debug] {} BREAK send-piece failed (idx={}, begin={}, len={})",
                    addr,
                    index,
                    begin,
                    len
                );
                return false;
            }
            torrent.total_uploaded.fetch_add(len, Ordering::Relaxed);
            torrent.mark_hot();
            stats.total_uploaded.fetch_add(len, Ordering::Relaxed);
            stats.uploaded_last_tick.fetch_add(len, Ordering::Relaxed);
            return meter_ok(meter, t0, len, addr);
        }
        Err(_) => {
            if fast_ext {
                framed
                    .send(Message::Reject {
                        index,
                        begin,
                        length,
                    })
                    .await
                    .ok();
            }
        }
    }
    true
}

// Every argument is a distinct input the caller already holds; a parameter struct would only move the list.
#[allow(clippy::too_many_arguments)]
pub async fn run(
    framed: Framed<CryptoStream, BtCodec>,
    addr: SocketAddr,
    torrent: Arc<TorrentState>,
    disk: Arc<DiskManager>,
    peer_id: [u8; 20],
    remote_peer_id: [u8; 20],
    is_encrypted: bool,
    fast_ext: bool,
    lt_ext: bool,
    utp_socket: Option<Arc<UtpSocketUdp>>,
    listen_port: u16,
    outbound: bool,
) {
    run_noting_seed(
        framed,
        addr,
        torrent,
        disk,
        peer_id,
        remote_peer_id,
        is_encrypted,
        fast_ext,
        lt_ext,
        utp_socket,
        listen_port,
        outbound,
        None,
    )
    .await
}

/// Stores whether the peer held every piece when its session ended, wherever
/// the session ends.
struct SeedReport {
    stats: Arc<PeerStats>,
    out: Arc<AtomicBool>,
}

impl Drop for SeedReport {
    fn drop(&mut self) {
        self.out.store(
            self.stats.is_seed.load(Ordering::Relaxed),
            Ordering::Relaxed,
        );
    }
}

/// [`run`], which also says whether the peer was a seed: `remote_seed` is set
/// when the session ends, and stays false for one that never started.
#[allow(clippy::too_many_arguments)]
pub async fn run_noting_seed(
    mut framed: Framed<CryptoStream, BtCodec>,
    addr: SocketAddr,
    torrent: Arc<TorrentState>,
    disk: Arc<DiskManager>,
    peer_id: [u8; 20],
    remote_peer_id: [u8; 20],
    is_encrypted: bool,
    fast_ext: bool,
    lt_ext: bool,
    _utp_socket: Option<Arc<UtpSocketUdp>>,
    listen_port: u16,
    outbound: bool,
    remote_seed: Option<Arc<AtomicBool>>,
) {
    let listen_port = framed.get_ref().advertised_port(listen_port);
    let write_stall = WRITE_STALL.min(peer_idle_timeout(&torrent));
    framed.get_mut().set_write_stall(write_stall);
    let client = choking::client_from_peer_id(&remote_peer_id);
    tracing::debug!("[peer-debug] {} SESSION-START remote_peer_id={:02x?} client={:?} encrypted={} fast_ext={} lt_ext={}", addr, remote_peer_id, client, is_encrypted, fast_ext, lt_ext);
    // Cut off on this torrent for sending pieces that failed their hash.
    if torrent
        .picker
        .get()
        .is_some_and(|p| p.lock().unwrap().is_banned(addr.ip()))
    {
        tracing::debug!("[peer-debug] {} EARLY-RETURN banned on this torrent", addr);
        return;
    }
    let stats = Arc::new(
        PeerStats::new(addr, remote_peer_id, client, is_encrypted, fast_ext)
            .with_connection(outbound, peer_id),
    );
    let _seed_report = remote_seed.map(|out| SeedReport {
        stats: stats.clone(),
        out,
    });
    // RAII: inserts into torrent.peers and bumps peers_connected;
    // removes + decrements on drop (panic-safe). A second connection to a
    // peer we already hold ends here: no ban, and no dial backoff, as the
    // caller sees a session that ended, not a dial that failed.
    let Some(guard) = PeerGuard::try_new(torrent.clone(), stats.clone()) else {
        tracing::debug!(
            "[peer-debug] {} EARLY-RETURN duplicate of a connected peer",
            addr
        );
        return;
    };

    // What we are about to say we hold must be backed by the files.
    torrent.verify_files_once().await;

    let mut told_lost = ToldLost::now(&torrent);
    let mut look_for_lost = false;
    let is_seeding = torrent.status.load(Ordering::Relaxed) == TorrentStatus::Seeding as u8;
    let num_pieces = torrent.meta.num_pieces();

    // Send bitfield / have_all.
    if is_seeding && fast_ext {
        if framed.send(Message::HaveAll).await.is_err() {
            tracing::debug!("[peer-debug] {} EARLY-RETURN send-haveall failed", addr);
            return;
        }
    } else {
        let bf = torrent.have_bitfield();
        if framed.send(Message::Bitfield { data: bf }).await.is_err() {
            tracing::debug!("[peer-debug] {} EARLY-RETURN send-bitfield failed", addr);
            return;
        }
    }
    // Immediate Unchoke so peers can Request right away. The choking engine
    // may re-choke via `choking_gen` while the peer waits for its turn.
    stats.choked.store(false, Ordering::Relaxed);
    if framed.send(Message::Unchoke).await.is_err() {
        tracing::debug!("[peer-debug] {} EARLY-RETURN send-unchoke failed", addr);
        return;
    }

    // BEP 10 extension handshake. On a private torrent nothing is kept of what
    // the peer offers, so no extended message ever goes out after it (BEP 27).
    let mut peer_ext =
        if let Some(payload) = our_ext_handshake(&torrent, lt_ext, listen_port, is_seeding) {
            let payload = Bytes::from(payload);
            framed
                .send(Message::Extended { ext_id: 0, payload })
                .await
                .ok();
            torrent.meta.allows_peer_discovery().then(PeerExt::new)
        } else {
            None
        };

    let mut dl = DownloadState::new(torrent.clone(), disk.clone());
    dl.set_addr(addr.ip());

    // Have broadcasts only matter while we're downloading. Subscribing on
    // seeding torrents pointlessly wakes every task on every piece we
    // complete (we don't complete any) — see feedback_tokio_broadcast_cap.
    let mut have_rx = if torrent.picker.get().is_some() && !is_seeding {
        torrent.subscribe_have()
    } else {
        None
    };

    // Zero-copy sendfile serve only off non-ZFS storage (NVMe/XFS race). On ZFS
    // (hoard), sendfile bypasses the ARC on ZoL -> the served hot-set would fill
    // dumb page-cache LRU and starve the ARC; the buffered read()+cache path
    // keeps blocks in the ARC (compressed, scan-resistant, prefetch).
    let serve_zerocopy =
        !is_encrypted && !crate::disk::path_is_zfs(torrent.save_path.read().as_path());
    // Whether this peer's requests walk a piece in order, for read-ahead.
    let mut walk = crate::disk::readcache::Walk::default();
    let mut meter = ServeMeter::default();
    let mut local_choking_gen: u32 = stats.choking_gen.load(Ordering::Relaxed);

    // Both timers are built once and reset in place. Building them inside the
    // loop meant every turn allocated a `Sleep`, took tokio's timer-wheel lock
    // to register an entry, and took it again on drop to cancel it. That lock
    // (`tokio::runtime::time::Inner`) is one mutex for the whole process, and
    // with 67k sessions on 12 worker threads the contention measured ~30% of
    // the engine's CPU -- more than any BitTorrent work it was doing.
    let deadline = tokio::time::sleep(peer_idle_timeout(&torrent));
    tokio::pin!(deadline);
    // Last time the idle deadline was actually pushed out; see DEADLINE_GRANULARITY.
    let mut deadline_set_at = tokio::time::Instant::now();
    // Wake once per choking tick so the engine's decisions land on the wire
    // within the next tick cycle even when the peer is otherwise idle. A
    // seeding session has no choking decisions to flush, so its arm stays
    // disabled and never registers a timer at all.
    let choke_poll = tokio::time::sleep(CHOKE_TICK);
    tokio::pin!(choke_poll);
    // The filter generation this session last checked its peer against. None
    // yet: the list may have changed since the check at the accept or the
    // dial, so the first turn below checks it.
    let mut filter_gen: Option<u64> = None;

    // ── Rate caps ──────────────────────────────────────────────────────────
    // Waiting for upload tokens INSIDE the request arm would hold the whole
    // loop: this task is also the only reader of the socket, so a capped seed
    // would stop reading the peer's Cancels, Haves and -- when we download
    // from the same peer -- its Pieces, throttling our download by our upload
    // cap and leaving a fast-extension peer without the answer it is owed.
    // Rejecting what cannot go now would be wrong the other way: the peer
    // asks again at once, and a Reject storm is all a cap would produce.
    //
    // So a request the cap holds back is queued here, in order, and served
    // from the top of the loop when its slot comes, while messages keep being
    // read. The slot is BOOKED (see `ratelimit`), so a session sleeps once per
    // block, never in a retry loop. Nothing here is allocated or armed for an
    // uncapped session: the queue stays empty and the timer stays `None`.
    let mut ul_gate = Gate::default();
    // BEP 9 blocks sent to this peer (see `metadata_requests_allowed`).
    let mut metadata_answers: u32 = 0;
    let mut ul_queue: std::collections::VecDeque<(u32, u32, u32)> =
        std::collections::VecDeque::new();
    let mut ul_wait: Option<tokio::time::Instant> = None;
    // The download side gates the REQUESTS we send: a block is booked when it
    // is asked for, which is when its bytes are decided, and the pipeline is
    // simply not refilled while the cap says wait.
    let mut dl_gate = Gate::default();
    let mut dl_wait: Option<tokio::time::Instant> = None;
    let mut rate_timer: Option<std::pin::Pin<Box<tokio::time::Sleep>>> = None;
    let mut rate_timer_at: Option<tokio::time::Instant> = None;
    let mut connect_budget = crate::peer::holepunch::ConnectBudget::default();
    let mut rendezvous_budget = crate::peer::holepunch::ConnectBudget::default();
    let mut pex_budget = extension::PexDialBudget::default();

    // This peer's pieces being verified and written. Dropped with the session,
    // which stops nothing: each one still ends, and answers for itself.
    let mut landing: FuturesUnordered<tokio::task::JoinHandle<Landed>> = FuturesUnordered::new();
    let mut landed = None;
    loop {
        match landed.take() {
            Some(Ok(done)) => {
                if let Some(piece) = dl.on_landed(done) {
                    framed.send(Message::Have { piece }).await.ok();
                }
                if dl.cut_off() {
                    if let Some(p) = torrent.picker.get() {
                        p.lock().unwrap().ban(addr.ip());
                    }
                    tracing::debug!("[peer-debug] {} BREAK cut off for bad pieces", addr);
                    break;
                }
            }
            Some(Err(e)) => {
                tracing::warn!(
                    "[peer-debug] {} BREAK a piece's write ended early: {}",
                    addr,
                    e
                );
                break;
            }
            None => {}
        }
        // A ban has to reach the peers already connected, not only the next
        // ones. Re-checked once per change of the list, never per message.
        let g = Some(crate::ipfilter::generation());
        if g != filter_gen {
            filter_gen = g;
            if crate::ipfilter::blocked(addr.ip()) {
                crate::ipfilter::DROPPED.fetch_add(1, Ordering::Relaxed);
                break;
            }
        }
        // A flag that gated only NEW handshakes would leave the long-lived
        // encrypted sessions in place for hours — they are exactly the
        // persistent peers — so a measurement block would never reach a clean
        // state. Drop them here instead, on the next turn of their own loop.
        if is_encrypted && torrent.policy().block_mse() {
            crate::tracker::MSE_SESSIONS_DROPPED.fetch_add(1, Ordering::Relaxed);
            break;
        }
        // A removed torrent's sessions end here. Nothing else ends them: the
        // idle deadline is pushed by any message, so a peer that keeps sending
        // Haves kept the removed torrent -- and every piece it had in flight --
        // alive for as long as it stayed connected.
        if torrent.is_removed.load(Ordering::Relaxed) {
            break;
        }
        // A stopped torrent's too, as qBittorrent drops its peers on a pause.
        // The flag already stopped requests and serving, but the session stayed
        // open, so the instant something lifted it the transfer resumed with a
        // peer the stop was meant to shut out.
        if torrent.is_paused.load(Ordering::Relaxed) {
            break;
        }
        // Flush any pending Choke/Unchoke produced by the choking engine.
        let cur_gen = stats.choking_gen.load(Ordering::Relaxed);
        if cur_gen != local_choking_gen {
            local_choking_gen = cur_gen;
            let we_choke = stats.choked.load(Ordering::Relaxed);
            let msg = if we_choke {
                Message::Choke
            } else {
                Message::Unchoke
            };
            if framed.send(msg).await.is_err() {
                tracing::debug!("[peer-debug] {} BREAK send-choke-msg failed", addr);
                break;
            }
        }

        // BEP 54: tell a peer that speaks it which of our pieces are gone, and
        // which came back. Looked at when woken for it, not on every turn: a
        // look takes the torrent's picker lock.
        if look_for_lost {
            if let Some(ext_id) = peer_ext.as_ref().and_then(|e| e.lt_donthave_id) {
                look_for_lost = false;
                let (lost, back) = told_lost.news(&torrent);
                let mut broken = false;
                for piece in &lost {
                    let payload = Bytes::from(extension::build_dont_have(*piece));
                    broken |= framed
                        .feed(Message::Extended { ext_id, payload })
                        .await
                        .is_err();
                }
                for piece in &back {
                    broken |= framed.feed(Message::Have { piece: *piece }).await.is_err();
                }
                if !(lost.is_empty() && back.is_empty()) {
                    broken |= framed.flush().await.is_err();
                }
                if broken {
                    tracing::debug!("[peer-debug] {} BREAK send-donthave failed", addr);
                    break;
                }
            }
        }

        // BEP 11: tell the peer who else is in the swarm, once a minute at
        // most. Asked on every turn but answered by an `Option` and a clock
        // read until the minute is up; no timer of its own, so an idle seeding
        // session stays without one (see `PeerExt::next_pex`).
        if let Some(ext) = peer_ext.as_mut().filter(|e| e.ut_pex_id.is_some()) {
            if peer_sources_allowed(&torrent) {
                if let Some((ext_id, payload)) =
                    ext.next_pex(std::time::Instant::now(), || pex_swarm(&torrent, &stats))
                {
                    let payload = Bytes::from(payload);
                    if framed
                        .send(Message::Extended { ext_id, payload })
                        .await
                        .is_err()
                    {
                        tracing::debug!("[peer-debug] {} BREAK send-pex failed", addr);
                        break;
                    }
                }
            }
        }

        give_back_if_empty(&mut ul_queue);

        // Deferred uploads whose slot has come.
        if !ul_queue.is_empty() && ul_wait.is_none_or(|t| tokio::time::Instant::now() >= t) {
            ul_wait = None;
            let mut broken = false;
            while let Some(&(index, begin, length)) = ul_queue.front() {
                if !may_serve(&torrent, &stats, index, begin, length) {
                    ul_queue.pop_front();
                    if fast_ext
                        && framed
                            .send(Message::Reject {
                                index,
                                begin,
                                length,
                            })
                            .await
                            .is_err()
                    {
                        broken = true;
                        break;
                    }
                    continue;
                }
                match ul_gate.admit(length as u64, &torrent.rate_chain(Dir::Up)) {
                    Admit::Now => {
                        ul_queue.pop_front();
                        if !serve_block(
                            &mut framed,
                            &torrent,
                            &disk,
                            &stats,
                            addr,
                            serve_zerocopy,
                            fast_ext,
                            &mut walk,
                            &mut meter,
                            index,
                            begin,
                            length,
                        )
                        .await
                        {
                            broken = true;
                            break;
                        }
                    }
                    Admit::Wait(t) => {
                        ul_wait = Some(t);
                        break;
                    }
                }
            }
            if broken {
                break;
            }
        }

        // Pieces this peer holds and has stopped feeding go back to the
        // picker, and what is still asked for them is withdrawn. Woken at
        // least once per choke tick, so a silent peer is caught too.
        if dl.has_started() {
            let cancels = dl.release_stalled(std::time::Instant::now());
            if !cancels.is_empty() {
                for (index, begin, length) in cancels {
                    framed
                        .feed(Message::Cancel {
                            index,
                            begin,
                            length,
                        })
                        .await
                        .ok();
                }
                if framed.flush().await.is_err() {
                    tracing::debug!("[peer-debug] {} BREAK flush-cancels failed", addr);
                    break;
                }
            }
        }
        // Barred from downloading while interest was already declared, or
        // nothing left that this peer could give us: say so, so it stops
        // holding an unchoke slot for us. Lifting the bar, or the peer
        // gaining a piece we lack, re-declares it through the line below.
        if dl.am_interested
            && (torrent.is_seed_only() || dl.nothing_left_to_want(std::time::Instant::now()))
        {
            dl.am_interested = false;
            framed.send(Message::NotInterested).await.ok();
        }
        if dl.is_downloading() && !dl.am_interested && dl.should_be_interested() {
            dl.am_interested = true;
            framed.send(Message::Interested).await.ok();
        }
        // While a whole message waits in the read buffer, the next turn comes at
        // once: blocks are asked for after the last of them, in one write,
        // rather than in one write per block received.
        let all_read = !holds_a_message(framed.read_buffer());
        if all_read
            && dl.is_downloading()
            && !dl.peer_choking
            && dl_wait.is_none_or(|t| tokio::time::Instant::now() >= t)
        {
            dl_wait = None;
            let chain = torrent.rate_chain(Dir::Down);
            let requests = dl.get_requests_gated(|len| match dl_gate.admit(len as u64, &chain) {
                Admit::Now => true,
                Admit::Wait(t) => {
                    dl_wait = Some(t);
                    false
                }
            });
            // SinkExt::send flushes after every message, so a pipelined peer
            // cost one write() syscall and a full task wake-up per 17-byte
            // Request. Feed the whole batch, then flush once.
            let mut queued = false;
            for (idx, off, len) in requests {
                if framed
                    .feed(Message::Request {
                        index: idx,
                        begin: off,
                        length: len,
                    })
                    .await
                    .is_err()
                {
                    tracing::debug!("[peer-debug] {} BREAK send-request failed", addr);
                    break;
                }
                queued = true;
            }
            if queued && framed.flush().await.is_err() {
                tracing::debug!("[peer-debug] {} BREAK flush-requests failed", addr);
            }
        }
        if all_read && dl.is_fast_source() != framed.codec().is_bulk() {
            let bulk = dl.is_fast_source();
            framed.codec_mut().set_bulk(bulk);
            if !bulk {
                give_back_read_buffer(framed.read_buffer_mut());
            }
        }

        // A slot that came while this turn was under way (a short wait, a busy
        // machine): the top of the loop serves it now. Left to the timer below,
        // which arms for the future only, nothing would wake this session but
        // the peer's next message, and a peer that waits for its blocks sends
        // none. Each condition is the one the top of the loop acts on, so a
        // turn taken here always spends or moves the wait.
        let now = tokio::time::Instant::now();
        let came = |t: &Option<tokio::time::Instant>| t.is_some_and(|t| t <= now);
        if (!ul_queue.is_empty() && came(&ul_wait))
            || (all_read && dl.is_downloading() && !dl.peer_choking && came(&dl_wait))
        {
            continue;
        }

        // One timer for both caps, armed only while one of them makes us wait,
        // and moved only when the instant changes: resetting a Sleep is a
        // timer-wheel operation (see DEADLINE_GRANULARITY). A wait already in
        // the past is not re-armed -- it would fire at once, every turn.
        let next = [if ul_queue.is_empty() { None } else { ul_wait }, dl_wait]
            .into_iter()
            .flatten()
            .filter(|t| *t > now)
            .min();
        if next != rate_timer_at {
            rate_timer_at = next;
            if let Some(at) = next {
                match rate_timer.as_mut() {
                    Some(t) => t.as_mut().reset(at),
                    None => rate_timer = Some(Box::pin(tokio::time::sleep_until(at))),
                }
            }
        }

        // What the peer table shows of this connection's download side, put on
        // the stats once the requests of this turn are out and before the loop
        // waits: a choke, an unchoke or a refill is visible as soon as it has
        // been handled.
        dl.publish_to(&stats);

        // Held back by the engine's download budget: a write that frees some
        // wakes this session, rather than its next choke tick.
        let budget_wait = dl.held_back_by();

        tokio::select! {
            // A piece of this peer's is verified and written, or is not.
            Some(done) = landing.next(), if !landing.is_empty() => {
                landed = Some(done);
                continue;
            }
            _ = async {
                match budget_wait.as_ref() {
                    Some(m) => m.freed().await,
                    None => std::future::pending().await,
                }
            }, if budget_wait.is_some() => {
                continue;
            }
            // A capped block's slot has come; the top of the loop sends it.
            _ = async {
                match rate_timer.as_mut() {
                    Some(t) => t.as_mut().await,
                    None => std::future::pending().await,
                }
            }, if rate_timer_at.is_some() => {
                rate_timer_at = None;
                continue;
            }
            // Asked to make room for a new peer at the connection ceiling
            // (`peer::turnover`). Woken, so an idle session closes now rather
            // than at its idle deadline.
            _ = stats.evict_wake.notified() => {
                tracing::debug!("[peer-debug] {} BREAK evicted at the connection ceiling", addr);
                break;
            }
            // Another peer's task asked us to introduce this one. Woken rather
            // than polled: an idle seeding session registers no timer, and a
            // hole left unmentioned for a minute has closed long before.
            _ = stats.punch_wake.notified() => {
                look_for_lost = true;
                let waiting: Vec<std::net::SocketAddr> = match stats.punch_outbox.lock() {
                    Ok(mut q) => std::mem::take(&mut *q),
                    Err(_) => Vec::new(),
                };
                if let Some(id) = peer_ext.as_ref().and_then(|e| e.ut_holepunch_id) {
                    let mut broken = false;
                    for who in waiting {
                        let payload = Bytes::from(
                            crate::peer::holepunch::Punch::Connect(who).encode(),
                        );
                        if framed
                            .send(Message::Extended { ext_id: id, payload })
                            .await
                            .is_err()
                        {
                            broken = true;
                            break;
                        }
                    }
                    if broken {
                        tracing::debug!("[peer-debug] {} BREAK send-holepunch failed", addr);
                        break;
                    }
                }
            }
            msg = framed.next() => {
                match msg {
                    Some(Ok(message)) => {
                        // USEFUL traffic from the peer is what "not idle"
                        // means. A keep-alive is not traffic: BEP 3 has every
                        // client emit one every ~2 min, which is well inside
                        // the 300 s timeout, so counting it made the deadline
                        // unreachable and every connection immortal. Measured
                        // 15/09/2026 on the prod hoard: 16 k standing peers,
                        // p50 lastrcv 33 s (breathing) next to p50 bytes_sent
                        // 305 B (a handshake and nothing since), climbing
                        // ~350/h with no plateau. The two numbers are not a
                        // contradiction -- they are the portrait of a peer
                        // kept alive by its own keep-alives.
                        if pushes_idle_deadline(&message, held_by_choker(&stats)) {
                            let now = tokio::time::Instant::now();
                            if now.duration_since(deadline_set_at) >= DEADLINE_GRANULARITY {
                                deadline_set_at = now;
                                deadline.as_mut().reset(now + peer_idle_timeout(&torrent));
                            }
                        }
                        match message {
                            Message::Interested => {
                                stats.interested.store(true, Ordering::Relaxed);
                                guard.mark_interested(true);
                            }
                            Message::NotInterested => {
                                stats.interested.store(false, Ordering::Relaxed);
                                guard.mark_interested(false);
                            }
                            Message::Choke => dl.on_choke(),
                            // BEP 6: a request the peer will not serve.
                            Message::Reject { index, begin, length } => {
                                dl.on_reject(index, begin, length)
                            }
                            Message::Unchoke => dl.on_unchoke(),
                            Message::Bitfield { data } => {
                                if !dl.on_bitfield(&data) {
                                    continue;
                                }
                                let count = choking::count_bitfield_pieces(&data, num_pieces);
                                stats.num_pieces_have.store(count, Ordering::Relaxed);
                                let is_seed = num_pieces > 0 && count >= num_pieces;
                                stats.is_seed.store(is_seed, Ordering::Relaxed);
                                if is_seed && we_are_complete(&torrent) {
                                    crate::peer::SEED_SEED_DROPPED
                                        .fetch_add(1, Ordering::Relaxed);
                                    break;
                                }
                            }
                            Message::HaveNone => {
                                dl.on_have_none();
                            }
                            Message::HaveAll => {
                                if !dl.on_have_all() {
                                    continue;
                                }
                                stats.num_pieces_have.store(num_pieces, Ordering::Relaxed);
                                stats.is_seed.store(true, Ordering::Relaxed);
                                if we_are_complete(&torrent) {
                                    crate::peer::SEED_SEED_DROPPED
                                        .fetch_add(1, Ordering::Relaxed);
                                    break;
                                }
                            }
                            Message::Have { piece } => {
                                // Only count pieces we did not already know from
                                // this peer -> num_pieces_have can never exceed
                                // num_pieces (fixes >100% / 200% progress).
                                if dl.on_have(piece) {
                                    let prev = stats.num_pieces_have.fetch_add(1, Ordering::Relaxed);
                                    if num_pieces > 0 && prev + 1 >= num_pieces {
                                        stats.is_seed.store(true, Ordering::Relaxed);
                                        // Same rule as Bitfield/HaveAll, which
                                        // is where a peer that arrives complete
                                        // gets dropped. A peer that finishes
                                        // piece by piece while connected to us
                                        // reaches the same state by a different
                                        // road, and used to keep its socket for
                                        // ever: neither side can give the other
                                        // anything any more.
                                        if we_are_complete(&torrent) {
                                            crate::peer::SEED_SEED_DROPPED
                                                .fetch_add(1, Ordering::Relaxed);
                                            break;
                                        }
                                    }
                                }
                            }
                            Message::Request { index, begin, length } => {
                                if !may_serve(&torrent, &stats, index, begin, length) {
                                    if fast_ext {
                                        framed
                                            .send(Message::Reject { index, begin, length })
                                            .await
                                            .ok();
                                    }
                                    continue;
                                }
                                // Behind requests already waiting on the cap:
                                // queued after them, so blocks go out in the
                                // order they were asked for.
                                let admit = if ul_queue.is_empty() {
                                    ul_gate.admit(length as u64, &torrent.rate_chain(Dir::Up))
                                } else {
                                    Admit::Wait(ul_wait.unwrap_or_else(tokio::time::Instant::now))
                                };
                                match admit {
                                    Admit::Now => {
                                        if !serve_block(&mut framed, &torrent, &disk, &stats, addr, serve_zerocopy, fast_ext, &mut walk, &mut meter, index, begin, length).await {
                                            break;
                                        }
                                    }
                                    Admit::Wait(t) => {
                                        if ul_queue.len() >= MAX_DEFERRED_REQUESTS {
                                            // Over the ceiling: refused, which
                                            // a fast peer is told and a plain
                                            // one finds out by its own timeout.
                                            if fast_ext {
                                                framed
                                                    .send(Message::Reject { index, begin, length })
                                                    .await
                                                    .ok();
                                            }
                                        } else {
                                            ul_queue.push_back((index, begin, length));
                                            if ul_wait.is_none() {
                                                ul_wait = Some(t);
                                            }
                                        }
                                    }
                                }
                            }
                            // BEP 3 cancel. Only a request still waiting on the
                            // upload cap can be withdrawn -- anything else was
                            // served the moment it arrived. BEP 6 owes a fast
                            // peer exactly one answer per request, so the
                            // withdrawn one is answered with a Reject.
                            Message::Cancel { index, begin, length } => {
                                if let Some(i) = ul_queue.iter().position(|r| *r == (index, begin, length)) {
                                    ul_queue.remove(i);
                                    if fast_ext {
                                        framed
                                            .send(Message::Reject { index, begin, length })
                                            .await
                                            .ok();
                                    }
                                }
                            }
                            Message::Piece { index, begin, data } => {
                                let len = data.len() as u64;
                                // Verified and written beside the session,
                                // which goes on reading: waiting here left the
                                // peer idle for as long as every piece took.
                                if let Some(work) = dl.receive(index, begin, &data) {
                                    landing.push(tokio::spawn(work));
                                    if landing.len() >= download::MAX_LANDING {
                                        landed = landing.next().await;
                                    }
                                }
                                stats.total_downloaded.fetch_add(len, Ordering::Relaxed);
                                if dl.cut_off() {
                                    if let Some(p) = torrent.picker.get() {
                                        p.lock().unwrap().ban(addr.ip());
                                    }
                                    tracing::debug!("[peer-debug] {} BREAK cut off for bad pieces", addr);
                                    break;
                                }
                            }
                            Message::Extended { ext_id, payload } => {
                                if ext_id == 0 {
                                    if let Some(parsed) = extension::parse_extension_handshake_full(
                                        &payload,
                                        torrent.policy(),
                                    ) {
                                        record_ext_handshake(&stats, &parsed);
                                        if let Some(reqq) = parsed.reqq {
                                            dl.on_reqq(reqq);
                                        }
                                        if let Some(ext) = peer_ext.as_mut() {
                                            ext.ut_pex_id = parsed.ut_pex_id;
                                            ext.ut_metadata_id = parsed.ut_metadata_id;
                                            ext.ut_holepunch_id = parsed.ut_holepunch_id;
                                            ext.lt_donthave_id = parsed.lt_donthave_id;
                                            // A piece may have gone before the
                                            // peer said it speaks this.
                                            look_for_lost = true;
                                            ext.metadata_size = parsed.metadata_size;
                                        }
                                    }
                                } else if ext_id == extension::OUR_LT_DONTHAVE_ID
                                    && peer_ext.is_some()
                                {
                                    // BEP 54. Only where we offered it, which a
                                    // private torrent never does.
                                    let gone = extension::parse_dont_have(&payload)
                                        .is_some_and(|piece| dl.on_dont_have(piece));
                                    if gone {
                                        stats
                                            .num_pieces_have
                                            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                                                n.checked_sub(1)
                                            })
                                            .ok();
                                        stats.is_seed.store(false, Ordering::Relaxed);
                                    }
                                } else if ext_id == extension::OUR_UT_METADATA_ID {
                                    // BEP 9 request from a peer resolving a
                                    // magnet. On any problem reply reject,
                                    // which is a valid answer and lets the
                                    // peer move on to someone else.
                                    if let Some(m) = extension::parse_metadata_message(&payload) {
                                        if m.msg_type == extension::METADATA_REQUEST {
                                            let reply = if metadata_requests_allowed(
                                                metadata_answers,
                                                torrent.meta.info_dict_len as usize,
                                            ) {
                                                metadata_answers = metadata_answers.saturating_add(1);
                                                if info_dict_cached(&torrent) {
                                                    serve_metadata_block(&torrent, m.piece)
                                                } else {
                                                    // The blob read and the parse
                                                    // are blocking work: keep them
                                                    // off the session task.
                                                    let t = torrent.clone();
                                                    let piece = m.piece;
                                                    tokio::task::spawn_blocking(move || {
                                                        serve_metadata_block(&t, piece)
                                                    })
                                                    .await
                                                    .unwrap_or_else(|_| {
                                                        extension::build_metadata_reject(piece)
                                                    })
                                                }
                                            } else {
                                                extension::build_metadata_reject(m.piece)
                                            };
                                            // Their id, not ours: an extended
                                            // message is addressed with the
                                            // number the RECEIVER advertised,
                                            // and a peer that advertised none
                                            // (or 0) is sent nothing.
                                            if let Some(id) =
                                                peer_ext.as_ref().and_then(|e| e.ut_metadata_id)
                                            {
                                                framed
                                                    .send(Message::Extended {
                                                        ext_id: id,
                                                        payload: Bytes::from(reply),
                                                    })
                                                    .await
                                                    .ok();
                                            }
                                        }
                                    }
                                } else if ext_id == crate::peer::holepunch::OUR_UT_HOLEPUNCH_ID
                                    && peer_sources_allowed(&torrent)
                                {
                                    use crate::peer::holepunch::Punch;
                                    match Punch::decode(&payload) {
                                        // Somebody we are connected to says a
                                        // peer is expecting us right now. The
                                        // whole value of the message is in
                                        // dialling immediately: the other side
                                        // is opening its hole at this instant
                                        // and it closes in seconds.
                                        Some(Punch::Connect(addr)) => {
                                            if crate::peer::holepunch::is_punchable(&addr)
                                                && connect_budget.take(std::time::Instant::now())
                                            {
                                                crate::tracker::enqueue_dial(addr, torrent.clone());
                                            }
                                        }
                                        // Somebody asks to be introduced. The
                                        // register is `torrent.peers`, which
                                        // already holds every peer this torrent
                                        // has and is emptied by the RAII guard
                                        // when a session ends.
                                        Some(Punch::Rendezvous(target)) => {
                                            let reply = crate::peer::holepunch::relay_rendezvous(
                                                addr,
                                                target,
                                                &torrent.peers,
                                                &mut rendezvous_budget,
                                                std::time::Instant::now(),
                                            );
                                            // Their id, not ours: an extended
                                            // message is addressed with the number
                                            // the RECEIVER advertised.
                                            if let (Some(reply), Some(id)) = (
                                                reply,
                                                peer_ext.as_ref().and_then(|e| e.ut_holepunch_id),
                                            ) {
                                                framed
                                                    .send(Message::Extended {
                                                        ext_id: id,
                                                        payload: Bytes::from(reply.encode()),
                                                    })
                                                    .await
                                                    .ok();
                                            }
                                        }
                                        Some(Punch::Error(addr, why)) => {
                                            tracing::debug!(%addr, reason = why.reason(), "hole punch refused");
                                        }
                                        None => {}
                                    }
                                } else if ext_id == OUR_UT_PEX_ID && peer_sources_allowed(&torrent) {
                                    let new_peers = extension::parse_pex(&payload, torrent.policy());
                                    if !new_peers.is_empty() {
                                        torrent.pex_peers_discovered.fetch_add(
                                            new_peers.len() as u64,
                                            Ordering::Relaxed,
                                        );
                                        // Through the engine's dial queue, like
                                        // a hole-punch connect: its pacer and
                                        // connection cap apply, and it skips a
                                        // peer a dial is already in flight to.
                                        extension::queue_pex_dials(
                                            new_peers,
                                            addr.ip(),
                                            &torrent,
                                            &mut pex_budget,
                                            std::time::Instant::now(),
                                        );
                                    }
                                }
                            }
                            Message::KeepAlive => {}
                            _ => {}
                        }
                    }
                    Some(Err(e)) => {
                        tracing::debug!("[peer-debug] {} BREAK framed-error: {:?}", addr, e);
                        break;
                    }
                    None => {
                        tracing::debug!("[peer-debug] {} BREAK framed-none (peer closed)", addr);
                        break;
                    }
                }
            }
            piece = async {
                match have_rx.as_mut() {
                    // Hand the Result out instead of `.ok()`. An error here is
                    // not "nothing to send": once the torrent reaches Seeding,
                    // `release_have_tx` drops the sender, so every surviving
                    // Receiver returns Closed *immediately, forever*. With
                    // `.ok()` that became a select! arm ready on every single
                    // turn, and the body's `if let Some` silently swallowed it
                    // without disarming -- a busy loop for the rest of the
                    // session's life (up to the idle timeout, 300 s by default).
                    // Measured in prod 2026-09-13: `broadcast::recv_ref` was
                    // 5.3% of all CPU, ~11M recv/s against a legitimate Have
                    // rate of ~10^3/s.
                    Some(rx) => Some(rx.recv().await),
                    None => std::future::pending().await,
                }
            } => {
                match piece {
                    Some(Ok(piece)) => {
                        if !told_lost.overtaken(&torrent, piece) {
                            framed.send(Message::Have { piece }).await.ok();
                        }
                        // Endgame: the piece may be asked of this peer too.
                        // It is in; withdraw what is still on the wire for it.
                        let cancels = dl.on_piece_complete(piece);
                        if !cancels.is_empty() {
                            for (index, begin, length) in cancels {
                                framed
                                    .feed(Message::Cancel {
                                        index,
                                        begin,
                                        length,
                                    })
                                    .await
                                    .ok();
                            }
                            if framed.flush().await.is_err() {
                                tracing::debug!("[peer-debug] {} BREAK flush-cancels failed", addr);
                                break;
                            }
                        }
                    }
                    // The 256-slot ring overflowed and we missed some Have's.
                    // Transient, and the peer can still ask for those pieces --
                    // keep listening. (`.ok()` used to hide this too.)
                    Some(Err(tokio::sync::broadcast::error::RecvError::Lagged(n))) => {
                        crate::peer::HAVE_RX_LAGGED.fetch_add(n, Ordering::Relaxed);
                    }
                    // The sender is gone for good: the torrent is seeding and
                    // will never announce another piece on this channel.
                    // Disarm the arm so `pending()` parks it instead.
                    Some(Err(tokio::sync::broadcast::error::RecvError::Closed)) => {
                        have_rx = None;
                        crate::peer::HAVE_RX_DISARMED.fetch_add(1, Ordering::Relaxed);
                    }
                    // Unreachable: `pending()` never resolves.
                    None => {}
                }
            }
            _ = &mut choke_poll, if !is_seeding => {
                choke_poll.as_mut().reset(tokio::time::Instant::now() + CHOKE_TICK);
                // fall through — top of loop flushes pending Choke/Unchoke
                continue;
            }
            _ = &mut deadline => {
                tracing::debug!("[peer-debug] {} BREAK deadline-300s elapsed", addr);
                break;
            }
        }
    }

    let dl_total = stats.total_downloaded.load(Ordering::Relaxed);
    let ul_total = stats.total_uploaded.load(Ordering::Relaxed);
    tracing::debug!(
        "[peer-debug] {} SESSION-END dl={} ul={}",
        addr,
        dl_total,
        ul_total
    );
    dl.on_disconnect();
    dl_gate.close(&torrent.rate_chain(Dir::Down));
    ul_gate.close(&torrent.rate_chain(Dir::Up));
    // guard drops here -> peers.remove + peers_connected/interested decrement
    drop(guard);
}

#[cfg(test)]
mod idle_deadline_tests {
    use super::*;
    use bytes::Bytes;

    #[test]
    fn a_keep_alive_does_not_push_the_deadline() {
        assert!(!pushes_idle_deadline(&Message::KeepAlive, false));
    }

    #[test]
    fn a_peer_that_asks_for_data_is_alive() {
        assert!(pushes_idle_deadline(
            &Message::Request {
                index: 0,
                begin: 0,
                length: 16384
            },
            false
        ));
        assert!(pushes_idle_deadline(&Message::Interested, false));
        assert!(pushes_idle_deadline(&Message::Have { piece: 3 }, false));
    }

    #[test]
    fn every_other_frame_counts_as_activity() {
        for m in [
            Message::Choke,
            Message::Unchoke,
            Message::NotInterested,
            Message::Bitfield { data: Bytes::new() },
            Message::HaveAll,
            Message::HaveNone,
            Message::Extended {
                ext_id: 0,
                payload: Bytes::new(),
            },
            Message::Unknown {
                id: 99,
                payload: Bytes::new(),
            },
        ] {
            assert!(
                pushes_idle_deadline(&m, false),
                "{m:?} should push the deadline"
            );
        }
    }

    /// ⭐ A peer we choke while it waits for its turn has nothing to send but
    /// keep-alives. Those keep it connected while the choker holds it, or the
    /// rotation would lose it at `peer_timeout` before its turn came.
    #[test]
    fn a_keep_alive_from_a_peer_the_choker_holds_pushes_the_deadline() {
        let addr: std::net::SocketAddr = "203.0.113.1:6881".parse().unwrap();
        let s = crate::torrent::meta::PeerStats::new(addr, [1; 20], "t".into(), false, false);
        s.interested.store(true, Ordering::Relaxed);
        s.choked.store(true, Ordering::Relaxed);
        assert!(held_by_choker(&s), "interested and choked by us");
        assert!(pushes_idle_deadline(
            &Message::KeepAlive,
            held_by_choker(&s)
        ));

        s.choked.store(false, Ordering::Relaxed);
        assert!(
            !pushes_idle_deadline(&Message::KeepAlive, held_by_choker(&s)),
            "unchoked: it can ask for blocks, a keep-alive alone is idle"
        );
        s.choked.store(true, Ordering::Relaxed);
        s.interested.store(false, Ordering::Relaxed);
        assert!(
            !pushes_idle_deadline(&Message::KeepAlive, held_by_choker(&s)),
            "not interested: it is not waiting for anything from us"
        );
    }
}

#[cfg(test)]
mod metadata_serve_tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// A torrent of four metadata blocks whose store reads are counted.
    fn served(name: &str, private: bool) -> (Arc<TorrentState>, Arc<AtomicUsize>) {
        served_with_pieces(name, private, 3000) // 60 kB of hashes: four blocks
    }

    fn served_with_pieces(
        name: &str,
        private: bool,
        pieces: usize,
    ) -> (Arc<TorrentState>, Arc<AtomicUsize>) {
        let mut info = Vec::new();
        info.extend_from_slice(format!("6:lengthi{}e", pieces * 16384).as_bytes());
        info.extend_from_slice(format!("4:name{}:{name}", name.len()).as_bytes());
        info.extend_from_slice(b"12:piece lengthi16384e");
        info.extend_from_slice(format!("6:pieces{}:", pieces * 20).as_bytes());
        info.extend(std::iter::repeat_n(7u8, pieces * 20));
        if private {
            info.extend_from_slice(b"7:privatei1e");
        }
        let mut bytes = b"d4:infod".to_vec();
        bytes.extend_from_slice(&info);
        bytes.extend_from_slice(b"ee");
        let meta = crate::torrent::metainfo::parse_torrent_bytes(&bytes).unwrap();
        let t = Arc::new(TorrentState::new(
            meta,
            std::path::PathBuf::from("/tmp"),
            true,
        ));
        let reads = Arc::new(AtomicUsize::new(0));
        let counted = reads.clone();
        let _ = t.blob_source.set(Arc::new(move |_: &str| {
            counted.fetch_add(1, Ordering::SeqCst);
            Some(bytes.clone())
        }));
        (t, reads)
    }

    /// ⭐ A dict past 8 MiB used to bypass the cache: every block request then
    /// re-read and re-parsed the whole metainfo.
    #[test]
    fn a_dict_over_8_mib_is_read_from_the_store_once() {
        let (t, reads) = served_with_pieces("big-dict", false, 450_000); // ~9 MB
        assert!(t.meta.info_dict_len as usize > SERVED_DICTS_BUDGET / 4);
        for round in 0..6 {
            assert_eq!(
                kind(&serve_metadata_block(&t, round)),
                extension::METADATA_DATA
            );
        }
        assert_eq!(reads.load(Ordering::SeqCst), 1);
    }

    fn kind(reply: &[u8]) -> i64 {
        extension::parse_metadata_message(reply).unwrap().msg_type
    }

    fn has_upload_only(payload: &[u8]) -> bool {
        payload
            .windows(b"11:upload_onlyi1e".len())
            .any(|w| w == b"11:upload_onlyi1e")
    }

    #[test]
    fn bep21_upload_only_gating() {
        let (public, _) = served("p.bin", false);
        public.seed_only.store(true, Ordering::Relaxed);
        let p = our_ext_handshake(&public, true, 6881, false).unwrap();
        assert!(has_upload_only(&p), "seed-only and incomplete: advertised");
        let p = our_ext_handshake(&public, true, 6881, true).unwrap();
        assert!(!has_upload_only(&p), "already seeding: not advertised");

        public.seed_only.store(false, Ordering::Relaxed);
        let p = our_ext_handshake(&public, true, 6881, false).unwrap();
        assert!(!has_upload_only(&p), "not seed-only: not advertised");
        // Its files are all skipped but those it holds: the same partial seed.
        skip_what_is_missing(&public);
        let p = our_ext_handshake(&public, true, 6881, false).unwrap();
        assert!(has_upload_only(&p), "wanted files held: advertised");

        // A private torrent says it too, and still names no extension.
        let (private, _) = served("p2.bin", true);
        skip_what_is_missing(&private);
        let p = our_ext_handshake(&private, true, 6881, false).unwrap();
        assert!(has_upload_only(&p));
        assert_eq!(
            our_ext_handshake(&private, true, 0, false).as_deref(),
            Some(&b"d1:mde11:upload_onlyi1ee"[..])
        );
    }

    /// Two files of one piece: the first held, the second skipped.
    fn skip_what_is_missing(t: &TorrentState) {
        use crate::torrent::piece_picker::{DownloadOrder, PickOrder};
        let two = |i: u64| crate::torrent::meta::FileEntry {
            path: std::path::PathBuf::from(format!("f{i}")),
            length: 16,
            offset: i * 16,
        };
        let o = DownloadOrder {
            file_prio: vec![1, 0],
            ..Default::default()
        };
        let mut picker = crate::torrent::piece_picker::PiecePicker::new(2);
        picker.set_order(PickOrder::build(&o, &[two(0), two(1)], 16, 2));
        picker.set_have(0);
        let slot = t.picker.get_or_init(|| {
            Arc::new(std::sync::Mutex::new(
                crate::torrent::piece_picker::PiecePicker::new(2),
            ))
        });
        *slot.lock().unwrap() = picker;
        t.status
            .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
    }

    /// ⭐ A private torrent says it is a partial seed only while it is one, with
    /// a listen port or without, and offers no extension with it.
    #[test]
    fn bep21_a_private_torrent_says_upload_only_while_it_is_a_partial_seed() {
        let (private, _) = served("q.bin", true);
        let said = |port, seeding| our_ext_handshake(&private, true, port, seeding);
        assert!(
            !has_upload_only(&said(6881, false).unwrap()),
            "it downloads"
        );
        assert!(said(0, false).is_none(), "no port and nothing to say");

        private.seed_only.store(true, Ordering::Relaxed);
        assert!(has_upload_only(&said(6881, false).unwrap()));
        assert_eq!(
            said(0, false).as_deref(),
            Some(&b"d1:mde11:upload_onlyi1ee"[..]),
            "it names no port, so it needs none"
        );
        assert!(!has_upload_only(&said(6881, true).unwrap()), "complete");
        assert!(said(0, true).is_none(), "complete, no port");
        assert!(
            our_ext_handshake(&private, false, 6881, false).is_none(),
            "the peer does not speak BEP 10"
        );
    }

    /// ⭐ A private torrent tells its peers how much they may ask, and nothing
    /// that finds peers or hands out the torrent: every key it sends is here.
    #[test]
    fn a_private_torrents_handshake_names_no_extension() {
        let (private, _) = served("said.bin", true);
        let p = our_ext_handshake(&private, true, 6881, true).expect("a handshake is sent");
        let agent = crate::config::user_agent();
        assert_eq!(
            String::from_utf8(p).unwrap(),
            format!("d1:mde1:pi6881e4:reqqi2000e1:v{}:{agent}e", agent.len())
        );
        assert!(our_ext_handshake(&private, false, 6881, true).is_none());
        assert!(our_ext_handshake(&private, true, 0, true).is_none());
    }

    /// Whatever a peer offers or asks on a private torrent, our handshake is
    /// the only extended message it ever gets.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_private_session_sends_its_handshake_and_no_other_extended_message() {
        let (private, _) = served("quiet.bin", true);
        private
            .status
            .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
        let framed = |s| {
            Framed::new(
                CryptoStream::plain(crate::peer::PeerTransport::Tcp(s)),
                BtCodec::new(),
            )
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let session = tokio::spawn(async move {
            let (s, addr) = listener.accept().await.unwrap();
            let disk = Arc::new(DiskManager::new(4));
            run(
                framed(s),
                addr,
                private,
                disk,
                [7u8; 20],
                [9u8; 20],
                false,
                true,
                true,
                None,
                6881,
                false,
            )
            .await;
        });
        let mut c = framed(tokio::net::TcpStream::connect(at).await.unwrap());
        for (ext_id, payload) in [
            (
                0,
                &b"d1:md12:ut_holepunchi4e11:ut_metadatai3e6:ut_pexi1eee"[..],
            ),
            (
                extension::OUR_UT_METADATA_ID,
                &b"d8:msg_typei0e5:piecei0ee"[..],
            ),
        ] {
            c.send(Message::Extended {
                ext_id,
                payload: Bytes::from_static(payload),
            })
            .await
            .unwrap();
        }
        let mut ids = Vec::new();
        let end = tokio::time::Instant::now() + Duration::from_secs(2);
        while let Ok(m) = tokio::time::timeout_at(end, c.next()).await {
            if let Message::Extended { ext_id, .. } = m.expect("the session ended").unwrap() {
                ids.push(ext_id);
            }
        }
        assert_eq!(ids, [0], "our handshake, once, and nothing else");
        drop(c);
        let _ = tokio::time::timeout(Duration::from_secs(5), session).await;
    }

    #[test]
    fn bep21_a_peers_upload_only_is_recorded_and_cleared() {
        let policy = extension::PeerPolicy::default();
        let stats = PeerStats::new(
            "127.0.0.1:6881".parse().unwrap(),
            [1u8; 20],
            "test".into(),
            false,
            false,
        );
        let apply = |payload: &[u8]| {
            let parsed = extension::parse_extension_handshake_full(payload, &policy).unwrap();
            record_ext_handshake(&stats, &parsed);
            stats.upload_only.load(Ordering::Relaxed)
        };
        assert!(
            !stats.upload_only.load(Ordering::Relaxed),
            "unknown at first"
        );
        assert!(apply(b"d1:md11:ut_metadatai3ee11:upload_onlyi1ee"));
        assert!(!apply(b"d1:md11:ut_metadatai3ee11:upload_onlyi0ee"));
        assert!(apply(b"d1:md11:ut_metadatai3ee11:upload_onlyi1ee"));
        assert!(!apply(b"d1:md11:ut_metadatai3eee"));
    }

    #[test]
    fn a_public_torrent_serves_its_info_dict() {
        let (t, _) = served("public.bin", false);
        assert_eq!(kind(&serve_metadata_block(&t, 0)), extension::METADATA_DATA);
    }

    /// ⭐ A private torrent's metainfo is handed out by its site, to its
    /// members; a peer that only knows the hash does not get it from us.
    #[test]
    fn a_private_torrent_does_not_hand_out_its_info_dict() {
        let (t, reads) = served("private.bin", true);
        assert_eq!(
            kind(&serve_metadata_block(&t, 0)),
            extension::METADATA_REJECT
        );
        assert_eq!(reads.load(Ordering::SeqCst), 0, "nothing was read for it");
    }

    #[test]
    fn a_block_past_the_end_is_refused_without_reading_the_store() {
        let (t, reads) = served("past-end.bin", false);
        assert_eq!(
            kind(&serve_metadata_block(&t, 999)),
            extension::METADATA_REJECT
        );
        assert_eq!(reads.load(Ordering::SeqCst), 0);
    }

    /// Asking for every block, and again, reads the metainfo once.
    #[test]
    fn a_peer_asking_again_and_again_costs_one_store_read() {
        let (t, reads) = served("again.bin", false);
        for round in 0..50u32 {
            assert_eq!(
                kind(&serve_metadata_block(&t, round % 4)),
                extension::METADATA_DATA
            );
        }
        assert_eq!(reads.load(Ordering::SeqCst), 1);
    }
}

#[cfg(test)]
mod request_bounds_tests {
    use super::*;

    const PIECE: u32 = 16384;
    /// Two whole pieces and a last one of 100 bytes.
    const TOTAL: u32 = 2 * PIECE + 100;

    /// A seeding torrent that has every piece, with an unchoked peer.
    fn seeding() -> (Arc<TorrentState>, PeerStats) {
        let mut info =
            format!("d6:lengthi{TOTAL}e4:name9:bound.bin12:piece lengthi{PIECE}e6:pieces60:")
                .into_bytes();
        info.extend([3u8; 60]);
        info.push(b'e');
        let mut bytes = b"d4:info".to_vec();
        bytes.extend(info);
        bytes.push(b'e');
        let meta = crate::torrent::metainfo::parse_torrent_bytes(&bytes).unwrap();
        assert_eq!(meta.num_pieces(), 3);
        let t = Arc::new(TorrentState::new(
            meta,
            std::path::PathBuf::from("/tmp"),
            true,
        ));
        t.status
            .store(TorrentStatus::Seeding as u8, Ordering::Relaxed);
        let stats = PeerStats::new(
            "192.168.99.7:6881".parse().unwrap(),
            [1u8; 20],
            "test".into(),
            false,
            false,
        );
        stats.choked.store(false, Ordering::Relaxed);
        (t, stats)
    }

    fn ask(t: &TorrentState, s: &PeerStats, index: u32, begin: u32, length: u32) -> bool {
        may_serve(t, s, index, begin, length)
    }

    /// A seeding torrent whose engine runs the choker.
    fn rationed() -> (Arc<TorrentState>, PeerStats) {
        let (t, s) = seeding();
        let policy = crate::peer::extension::PeerPolicy::default();
        policy.set_choking(true);
        policy.set_unchoke_slots(4);
        assert!(t.policy.set(Arc::new(policy)).is_ok());
        (t, s)
    }

    /// A peer that never said it is interested is not served while the choker
    /// rations the upload, and is once it says so.
    #[test]
    fn a_peer_that_is_not_interested_is_not_served_under_the_choker() {
        let (t, s) = rationed();
        s.interested.store(false, Ordering::Relaxed);
        assert!(!ask(&t, &s, 0, 0, PIECE), "unchoked but not interested");
        s.interested.store(true, Ordering::Relaxed);
        assert!(ask(&t, &s, 0, 0, PIECE), "interested and unchoked");
    }

    /// Without the choker nothing changes: the peer is served as before.
    #[test]
    fn without_the_choker_interest_is_not_asked_for() {
        let (t, s) = seeding();
        s.interested.store(false, Ordering::Relaxed);
        assert!(ask(&t, &s, 0, 0, PIECE));
    }

    #[test]
    fn a_request_inside_the_torrent_is_served() {
        let (t, s) = seeding();
        assert!(ask(&t, &s, 0, 0, PIECE), "a whole first piece");
        assert!(ask(&t, &s, 1, PIECE - 1, 1), "the last byte of a piece");
        assert!(ask(&t, &s, 2, 0, 100), "the short last piece, whole");
        assert!(ask(&t, &s, 2, 50, 50), "the end of the short last piece");
    }

    /// ⭐ A seeding torrent "has" every index, so only the bounds stand between
    /// a peer's numbers and the disk layer.
    #[test]
    fn a_piece_index_past_the_end_is_refused() {
        let (t, s) = seeding();
        assert!(!ask(&t, &s, 3, 0, 1), "the first index past the end");
        assert!(!ask(&t, &s, 3, 0, PIECE), "a whole block of it");
        assert!(
            !ask(&t, &s, u32::MAX, 0, 1),
            "an index at the top of the range"
        );
    }

    #[test]
    fn a_block_past_the_end_of_its_piece_is_refused() {
        let (t, s) = seeding();
        assert!(!ask(&t, &s, 0, PIECE, 1), "a block starting past its piece");
        assert!(
            !ask(&t, &s, 0, PIECE - 1, 2),
            "a block running one byte past its piece"
        );
        assert!(
            !ask(&t, &s, 2, 0, 101),
            "past the end of the short last piece"
        );
        assert!(
            !ask(&t, &s, 2, 100, 1),
            "starting at the end of the last piece"
        );
    }

    /// `begin + length` must be added wide: as a u32 it wraps back into range.
    #[test]
    fn a_begin_and_length_that_wrap_are_refused() {
        let (t, s) = seeding();
        assert!(
            !ask(&t, &s, 0, u32::MAX, PIECE),
            "begin + length wrapping a u32"
        );
        assert!(!ask(&t, &s, 0, u32::MAX - 100, 200), "a smaller wrap");
        assert!(
            !ask(&t, &s, 0, u32::MAX, 1),
            "a begin at the top of the range"
        );
    }

    /// ⭐ Seed only bars requests, not serving: an incomplete torrent hands out
    /// the piece it holds and still refuses the one it does not.
    #[test]
    fn a_seed_only_torrent_serves_the_pieces_it_holds() {
        let (seed, s) = seeding();
        let t = Arc::new(TorrentState::new(
            seed.meta.clone(),
            std::path::PathBuf::from("/tmp"),
            false,
        ));
        t.status
            .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
        t.picker.get().unwrap().lock().unwrap().set_have(0);
        t.seed_only.store(true, Ordering::Relaxed);
        assert!(ask(&t, &s, 0, 0, PIECE), "the piece it holds is served");
        assert!(!ask(&t, &s, 1, 0, PIECE), "the one it lacks is not");
    }

    #[test]
    fn an_empty_block_is_refused() {
        let (t, s) = seeding();
        assert!(!ask(&t, &s, 0, 0, 0));
    }
}

#[cfg(test)]
mod outgoing_pex_tests {
    use super::*;

    fn peer(addr: &str, claims: u16, outbound: bool) -> Arc<PeerStats> {
        let mut p = PeerStats::new(
            addr.parse().unwrap(),
            [0u8; 20],
            String::new(),
            false,
            false,
        );
        p.outbound = outbound;
        p.listen_port.store(claims, Ordering::Relaxed);
        Arc::new(p)
    }

    fn told(recipient: &str, others: Vec<Arc<PeerStats>>) -> Vec<String> {
        let bytes = b"d4:infod6:lengthi16384e4:name1:x12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaaee";
        let meta = crate::torrent::metainfo::parse_torrent_bytes(bytes).unwrap();
        let torrent = TorrentState::new(meta, std::path::PathBuf::from("/tmp"), true);
        let to = peer(recipient, 0, false);
        torrent.peers.insert(to.addr, to.clone());
        for p in others {
            torrent.peers.insert(p.addr, p);
        }
        let mut out: Vec<String> = pex_swarm(&torrent, &to)
            .into_iter()
            .map(|a| a.to_string())
            .collect();
        out.sort();
        out
    }

    fn crowd() -> Vec<Arc<PeerStats>> {
        vec![
            peer("127.0.0.1:40000", 9999, false),
            peer("192.168.50.7:40001", 7777, false),
            // One host, three connections, three claimed ports.
            peer("8.8.8.8:40002", 80, false),
            peer("8.8.8.8:40003", 25, false),
            peer("8.8.8.8:40004", 443, false),
            // Dialled: the port we reached, not the one it claims.
            peer("1.1.1.1:6881", 22, true),
        ]
    }

    #[test]
    fn an_internet_peer_is_told_no_local_address_and_one_claimed_port_per_host() {
        assert_eq!(
            told("9.9.9.9:5000", crowd()), // leak-ok
            ["1.1.1.1:6881", "8.8.8.8:25"]
        );
    }

    #[test]
    fn a_local_peer_is_still_told_of_its_neighbours() {
        assert_eq!(
            told("192.168.50.2:5000", crowd()),
            ["1.1.1.1:6881", "192.168.50.7:7777", "8.8.8.8:25"]
        );
    }
}

#[cfg(test)]
mod checked_before_upload_tests {
    use super::*;
    use crate::torrent::TorrentManager;
    use futures::{SinkExt, StreamExt};
    use sha1::{Digest, Sha1};

    const PIECE: usize = 32 * 1024;

    fn plain(s: tokio::net::TcpStream) -> Framed<CryptoStream, BtCodec> {
        Framed::new(
            CryptoStream::plain(crate::peer::PeerTransport::Tcp(s)),
            BtCodec::new(),
        )
    }

    /// The bytes of a `.torrent` naming one file, `p.bin`, holding `content`.
    fn torrent_of(content: &[u8]) -> Vec<u8> {
        let hashes: Vec<u8> = content
            .chunks(PIECE)
            .flat_map(|c| Sha1::digest(c).to_vec())
            .collect();
        let mut bytes = format!(
            "d4:infod6:lengthi{}e4:name5:p.bin12:piece lengthi{PIECE}e6:pieces{}:",
            content.len(),
            hashes.len()
        )
        .into_bytes();
        bytes.extend_from_slice(&hashes);
        bytes.extend_from_slice(b"ee");
        bytes
    }

    /// Torrents of one manager, all saved in the same folder.
    struct Shelf {
        root: std::path::PathBuf,
        disk: Arc<DiskManager>,
        mgr: Arc<TorrentManager>,
        blobs: Arc<std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>>,
        /// Serve as to an encrypted peer: never by sendfile, so through the
        /// read cache.
        buffered: bool,
    }

    impl Shelf {
        fn new(tag: &str) -> Shelf {
            let root =
                std::env::temp_dir().join(format!("typhon-upcheck-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("data")).unwrap();
            let disk = Arc::new(DiskManager::new(16));
            let mgr = Arc::new(TorrentManager::new(
                root.join("data").to_string_lossy().into_owned(),
                root.join("resume").to_string_lossy().into_owned(),
                disk.clone(),
            ));
            let blobs: Arc<std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>> =
                Default::default();
            let from = blobs.clone();
            mgr.set_blob_source(Arc::new(move |ih: &str| {
                from.lock().unwrap().get(&ih.to_lowercase()).cloned()
            }));
            Shelf {
                root,
                disk,
                mgr,
                blobs,
                buffered: false,
            }
        }

        fn file(&self) -> std::path::PathBuf {
            self.root.join("data").join("p.bin")
        }

        /// Add the torrent of `content` without a check, seeding.
        fn trust(&self, content: &[u8]) -> Arc<TorrentState> {
            let bytes = torrent_of(content);
            let hex: String = Sha1::digest(&bytes[7..bytes.len() - 1])
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            self.blobs.lock().unwrap().insert(hex, bytes.clone());
            let data = self.root.join("data");
            let (ih, _) = self
                .mgr
                .add_torrent_bytes(&bytes, data.to_str().unwrap(), false, true)
                .unwrap();
            let t = self.mgr.get(&ih).unwrap();
            t.status
                .store(TorrentStatus::Seeding as u8, Ordering::Relaxed);
            t
        }

        /// Ask a real session, over a real socket, for the first block of each
        /// of `pieces` of `t`. True for a piece that came, with the bytes of
        /// `content`; false for one refused.
        async fn ask(&self, t: &Arc<TorrentState>, content: &[u8], pieces: &[u32]) -> Vec<bool> {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let at = listener.local_addr().unwrap();
            let served = t.clone();
            let disk = self.disk.clone();
            let buffered = self.buffered;
            let server = tokio::spawn(async move {
                let (s, addr) = listener.accept().await.unwrap();
                run(
                    plain(s),
                    addr,
                    served,
                    disk,
                    [7u8; 20],
                    [9u8; 20],
                    buffered,
                    true,
                    false,
                    None,
                    0,
                    false,
                )
                .await;
            });
            let mut c = plain(tokio::net::TcpStream::connect(at).await.unwrap());
            c.send(Message::Interested).await.unwrap();
            let mut out = Vec::new();
            for index in pieces {
                c.send(Message::Request {
                    index: *index,
                    begin: 0,
                    length: 16384,
                })
                .await
                .unwrap();
                let came = tokio::time::timeout(Duration::from_secs(10), async {
                    loop {
                        match c.next().await.expect("the session ended").unwrap() {
                            Message::Piece { index: i, data, .. } if i == *index => {
                                let from = i as usize * PIECE;
                                assert!(
                                    data[..] == content[from..from + 16384],
                                    "piece {i} was sent with bytes that are not the torrent's"
                                );
                                return true;
                            }
                            Message::Reject { index: i, .. } if i == *index => return false,
                            _ => {}
                        }
                    }
                })
                .await
                .expect("no answer to a request");
                out.push(came);
            }
            drop(c);
            let _ = tokio::time::timeout(Duration::from_secs(5), server).await;
            out
        }
    }

    impl Drop for Shelf {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// ⭐ A block held back by an upload cap goes out when its slot comes,
    /// however short the wait. A slot that came before the timer was armed
    /// used to be forgotten, and the session slept with the peer's requests in
    /// hand until that peer said something.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_capped_session_never_sleeps_over_requests_it_holds() {
        const ROUND: u32 = 400;
        let shelf = Shelf::new("capped");
        let bytes = content();
        std::fs::write(shelf.file(), &bytes).unwrap();
        let t = shelf.trust(&bytes);
        // A block every quarter of a millisecond.
        t.set_rate_limits(Some(4 << 20), None);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let disk = shelf.disk.clone();
        let server = tokio::spawn(async move {
            let (s, addr) = listener.accept().await.unwrap();
            run(
                plain(s),
                addr,
                t,
                disk,
                [7u8; 20],
                [9u8; 20],
                false,
                true,
                false,
                None,
                0,
                false,
            )
            .await;
        });
        let mut c = plain(tokio::net::TcpStream::connect(at).await.unwrap());
        c.send(Message::Interested).await.unwrap();
        for round in 0..20 {
            for i in 0..ROUND {
                c.feed(Message::Request {
                    index: i % 3,
                    begin: i * 8,
                    length: 1024,
                })
                .await
                .unwrap();
            }
            c.flush().await.unwrap();
            let mut served = 0;
            while served < ROUND {
                match tokio::time::timeout(Duration::from_secs(5), c.next()).await {
                    Ok(Some(Ok(Message::Piece { .. }))) => served += 1,
                    Ok(Some(Ok(Message::Reject { .. }))) => panic!("a request was refused"),
                    Ok(Some(Ok(_))) => {}
                    Ok(end) => panic!("the session ended: {end:?}"),
                    Err(_) => panic!("round {round}: silent after {served} blocks of {ROUND}"),
                }
            }
        }
        drop(c);
        let _ = tokio::time::timeout(Duration::from_secs(5), server).await;
    }

    /// Under an upload cap, send as many requests as the session's own
    /// handshake says it takes, all at once. `(announced, served, refused)`.
    /// `beyond`: how many more than it says. `cap` in bytes/s.
    async fn ask_all_it_takes(tag: &str, fast_ext: bool, beyond: u32, cap: u64) -> (u32, u32, u32) {
        let shelf = Shelf::new(tag);
        let bytes = content();
        std::fs::write(shelf.file(), &bytes).unwrap();
        let t = shelf.trust(&bytes);
        t.set_rate_limits(Some(cap), None);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let disk = shelf.disk.clone();
        let server = tokio::spawn(async move {
            let (s, addr) = listener.accept().await.unwrap();
            run(
                plain(s),
                addr,
                t,
                disk,
                [7u8; 20],
                [9u8; 20],
                false,
                fast_ext,
                true,
                None,
                6881,
                false,
            )
            .await;
        });
        let mut c = plain(tokio::net::TcpStream::connect(at).await.unwrap());
        c.send(Message::Interested).await.unwrap();
        let mut announced = None;
        while announced.is_none() {
            let message = tokio::time::timeout(Duration::from_secs(10), c.next())
                .await
                .expect("no handshake")
                .expect("the session ended")
                .unwrap();
            if let Message::Extended { ext_id: 0, payload } = message {
                let hs = crate::peer::extension::parse_extension_handshake_full(
                    &payload,
                    &crate::peer::extension::DEFAULT_POLICY,
                )
                .unwrap();
                announced = Some(hs.reqq.expect("we say how many we take"));
            }
        }
        let announced = announced.unwrap();
        // 1 KiB each, no two alike.
        for i in 0..announced + beyond {
            c.feed(Message::Request {
                index: i % 3,
                begin: i / 3 * 8,
                length: 1024,
            })
            .await
            .unwrap();
        }
        c.flush().await.unwrap();
        let (mut served, mut refused) = (0, 0);
        while served + refused < announced + beyond {
            match tokio::time::timeout(Duration::from_secs(3), c.next()).await {
                Ok(Some(Ok(Message::Piece { .. }))) => served += 1,
                Ok(Some(Ok(Message::Reject { .. }))) => refused += 1,
                Ok(Some(Ok(_))) => {}
                // Nothing more comes: without the fast extension a refusal
                // is a silence.
                Err(_) => break,
                Ok(end) => panic!("the session ended after {served} blocks: {end:?}"),
            }
        }
        drop(c);
        let _ = tokio::time::timeout(Duration::from_secs(5), server).await;
        (announced, served, refused)
    }

    /// ⭐ A peer far away needs many requests waiting to keep its line full:
    /// we say 2000, as other clients do, and serve every one of them even
    /// when a cap makes them wait.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn every_request_we_say_we_take_is_served_under_a_cap() {
        assert_eq!(
            ask_all_it_takes("reqq-fast", true, 0, 512 * 1024).await,
            (2000, 2000, 0)
        );
    }

    /// The same for a peer we could not even tell.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn every_request_we_say_we_take_is_served_without_the_fast_extension() {
        assert_eq!(
            ask_all_it_takes("reqq-plain", false, 0, 512 * 1024).await,
            (2000, 2000, 0)
        );
    }

    /// The memory of a long queue goes once it is empty, not before.
    #[test]
    fn an_emptied_request_queue_gives_its_memory_back() {
        let mut q: std::collections::VecDeque<_> = (0..MAX_DEFERRED_REQUESTS as u32)
            .map(|i| (0, i, 1024))
            .collect();
        q.truncate(1);
        give_back_if_empty(&mut q);
        assert_eq!(q.len(), 1, "a request still waiting is kept");
        q.clear();
        give_back_if_empty(&mut q);
        assert_eq!(q.capacity(), 0);
    }

    /// Past the number, a request is refused and not kept: the list stays
    /// bounded whatever a peer sends.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_request_past_what_we_say_we_take_is_refused() {
        // At 100 bytes/s a burst of 33 blocks leaves at once, then one every
        // ten seconds: none while the refusals are counted.
        let (announced, served, refused) = ask_all_it_takes("reqq-past", true, 100, 100).await;
        assert_eq!((announced, served, refused), (2000, 33, 67));
    }

    fn content() -> Vec<u8> {
        (0..3 * PIECE).map(|i| (i % 249) as u8).collect()
    }

    /// What a torrent added without a check over `on_disk` answers.
    async fn answers(tag: &str, on_disk: impl Fn(&mut Vec<u8>), pieces: &[u32]) -> Vec<bool> {
        let shelf = Shelf::new(tag);
        let mut disk_bytes = content();
        on_disk(&mut disk_bytes);
        std::fs::write(shelf.file(), &disk_bytes).unwrap();
        let t = shelf.trust(&content());
        shelf.ask(&t, &content(), pieces).await
    }

    #[tokio::test]
    async fn a_whole_file_is_served() {
        let got = answers("good", |_| {}, &[0, 1, 2, 0]).await;
        assert_eq!(got, [true, true, true, true]);
    }

    /// The false byte is past the block asked for: the block alone looks
    /// right, the piece is not.
    #[tokio::test]
    async fn a_piece_that_does_not_match_is_refused_and_the_others_served() {
        let got = answers("bad", |d| d[2 * PIECE - 1] ^= 1, &[0, 1, 2]).await;
        assert_eq!(got, [true, false, true]);
    }

    /// Two torrents of the same file name and size, one byte apart, the second
    /// added without a check over the first one's file. It sends nothing
    /// false, a recheck then finds what it lacks, and what it fetches is not
    /// written over the first one's file, which is still served whole.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_second_torrent_of_the_same_file_sends_nothing_false_and_leaves_the_first_whole() {
        let shelf = Shelf::new("twins");
        let first = content();
        let mut second = first.clone();
        second[2 * PIECE - 1] ^= 1;
        std::fs::write(shelf.file(), &first).unwrap();
        shelf
            .disk
            .set_claim_probe(Arc::new(|_| ["p.bin".into()].into_iter().collect()));
        let a = shelf.trust(&first);
        let b = shelf.trust(&second);
        assert_ne!(a.info_hash, b.info_hash);

        assert_eq!(
            shelf.ask(&b, &second, &[0, 1, 2]).await,
            [true, false, true]
        );

        shelf.mgr.recheck(&b.info_hash).unwrap();
        for _ in 0..1000 {
            if !b.rechecking.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            !b.rechecking.load(Ordering::SeqCst),
            "the check never ended"
        );
        {
            let p = b.picker.get().unwrap().lock().unwrap();
            assert_eq!(p.num_have(), 2, "the recheck saw the false piece");
        }

        let piece = second[PIECE..2 * PIECE].to_vec();
        let why = shelf.disk.write_piece(&b, 1, piece).await.unwrap_err();
        assert!(why.starts_with("refused to overwrite"), "{why}");
        assert!(
            std::fs::read(shelf.file()).unwrap() == first,
            "the first torrent's file was written to"
        );
        assert_eq!(shelf.ask(&a, &first, &[0, 1, 2]).await, [true; 3]);
        assert_eq!(shelf.ask(&b, &second, &[0, 2]).await, [true; 2]);
    }

    /// Three pieces of one read-cache slice, the middle one false on disk.
    /// Reading around the first request brings the false bytes in memory: they
    /// are not sent, the pieces on both sides are, and once the piece is
    /// written right the new bytes go out, not the ones read before.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_false_piece_read_around_a_request_is_not_sent_before_or_after_its_repair() {
        let mut shelf = Shelf::new("around");
        shelf.buffered = true;
        let good = content();
        let mut on_disk = good.clone();
        on_disk[PIECE] ^= 1;
        std::fs::write(shelf.file(), &on_disk).unwrap();
        // Written long ago: a file just written is not judged yet.
        std::fs::File::options()
            .write(true)
            .open(shelf.file())
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(3600))
            .unwrap();
        let t = shelf.trust(&good);

        assert_eq!(shelf.ask(&t, &good, &[0, 1, 2]).await, [true, false, true]);
        assert!(!t.picker.get().unwrap().lock().unwrap().has_piece(1));
        assert_eq!(shelf.ask(&t, &good, &[2, 0]).await, [true, true]);

        let piece = good[PIECE..2 * PIECE].to_vec();
        assert!(shelf.disk.write_piece(&t, 1, piece).await.unwrap());
        t.picker.get().unwrap().lock().unwrap().set_have(1);
        assert_eq!(shelf.ask(&t, &good, &[0, 1, 2]).await, [true; 3]);
    }
}

#[cfg(test)]
mod stalled_write_tests {
    use super::*;
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpSocket;

    fn seeding() -> Arc<TorrentState> {
        let bytes = b"d4:infod6:lengthi16384e4:name1:x12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaaee";
        let meta = crate::torrent::metainfo::parse_torrent_bytes(bytes).unwrap();
        let t = TorrentState::new(meta, std::path::PathBuf::from("/tmp"), true);
        t.status
            .store(TorrentStatus::Seeding as u8, Ordering::Relaxed);
        t.files_checked.store(2, Ordering::SeqCst);
        Arc::new(t)
    }

    /// A session whose peer asks for refused blocks without ever reading the
    /// answers, until it is blocked on writing one. Returns its task and the
    /// peer's end, still open.
    async fn blocked(
        t: &Arc<TorrentState>,
    ) -> (tokio::task::JoinHandle<()>, tokio::net::TcpStream) {
        let l = TcpSocket::new_v4().unwrap();
        l.set_send_buffer_size(4096).unwrap();
        l.set_recv_buffer_size(4096).unwrap();
        l.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let l = l.listen(1).unwrap();
        let c = TcpSocket::new_v4().unwrap();
        c.set_recv_buffer_size(4096).unwrap();
        c.set_send_buffer_size(4096).unwrap();
        let (c, s) = tokio::join!(c.connect(l.local_addr().unwrap()), l.accept());
        let (mut c, (s, addr)) = (c.unwrap(), s.unwrap());
        let framed = Framed::new(
            CryptoStream::plain(crate::peer::transport::PeerTransport::Tcp(s)),
            BtCodec::new(),
        );
        let task = tokio::spawn(run(
            framed,
            addr,
            t.clone(),
            Arc::new(DiskManager::new(4)),
            [7u8; 20],
            [9u8; 20],
            false,
            true,
            false,
            None,
            0,
            false,
        ));
        // Request { 0, 0, 0 }: an empty block, always refused.
        let mut ask = [0u8; 17];
        (ask[3], ask[4]) = (13, 6);
        // What went out of the current one: a write given up on is resumed.
        let (mut quiet, mut out) = (0, 0);
        while quiet < 5 {
            match tokio::time::timeout(Duration::from_secs(1), c.write(&ask[out..])).await {
                Ok(n) => {
                    out = (out + n.unwrap()) % ask.len();
                    quiet = 0;
                }
                Err(_) => {
                    quiet += 1;
                    // The kernel runs on real time, the test does not.
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        }
        assert!(!task.is_finished());
        (task, c)
    }

    /// ⭐ A peer that stops reading cannot keep its session: blocked on any
    /// answer, it still ends when the torrent is removed or paused, when it is
    /// evicted, and when nothing happens at all.
    #[tokio::test(start_paused = true)]
    async fn a_session_blocked_on_a_write_still_ends() {
        type Act = fn(&Arc<TorrentState>);
        let cases: [(&str, Act); 4] = [
            ("removed", |t| t.is_removed.store(true, Ordering::Relaxed)),
            ("paused", |t| t.is_paused.store(true, Ordering::Relaxed)),
            ("evicted", |t| {
                t.peers.for_each(|p| assert!(p.evict(t)));
            }),
            ("left alone", |_| {}),
        ];
        let mut kept = Vec::new();
        for (name, act) in cases {
            let t = seeding();
            let (task, _open) = blocked(&t).await;
            act(&t);
            let end = tokio::time::timeout(Duration::from_secs(900), task).await;
            if end.is_err() || !t.peers.is_empty() {
                kept.push(name);
            }
        }
        assert!(
            kept.is_empty(),
            "sessions still there after 15 min: {kept:?}"
        );
    }
}

/// How many blocks a real session asks of a peer that is far away.
#[cfg(test)]
mod far_peer_tests {
    use super::*;
    use crate::torrent::meta::TorrentMeta;
    use tokio::io::AsyncWriteExt;
    use tokio_util::codec::Encoder;

    const BLOCK: u32 = 16384;

    /// A session downloading from a peer that holds everything, says it keeps
    /// `reqq` requests, and answers what it was asked 50 ms later. The most
    /// requests it had waiting at once, over a second and a half.
    async fn most_waiting(reqq: Option<u32>) -> usize {
        far_peer(reqq).await.0
    }

    /// `most_waiting`, then the blocks sent, and how many times the session
    /// read from and wrote to its socket.
    async fn far_peer(reqq: Option<u32>) -> (usize, usize, usize, usize) {
        // Pieces of 64 MiB: none completes here, so no hash is asked for.
        let meta = TorrentMeta {
            info_hash: [7u8; 20],
            name: "far".into(),
            num_pieces: 2,
            piece_length: 64 << 20,
            total_size: 128 << 20,
            files: Vec::new(),
            trackers: Vec::new(),
            url_list: Vec::new(),
            private: true,
            multi_file: false,
            info_dict_len: 0,
            v2: false,
            renames: Default::default(),
        };
        let t = Arc::new(TorrentState::new(meta, std::env::temp_dir(), false));
        t.status
            .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let framed = |s| {
            Framed::new(
                CryptoStream::plain(crate::peer::PeerTransport::Tcp(s)),
                BtCodec::new(),
            )
        };
        let calls = Arc::<crate::crypto::stream::Calls>::default();
        let counted = calls.clone();
        let session = tokio::spawn(async move {
            let (s, addr) = listener.accept().await.unwrap();
            let disk = Arc::new(DiskManager::new(4));
            let mut ours = framed(s);
            ours.get_mut().calls = counted;
            run(
                ours, addr, t, disk, [7u8; 20], [9u8; 20], false, true, true, None, 0, false,
            )
            .await;
        });
        let mut c = framed(tokio::net::TcpStream::connect(at).await.unwrap());
        c.send(Message::Bitfield {
            data: vec![0b1100_0000].into(),
        })
        .await
        .unwrap();
        if let Some(n) = reqq {
            c.send(Message::Extended {
                ext_id: 0,
                payload: format!("d1:mde4:reqqi{n}ee").into_bytes().into(),
            })
            .await
            .unwrap();
        }
        c.send(Message::Unchoke).await.unwrap();
        let end = tokio::time::Instant::now() + Duration::from_millis(1500);
        let (mut most, mut sent) = (0, 0);
        while tokio::time::Instant::now() < end {
            let mut asked = Vec::new();
            let answer_at = tokio::time::Instant::now() + Duration::from_millis(50);
            while let Ok(m) = tokio::time::timeout_at(answer_at, c.next()).await {
                if let Message::Request {
                    index,
                    begin,
                    length,
                } = m.expect("the session ended").unwrap()
                {
                    assert_eq!(length, BLOCK);
                    asked.push((index, begin));
                }
            }
            most = most.max(asked.len());
            sent += asked.len();
            let mut answer = bytes::BytesMut::new();
            for (index, begin) in asked {
                let data = vec![0u8; BLOCK as usize].into();
                let piece = Message::Piece { index, begin, data };
                BtCodec::new().encode(piece, &mut answer).unwrap();
            }
            c.get_mut().write_all(&answer).await.unwrap();
        }
        drop(c);
        let _ = tokio::time::timeout(Duration::from_secs(5), session).await;
        let n = |c: &std::sync::atomic::AtomicUsize| c.load(Ordering::Relaxed);
        (most, sent, n(&calls.0), n(&calls.1))
    }

    /// Every block received used to cost one write for the request it made room
    /// for, and nearly one read: a third of a fast download's time went there.
    /// One thread, so the peer's whole answer is there when the session reads.
    #[tokio::test]
    async fn blocks_that_come_together_are_read_and_asked_for_together() {
        let (_, blocks, reads, writes) = far_peer(Some(240)).await;
        assert!(blocks > 1000, "{blocks} blocks only");
        assert!(
            writes * 4 < blocks && reads * 4 < blocks,
            "{blocks} blocks took {reads} reads and {writes} writes"
        );
    }

    /// ⭐ 32 requests at a time held a peer 50 ms away to 10 MB/s, whatever its
    /// line. One that keeps up is asked for as many as it says it takes.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_far_peer_that_keeps_up_is_asked_for_all_it_takes() {
        assert_eq!(most_waiting(Some(120)).await, 120);
    }

    /// A peer that says nothing may drop what it did not expect.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_peer_that_does_not_say_is_asked_as_before() {
        assert_eq!(most_waiting(None).await, 32);
    }
}

/// What a session does while its pieces are verified and written.
#[cfg(test)]
mod landing_tests {
    use super::*;
    use crate::disk::{held_writes_for_test, release_writes_for_test, stall_writes_for_test};
    use crate::torrent::meta::TorrentMeta;
    use sha1::{Digest, Sha1};
    use std::path::PathBuf;

    const BLOCK: u32 = 16384;

    struct Swarm {
        root: PathBuf,
        torrent: Arc<TorrentState>,
        session: tokio::task::JoinHandle<()>,
        peer: Framed<CryptoStream, BtCodec>,
    }

    /// Lets the folder go however the test ends: a write still held would keep
    /// the runtime from shutting down.
    impl Drop for Swarm {
        fn drop(&mut self) {
            release_writes_for_test(&self.root);
            std::fs::remove_dir_all(&self.root).ok();
        }
    }

    impl Swarm {
        /// A session fetching `pieces` pieces of one block, all of 0x5A, from
        /// a peer that has them all, onto a disk whose writes do not return.
        async fn new(tag: &str, pieces: u32) -> Self {
            let root =
                std::env::temp_dir().join(format!("typhon-landing-{tag}-{}", std::process::id()));
            std::fs::remove_dir_all(&root).ok();
            std::fs::create_dir_all(&root).unwrap();
            let meta = TorrentMeta {
                info_hash: [8u8; 20],
                name: "landing".into(),
                num_pieces: pieces,
                piece_length: BLOCK,
                total_size: (pieces * BLOCK) as u64,
                files: vec![crate::torrent::meta::FileEntry {
                    path: "landing.bin".into(),
                    offset: 0,
                    length: (pieces * BLOCK) as u64,
                }],
                trackers: Vec::new(),
                url_list: Vec::new(),
                private: true,
                multi_file: false,
                info_dict_len: 0,
                v2: false,
                renames: Default::default(),
            };
            let torrent = Arc::new(TorrentState::new(meta, root.clone(), false));
            torrent
                .status
                .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
            let h = Sha1::digest(vec![0x5A; BLOCK as usize]);
            let mut blob = format!("d4:infod6:pieces{}:", pieces * 20).into_bytes();
            (0..pieces).for_each(|_| blob.extend_from_slice(&h));
            blob.extend_from_slice(b"ee");
            torrent
                .blob_source
                .set(Arc::new(move |_: &str| Some(blob.clone())))
                .ok();
            stall_writes_for_test(&root);

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let to = listener.local_addr().unwrap();
            let framed = |s| {
                Framed::new(
                    CryptoStream::plain(crate::peer::PeerTransport::Tcp(s)),
                    BtCodec::new(),
                )
            };
            let mut peer = framed(tokio::net::TcpStream::connect(to).await.unwrap());
            let (s, at) = listener.accept().await.unwrap();
            let (t, disk) = (torrent.clone(), Arc::new(DiskManager::new(4)));
            let session = tokio::spawn(run(
                framed(s),
                at,
                t,
                disk,
                [7u8; 20],
                [9u8; 20],
                false,
                true,
                true,
                None,
                0,
                false,
            ));
            peer.send(Message::HaveAll).await.unwrap();
            peer.send(Message::Unchoke).await.unwrap();
            Self {
                root,
                torrent,
                session,
                peer,
            }
        }

        /// Answer the next `n` requests.
        async fn answer(&mut self, n: usize) {
            let mut done = 0;
            while done < n {
                let m = tokio::time::timeout(Duration::from_secs(10), self.peer.next()).await;
                if let Message::Request { index, begin, .. } =
                    m.expect("asked for no more").unwrap().unwrap()
                {
                    let data = Bytes::from(vec![0x5A; BLOCK as usize]);
                    self.peer
                        .send(Message::Piece { index, begin, data })
                        .await
                        .unwrap();
                    done += 1;
                }
            }
        }

        fn have(&self) -> u32 {
            let p = self.torrent.picker.get().unwrap().lock().unwrap();
            p.num_have()
        }
    }

    async fn until(mut ok: impl FnMut() -> bool) -> bool {
        for _ in 0..500 {
            if ok() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        false
    }

    /// ⭐ A peer goes on being read while the pieces it sent are written, up to
    /// a number of them; past it the session waits, and all of them land.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_session_reads_on_while_its_pieces_are_written() {
        const PIECES: u32 = download::MAX_LANDING as u32 + 4;
        let mut s = Swarm::new("reads-on", PIECES).await;
        s.answer(PIECES as usize).await;
        let root = s.root.clone();
        assert!(
            until(|| held_writes_for_test(&root) == download::MAX_LANDING).await,
            "{} writes under way",
            held_writes_for_test(&root)
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            held_writes_for_test(&root),
            download::MAX_LANDING,
            "no more than that"
        );
        assert_eq!(s.have(), 0, "none is ours before it is written");
        release_writes_for_test(&root);
        assert!(until(|| s.have() == PIECES).await, "{} pieces", s.have());
    }

    /// A peer that leaves takes nothing back: the pieces it had sent whole are
    /// written and kept.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pieces_being_written_are_kept_when_the_peer_leaves() {
        let mut s = Swarm::new("leaves", 4).await;
        s.answer(3).await;
        let root = s.root.clone();
        assert!(until(|| held_writes_for_test(&root) == 3).await);
        s.peer.close().await.unwrap();
        assert!(until(|| s.session.is_finished()).await, "the session ends");
        release_writes_for_test(&root);
        assert!(until(|| s.have() == 3).await, "{} pieces", s.have());
    }
}
