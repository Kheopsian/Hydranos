//! BEP 10 extension protocol handshake + BEP 11 PEX (Peer Exchange)
//! + BEP 9 ut_metadata (fetching an info dict from the swarm).
//!
//! On extension handshake: peer sends `extended_id=0` with bencoded dict
//! containing `m: {ut_pex: <their_id>, ...}` (their_id is the ID we MUST use to send them
//! ut_pex messages). We reply with our own m-dict (we use ut_pex=1).
//!
//! On PEX received (extended_id == 1, the id we advertised): bencoded dict
//! `{added: <compact 6-byte peers>, added.f: <flag bytes>, dropped: <compact peers>}`.

use std::collections::BTreeMap;
use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::time::Instant;

use super::bencode::{decode, decode_prefix, Bencode};

/// Reserved bits handshake byte for LTEP (BEP 10): reserved[5] |= 0x10.
pub const RESERVED_LTEP: u8 = 0x10;

/// Our advertised extended message id for ut_pex.
pub const OUR_UT_PEX_ID: u8 = 1;

/// Our advertised extended message id for ut_metadata (BEP 9).
pub const OUR_UT_METADATA_ID: u8 = 2;

/// Our advertised extended message id for lt_donthave (BEP 54). 3 is
/// `ut_holepunch` (`holepunch::OUR_UT_HOLEPUNCH_ID`).
pub const OUR_LT_DONTHAVE_ID: u8 = 4;

/// BEP 54: the payload is the piece index, big-endian, and nothing else.
pub fn build_dont_have(piece: u32) -> Vec<u8> {
    piece.to_be_bytes().to_vec()
}

/// The piece a peer's `lt_donthave` names, or `None` for a payload that is not one.
pub fn parse_dont_have(payload: &[u8]) -> Option<u32> {
    payload.try_into().ok().map(u32::from_be_bytes)
}

/// BEP 9 splits the info dict into fixed 16 KiB blocks; only the last is short.
pub const METADATA_BLOCK: usize = 16384;

/// BEP 9 msg_type values.
pub const METADATA_REQUEST: i64 = 0;
pub const METADATA_DATA: i64 = 1;
pub const METADATA_REJECT: i64 = 2;

/// How many 16 KiB blocks an info dict of `size` bytes is split into.
pub fn metadata_block_count(size: usize) -> u32 {
    size.div_ceil(METADATA_BLOCK) as u32
}

/// Per-connection extension state.
pub struct PeerExt {
    /// Their extended message id for ut_pex (extracted from their handshake.m.ut_pex).
    pub ut_pex_id: Option<u8>,
    /// Their extended message id for ut_metadata, if they carry BEP 9.
    pub ut_metadata_id: Option<u8>,
    /// ... and for ut_holepunch (BEP 55), if they carry that.
    pub ut_holepunch_id: Option<u8>,
    /// ... and for lt_donthave (BEP 54).
    pub lt_donthave_id: Option<u8>,
    /// Info dict size they advertised, if any.
    pub metadata_size: Option<usize>,
    /// Last time we sent a PEX message to this peer.
    pub last_pex_sent: Option<Instant>,
    /// Peers we have already advertised to this peer (so we can compute added/dropped deltas).
    pub sent_peers: HashSet<SocketAddr>,
}

impl PeerExt {
    pub fn new() -> Self {
        Self {
            ut_pex_id: None,
            ut_metadata_id: None,
            ut_holepunch_id: None,
            lt_donthave_id: None,
            metadata_size: None,
            last_pex_sent: None,
            sent_peers: HashSet::new(),
        }
    }
}

impl Default for PeerExt {
    fn default() -> Self {
        Self::new()
    }
}

/// BEP 11: a peer is sent at most one PEX message per this interval.
pub const PEX_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

/// BEP 11: at most this many peers in the `added` (and in the `dropped`) list
/// of one message. What does not fit goes out in the next one.
pub const PEX_MAX_PER_MESSAGE: usize = 50;

impl PeerExt {
    /// The PEX message owed to this peer at `now`, as (their ut_pex id,
    /// payload), or `None` when nothing is owed.
    ///
    /// Nothing is owed to a peer that did not advertise `ut_pex`, nor sooner
    /// than `PEX_INTERVAL` after the last look. `swarm` is who this peer could
    /// be told about; it is only called once the interval has passed, so a
    /// session that asks on every turn of its loop scans the torrent's peers at
    /// most once a minute. Asking costs no timer: the session asks when it
    /// wakes for something else, and an idle seed's peer hears from us at its
    /// next message.
    pub fn next_pex(
        &mut self,
        now: Instant,
        swarm: impl FnOnce() -> HashSet<SocketAddr>,
    ) -> Option<(u8, Vec<u8>)> {
        let id = self.ut_pex_id?;
        if self
            .last_pex_sent
            .is_some_and(|t| now.duration_since(t) < PEX_INTERVAL)
        {
            return None;
        }
        // Marked even when nothing goes out: the scan is what costs, and it
        // is what the interval bounds.
        self.last_pex_sent = Some(now);
        let swarm = swarm();
        let added: Vec<SocketAddr> = swarm
            .difference(&self.sent_peers)
            .take(PEX_MAX_PER_MESSAGE)
            .copied()
            .collect();
        let dropped: Vec<SocketAddr> = self
            .sent_peers
            .difference(&swarm)
            .take(PEX_MAX_PER_MESSAGE)
            .copied()
            .collect();
        if added.is_empty() && dropped.is_empty() {
            return None;
        }
        for a in &dropped {
            self.sent_peers.remove(a);
        }
        self.sent_peers.extend(added.iter().copied());
        Some((id, build_pex_message(&added, &dropped)))
    }
}

/// How many peers one PEX sender may have us dial per minute: one full BEP 11
/// message. A peer that sends more, or sends more often, is asking us to open
/// connections on its behalf, and past the budget it is ignored.
pub const PEX_DIALS_PER_MINUTE: u32 = PEX_MAX_PER_MESSAGE as u32;

/// One session's budget of PEX-learned dials: `PEX_DIALS_PER_MINUTE` per window.
#[derive(Default)]
pub struct PexDialBudget {
    window: Option<Instant>,
    used: u32,
}

impl PexDialBudget {
    /// Whether one more PEX-learned peer may be dialled at `now`.
    pub fn take(&mut self, now: Instant) -> bool {
        match self.window {
            Some(start) if now.duration_since(start) < PEX_INTERVAL => {}
            _ => {
                self.window = Some(now);
                self.used = 0;
            }
        }
        if self.used >= PEX_DIALS_PER_MINUTE {
            return false;
        }
        self.used += 1;
        true
    }
}

/// Which of the peers a PEX message named should be dialled: the ones we are
/// not already connected to, while the sender's budget lasts. An address on a
/// private network is taken only from a sender on one too: a public peer
/// cannot name a neighbour of ours, only point us at somewhere to knock, which
/// is what `pex_swarm` already refuses to say to a public recipient.
pub fn pex_dials(
    added: Vec<SocketAddr>,
    sender: IpAddr,
    connected: impl Fn(&SocketAddr) -> bool,
    budget: &mut PexDialBudget,
    now: Instant,
) -> Vec<SocketAddr> {
    let sender_is_local = crate::webseed::is_internal_ip(sender);
    added
        .into_iter()
        .filter(|a| sender_is_local || !crate::webseed::is_internal_ip(a.ip()))
        .filter(|a| !connected(a))
        .take_while(|_| budget.take(now))
        .collect()
}

/// Queue the dials a PEX message from `sender` earns. They go through the
/// torrent's swarm quota like DHT and LSD peers: the budget is per session, so
/// many sessions together could otherwise fill the engine's dial queue.
pub(crate) fn queue_pex_dials(
    added: Vec<SocketAddr>,
    sender: IpAddr,
    torrent: &std::sync::Arc<crate::torrent::meta::TorrentState>,
    budget: &mut PexDialBudget,
    now: Instant,
) {
    for a in pex_dials(
        added,
        sender,
        |a| torrent.peers.contains_key(a),
        budget,
        now,
    ) {
        crate::tracker::enqueue_swarm_dial(a, torrent.clone());
    }
}

/// Build the BEP 10 extension handshake payload (without the leading extended_id=0 byte).
/// Caller prepends 0x00 (extended_id 0 = extension handshake) before sending.
/// `metadata_size` is the size of our info dict when we hold it (so peers know
/// they can fetch it from us). Pass `None` while resolving a magnet: we still
/// advertise ut_metadata, because the id we publish here is the one peers must
/// use to send data *back* to us.
pub fn build_extension_handshake(
    listen_port: u16,
    metadata_size: Option<usize>,
    policy: &PeerPolicy,
) -> Vec<u8> {
    build_extension_handshake_with(listen_port, metadata_size, policy, false)
}

/// As `build_extension_handshake`, plus BEP 21's `upload_only: 1` when we are
/// a partial seed: we hold part of the torrent, will never fetch the rest, and
/// want peers to know they should not wait on us for pieces. The key is left
/// out otherwise, so a complete seed or a leecher sends the same bytes as before.
pub fn build_extension_handshake_with(
    listen_port: u16,
    metadata_size: Option<usize>,
    policy: &PeerPolicy,
    upload_only: bool,
) -> Vec<u8> {
    let mut m = BTreeMap::new();
    // Left out entirely when PEX is off, rather than advertised and ignored.
    if policy.pex() {
        m.insert(b"ut_pex".to_vec(), Bencode::Int(OUR_UT_PEX_ID as i64));
    }
    m.insert(
        b"ut_metadata".to_vec(),
        Bencode::Int(OUR_UT_METADATA_ID as i64),
    );
    // BEP 54. Says something about our own pieces, not about other peers, so
    // it does not follow the PEX switch.
    m.insert(
        b"lt_donthave".to_vec(),
        Bencode::Int(OUR_LT_DONTHAVE_ID as i64),
    );
    // BEP 55. Advertised on the same condition as PEX: both are ways of
    // learning about peers outside the tracker, and a private torrent uses
    // neither.
    if policy.pex() {
        m.insert(
            b"ut_holepunch".to_vec(),
            Bencode::Int(crate::peer::holepunch::OUR_UT_HOLEPUNCH_ID as i64),
        );
    }

    let mut root = BTreeMap::new();
    root.insert(b"m".to_vec(), Bencode::Dict(m));
    if let Some(size) = metadata_size {
        root.insert(b"metadata_size".to_vec(), Bencode::Int(size as i64));
    }
    root.insert(b"p".to_vec(), Bencode::Int(listen_port as i64));
    // What every peer sees us call ourselves. Same string as the announce's
    // User-Agent: a peer and a tracker comparing notes must not be told two
    // different things.
    root.insert(
        b"v".to_vec(),
        Bencode::Bytes(crate::config::user_agent().into_bytes()),
    );
    root.insert(b"reqq".to_vec(), Bencode::Int(250));
    if upload_only {
        root.insert(b"upload_only".to_vec(), Bencode::Int(1));
    }

    Bencode::Dict(root).to_vec()
}

/// The handshake of a private torrent that is a partial seed: BEP 21's
/// `upload_only: 1` and nothing else. `m` is there because BEP 10 readers
/// expect it (ours drops a handshake without one), and it is empty: no PEX, no
/// metadata, no hole punch is offered.
pub fn build_upload_only_handshake() -> Vec<u8> {
    let mut root = BTreeMap::new();
    root.insert(b"m".to_vec(), Bencode::Dict(BTreeMap::new()));
    root.insert(b"upload_only".to_vec(), Bencode::Int(1));
    Bencode::Dict(root).to_vec()
}

/// Parse a peer's extension handshake. Returns their ut_pex extended id if present.
pub fn parse_extension_handshake(payload: &[u8]) -> Option<u8> {
    parse_extension_handshake_full(payload, &DEFAULT_POLICY)?.ut_pex_id
}

/// What a peer advertised in its BEP 10 handshake.
pub struct ExtHandshake {
    pub ut_pex_id: Option<u8>,
    pub ut_metadata_id: Option<u8>,
    /// Their id for `ut_holepunch` (BEP 55). An extended message must be sent
    /// with the id the RECEIVER advertised, never with ours.
    pub ut_holepunch_id: Option<u8>,
    /// Their id for `lt_donthave` (BEP 54).
    pub lt_donthave_id: Option<u8>,
    /// Total size of their info dict, from the top-level `metadata_size` key.
    pub metadata_size: Option<usize>,
    /// The port they listen on (BEP 10 `p`). For a peer that dialled us, the
    /// only way to know where somebody else could reach it.
    pub listen_port: Option<u16>,
    /// BEP 21: the peer is a partial seed that will not download the rest.
    /// Only a non-zero integer counts; anything else is "no".
    pub upload_only: bool,
}

/// Parse a peer's extension handshake. Absent or zero ids mean "not offered":
/// 0 is how a peer disables an extension it advertised earlier.
pub fn parse_extension_handshake_full(payload: &[u8], policy: &PeerPolicy) -> Option<ExtHandshake> {
    let bv = decode(payload).ok()?;
    let m = bv.dict_get(b"m")?.as_dict()?;
    let id_of = |key: &[u8]| -> Option<u8> {
        let id = m.get(key)?.as_int()?;
        if (1..=255).contains(&id) {
            Some(id as u8)
        } else {
            None
        }
    };
    let metadata_size = bv
        .dict_get(b"metadata_size")
        .and_then(|v| v.as_int())
        .filter(|n| *n > 0)
        .map(|n| n as usize);
    Some(ExtHandshake {
        // With PEX off the peer's id is dropped here, so no caller can reach
        // for it later and start a conversation the config forbade.
        ut_pex_id: if policy.pex() { id_of(b"ut_pex") } else { None },
        ut_metadata_id: id_of(b"ut_metadata"),
        // Same gate as PEX: both are ways of learning peers outside the
        // tracker, and a private torrent uses neither.
        ut_holepunch_id: if policy.pex() {
            id_of(b"ut_holepunch")
        } else {
            None
        },
        lt_donthave_id: id_of(b"lt_donthave"),
        metadata_size,
        listen_port: bv
            .dict_get(b"p")
            .and_then(|v| v.as_int())
            .and_then(|n| u16::try_from(n).ok())
            .filter(|p| *p != 0),
        upload_only: bv
            .dict_get(b"upload_only")
            .and_then(|v| v.as_int())
            .is_some_and(|n| n != 0),
    })
}

/// A decoded BEP 9 ut_metadata message.
pub struct MetadataMsg {
    pub msg_type: i64,
    pub piece: u32,
    /// Info dict size, carried on `data` messages.
    pub total_size: Option<usize>,
    /// Offset in the payload where the raw block starts (`data` messages only).
    pub data_offset: usize,
}

/// Parse a ut_metadata message: a bencoded dict, then (for `data`) raw bytes.
pub fn parse_metadata_message(payload: &[u8]) -> Option<MetadataMsg> {
    let (bv, consumed) = decode_prefix(payload).ok()?;
    let msg_type = bv.dict_get(b"msg_type")?.as_int()?;
    let piece = bv.dict_get(b"piece")?.as_int()?;
    if piece < 0 || piece > u32::MAX as i64 {
        return None;
    }
    let total_size = bv
        .dict_get(b"total_size")
        .and_then(|v| v.as_int())
        .filter(|n| *n > 0)
        .map(|n| n as usize);
    Some(MetadataMsg {
        msg_type,
        piece: piece as u32,
        total_size,
        data_offset: consumed,
    })
}

/// Build a BEP 9 request for one block of the info dict.
pub fn build_metadata_request(piece: u32) -> Vec<u8> {
    let mut d = BTreeMap::new();
    d.insert(b"msg_type".to_vec(), Bencode::Int(METADATA_REQUEST));
    d.insert(b"piece".to_vec(), Bencode::Int(piece as i64));
    Bencode::Dict(d).to_vec()
}

/// Build a BEP 9 reject ("I can't serve that block").
pub fn build_metadata_reject(piece: u32) -> Vec<u8> {
    let mut d = BTreeMap::new();
    d.insert(b"msg_type".to_vec(), Bencode::Int(METADATA_REJECT));
    d.insert(b"piece".to_vec(), Bencode::Int(piece as i64));
    Bencode::Dict(d).to_vec()
}

/// Build a BEP 9 data message: the dict, then the raw block appended after it.
pub fn build_metadata_data(piece: u32, total_size: usize, block: &[u8]) -> Vec<u8> {
    let mut d = BTreeMap::new();
    d.insert(b"msg_type".to_vec(), Bencode::Int(METADATA_DATA));
    d.insert(b"piece".to_vec(), Bencode::Int(piece as i64));
    d.insert(b"total_size".to_vec(), Bencode::Int(total_size as i64));
    let mut out = Bencode::Dict(d).to_vec();
    out.extend_from_slice(block);
    out
}

/// How this engine treats peer-wire encryption (MSE/PE), `peer_encryption`.
///
/// * `Allow` (default, what every install has run with): plaintext first on
///   the way out, MSE only as the fallback; plaintext and MSE both accepted.
/// * `Prefer`: MSE first on the way out, plaintext as the fallback. Inbound
///   is unchanged. Costs RC4 on every byte of the sessions it opens.
/// * `Require`: never plaintext. Outbound dials offer RC4 only, and an
///   inbound plaintext handshake is closed unanswered. Peers that cannot do
///   MSE are turned away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Encryption {
    Allow = 0,
    Prefer = 1,
    Require = 2,
}

impl Encryption {
    /// The config spelling. Absent, empty or unknown = `Allow`: a typo must
    /// not silently turn a client into an encryption-only one.
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "prefer" => Encryption::Prefer,
            "require" => Encryption::Require,
            _ => Encryption::Allow,
        }
    }

    fn from_tag(t: u8) -> Self {
        match t {
            1 => Encryption::Prefer,
            2 => Encryption::Require,
            _ => Encryption::Allow,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Encryption::Allow => "allow",
            Encryption::Prefer => "prefer",
            Encryption::Require => "require",
        }
    }
}

/// Whether to take the IPv6 peers a PEX message offers. Off unless the engine
/// was started with `enable_ipv6`: without a v6 listener, dialling them would
/// mean advertising a return path we cannot serve.
///
/// Both switches belong to an engine, not to the process. They were statics,
/// which was accurate while one engine meant one process; with race and hoard
/// sharing an address space the last engine to start would have set them for
/// both, silently overriding a per-engine setting the operator had chosen.
pub struct PeerPolicy {
    pex: AtomicBool,
    ipv6: AtomicBool,
    block_mse: AtomicBool,
    /// `peer_encryption`: see `Encryption`. Stored as its `u8` tag.
    encryption: AtomicU8,
    /// The unknown `peer_encryption` value already warned about, so a settings
    /// save that repeats it does not repeat the warning.
    warned_encryption: std::sync::Mutex<Option<String>>,
    /// `max_unknown_infohash_per_ip`: 0 = off. See `peer::UnknownHashLimiter`.
    unknown_hash_limit: AtomicU32,
    /// Seconds a peer may send us nothing useful before it is dropped
    /// (`peer_timeout`). Read by every session on every turn, so a new value
    /// reaches the connections already open.
    idle_timeout_secs: AtomicU64,
    /// Run the choker (`choking`). Off by default: see `choking::choking_loop`
    /// for what it cost the one time it ran on a hoard.
    choking: AtomicBool,
    /// Unchoke slots per seeding torrent while the choker runs
    /// (`max_uploads_per_torrent`). `usize::MAX` = unlimited, which is the
    /// choker off by another name.
    unchoke_slots: AtomicUsize,
    /// Cap on the peers unchoked across ALL the engine's seeding torrents
    /// (`max_uploads`), on top of `unchoke_slots`. `usize::MAX` = no cap.
    max_uploads: AtomicUsize,
}

/// Unchoke slots when `max_uploads_per_torrent` is unset (or 0): the four of
/// BEP 3 and of the choker's own history.
pub const DEFAULT_UNCHOKE_SLOTS: usize = 4;

/// The idle timeout an engine runs with when nothing sets one. Five minutes is
/// what every session used, hard-coded, before `peer_timeout` was read.
pub const DEFAULT_PEER_IDLE_TIMEOUT_SECS: u64 = 300;
/// Floor on `peer_timeout`. BEP 3 keep-alives are not activity (see
/// `session::pushes_idle_deadline`), and a peer that has what it needs from
/// the swarm may legitimately say nothing for a while; a timeout of a few
/// seconds would turn every quiet connection into a reconnect storm.
///
/// Two minutes -- BEP 3's keep-alive cadence, and libtorrent's own default --
/// rather than anything lower, because of the files already out there: the
/// template shipped `peer_timeout = 30` / `20` for years while nothing read
/// the key, and every session ran 300 s. Honoured as written, the day the key
/// went live would have cut every hoard's quiet peers ten times sooner than
/// the day before.
pub const MIN_PEER_IDLE_TIMEOUT_SECS: u64 = 120;

impl Default for PeerPolicy {
    /// PEX on, IPv6 off: what every install has run with.
    fn default() -> Self {
        Self {
            pex: AtomicBool::new(true),
            ipv6: AtomicBool::new(false),
            block_mse: AtomicBool::new(false),
            encryption: AtomicU8::new(Encryption::Allow as u8),
            warned_encryption: std::sync::Mutex::new(None),
            unknown_hash_limit: AtomicU32::new(0),
            idle_timeout_secs: AtomicU64::new(DEFAULT_PEER_IDLE_TIMEOUT_SECS),
            choking: AtomicBool::new(false),
            unchoke_slots: AtomicUsize::new(DEFAULT_UNCHOKE_SLOTS),
            max_uploads: AtomicUsize::new(usize::MAX),
        }
    }
}

impl PeerPolicy {
    pub fn set_pex(&self, on: bool) {
        self.pex.store(on, Ordering::Relaxed);
    }

    pub fn set_ipv6(&self, on: bool) {
        self.ipv6.store(on, Ordering::Relaxed);
    }

    /// Whether this engine takes part in BEP 11 peer exchange at all. Off is
    /// enforced on both sides at once: we stop advertising `ut_pex`, and we
    /// forget a peer's ut_pex id. Advertising the extension and then dropping
    /// what arrives would still tell the swarm we trade peer lists.
    pub fn pex(&self) -> bool {
        self.pex.load(Ordering::Relaxed)
    }

    pub fn ipv6(&self) -> bool {
        self.ipv6.load(Ordering::Relaxed)
    }

    /// Refuse MSE, to measure what encryption costs against the upload lost
    /// from peers that require it. Off by default: turning away real peers is
    /// a trade to measure, not a default to assume.
    ///
    /// Unlike most switches this reaches live sessions too -- the encrypted
    /// peers are precisely the long-lived ones, so gating only new handshakes
    /// would leave them running for hours and a measurement would never reach
    /// a clean state.
    pub fn block_mse(&self) -> bool {
        self.block_mse.load(Ordering::Relaxed)
    }

    pub fn set_block_mse(&self, on: bool) {
        self.block_mse.store(on, Ordering::Relaxed);
    }

    /// Unknown-info_hash handshakes one source may make per window before it
    /// is ignored for a while. 0 = no limit (the default).
    pub fn unknown_hash_limit(&self) -> u32 {
        self.unknown_hash_limit.load(Ordering::Relaxed)
    }

    pub fn set_unknown_hash_limit(&self, n: u32) {
        self.unknown_hash_limit.store(n, Ordering::Relaxed);
    }

    /// `peer_encryption`, applied live to new connections.
    pub fn encryption(&self) -> Encryption {
        Encryption::from_tag(self.encryption.load(Ordering::Relaxed))
    }

    /// Set the mode from its config spelling; anything unknown is `allow`,
    /// and a non-empty unknown value is named in a warning (once, until the
    /// value changes).
    pub fn set_encryption(&self, mode: &str) {
        let value = mode.trim();
        let known = matches!(
            value.to_ascii_lowercase().as_str(),
            "" | "allow" | "prefer" | "require"
        );
        if let Ok(mut warned) = self.warned_encryption.lock() {
            if known {
                *warned = None;
            } else if warned.as_deref() != Some(value) {
                tracing::warn!("peer_encryption = {value:?} is not one of allow, prefer, require: applying allow");
                *warned = Some(value.to_string());
            }
        }
        self.encryption
            .store(Encryption::parse(mode) as u8, Ordering::Relaxed);
    }

    /// Set the idle timeout. 0 means the default; anything under the floor is
    /// raised to it.
    pub fn set_idle_timeout_secs(&self, secs: u64) {
        let v = if secs == 0 {
            DEFAULT_PEER_IDLE_TIMEOUT_SECS
        } else {
            secs.max(MIN_PEER_IDLE_TIMEOUT_SECS)
        };
        self.idle_timeout_secs.store(v, Ordering::Relaxed);
    }

    pub fn idle_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.idle_timeout_secs.load(Ordering::Relaxed))
    }

    pub fn set_choking(&self, on: bool) {
        self.choking.store(on, Ordering::Relaxed);
    }

    pub fn choking(&self) -> bool {
        self.choking.load(Ordering::Relaxed)
    }

    /// `max_uploads_per_torrent`: a positive number of slots, 0 for the
    /// default (4), negative for unlimited.
    pub fn set_unchoke_slots(&self, n: i64) {
        let v = match n {
            0 => DEFAULT_UNCHOKE_SLOTS,
            n if n < 0 => usize::MAX,
            n => n as usize,
        };
        self.unchoke_slots.store(v, Ordering::Relaxed);
    }

    /// `max_uploads`: the global cap on unchoked peers, with the same reading
    /// as `set_unchoke_slots` -- 0 for the default (4), negative for no cap.
    /// A 0 that unchoked nobody would silently stop all uploading, which no
    /// one writes on purpose; the two upload keys agree on what 0 means.
    pub fn set_max_uploads(&self, n: i64) {
        let v = match n {
            0 => DEFAULT_UNCHOKE_SLOTS,
            n if n < 0 => usize::MAX,
            n => n as usize,
        };
        self.max_uploads.store(v, Ordering::Relaxed);
    }

    /// The global cap on unchoked peers, `None` = no cap.
    pub fn max_uploads(&self) -> Option<usize> {
        match self.max_uploads.load(Ordering::Relaxed) {
            usize::MAX => None,
            n => Some(n),
        }
    }

    /// The slots the choker grants, `None` = unlimited (nobody is ever choked).
    pub fn unchoke_slots(&self) -> Option<usize> {
        match self.unchoke_slots.load(Ordering::Relaxed) {
            usize::MAX => None,
            n => Some(n),
        }
    }
}

/// The policy a torrent with no engine behind it runs under: a magnet being
/// resolved before it is added, and the unit tests. Never mutated -- it is a
/// constant, not a setting.
pub static DEFAULT_POLICY: std::sync::LazyLock<PeerPolicy> =
    std::sync::LazyLock::new(PeerPolicy::default);

/// Parse a BEP 11 PEX message payload. Returns the peers in `added`, plus
/// those in `added6` when IPv6 is enabled. `dropped` is still ignored.
pub fn parse_pex(payload: &[u8], policy: &PeerPolicy) -> Vec<SocketAddr> {
    let bv = match decode(payload) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    let mut out = match bv.dict_get(b"added").and_then(|v| v.as_bytes()) {
        Some(b) => parse_compact_v4(b),
        None => Vec::new(),
    };
    if policy.ipv6() {
        if let Some(b) = bv.dict_get(b"added6").and_then(|v| v.as_bytes()) {
            out.extend(parse_compact_v6(b));
        }
    }
    out
}

/// Whether an address a peer told us about could be a peer at all.
///
/// PEX arrives from strangers and feeds straight into the dial queue, so an
/// address nobody could be listening on is an instruction to open a connection
/// somewhere for somebody else's reasons. Only the port was checked before:
/// `127.0.0.1:631` was accepted and dialled.
///
/// Deliberately less strict than `holepunch::is_punchable`. PEX names a peer
/// for US to dial; a hole-punch rendezvous makes a THIRD PARTY dial an address
/// the asker chose, which is an amplifier and has to refuse anything private.
/// Two machines of one LAN in a swarm is an ordinary thing, so private
/// addresses stay allowed here.
pub(crate) fn is_plausible_peer(addr: &SocketAddr) -> bool {
    if addr.port() == 0 {
        return false;
    }
    match addr.ip() {
        IpAddr::V4(v4) => {
            !v4.is_loopback()
                && !v4.is_unspecified()
                && !v4.is_multicast()
                && !v4.is_broadcast()
                && !v4.is_link_local()
                && !v4.is_documentation()
        }
        IpAddr::V6(v6) => {
            !v6.is_loopback()
                && !v6.is_unspecified()
                && !v6.is_multicast()
                // fe80::/10, link local
                && (v6.segments()[0] & 0xffc0) != 0xfe80
        }
    }
}

/// Decode compact peer list (IPv6: 18 bytes per entry, BEP 7).
fn parse_compact_v6(buf: &[u8]) -> Vec<SocketAddr> {
    let mut out = Vec::with_capacity(buf.len() / 18);
    for chunk in buf.as_chunks::<18>().0 {
        let mut octets = [0u8; 16];
        octets.copy_from_slice(&chunk[..16]);
        let port = u16::from_be_bytes([chunk[16], chunk[17]]);
        let ip = Ipv6Addr::from(octets);
        // A v4-mapped entry is a v4 peer wearing a v6 hat: unwrap it so it
        // matches everywhere else we compare addresses -- and so the check
        // below sees the v4 address it really is.
        let addr = match ip.to_ipv4_mapped() {
            Some(v4) => SocketAddr::new(IpAddr::V4(v4), port),
            None => SocketAddr::new(IpAddr::V6(ip), port),
        };
        if !is_plausible_peer(&addr) {
            continue;
        }
        out.push(addr)
    }
    out
}

/// Decode compact peer list (IPv4: 6 bytes per entry).
fn parse_compact_v4(buf: &[u8]) -> Vec<SocketAddr> {
    let mut out = Vec::with_capacity(buf.len() / 6);
    for chunk in buf.as_chunks::<6>().0 {
        let ip = Ipv4Addr::new(chunk[0], chunk[1], chunk[2], chunk[3]);
        let port = u16::from_be_bytes([chunk[4], chunk[5]]);
        let addr = SocketAddr::new(IpAddr::V4(ip), port);
        if !is_plausible_peer(&addr) {
            continue;
        }
        out.push(addr);
    }
    out
}

/// Build a BEP 11 PEX message payload (without the leading extended_id byte).
/// Caller prepends `peer.ut_pex_id` byte before sending.
///
/// IPv6 peers go in `added6` / `dropped6` (BEP 11), and each `.f` list holds
/// one flag byte per peer of ITS list, so the flags line up with the peers.
pub fn build_pex_message(added: &[SocketAddr], dropped: &[SocketAddr]) -> Vec<u8> {
    let added4 = encode_compact_v4(added);
    let added6 = encode_compact_v6(added);
    let dropped6 = encode_compact_v6(dropped);
    let mut root = BTreeMap::new();
    root.insert(
        b"added.f".to_vec(),
        Bencode::Bytes(vec![0u8; added4.len() / 6]),
    );
    root.insert(b"added".to_vec(), Bencode::Bytes(added4));
    root.insert(
        b"dropped".to_vec(),
        Bencode::Bytes(encode_compact_v4(dropped)),
    );
    if !added6.is_empty() {
        root.insert(
            b"added6.f".to_vec(),
            Bencode::Bytes(vec![0u8; added6.len() / 18]),
        );
        root.insert(b"added6".to_vec(), Bencode::Bytes(added6));
    }
    if !dropped6.is_empty() {
        root.insert(b"dropped6".to_vec(), Bencode::Bytes(dropped6));
    }
    Bencode::Dict(root).to_vec()
}

fn encode_compact_v4(addrs: &[SocketAddr]) -> Vec<u8> {
    let mut out = Vec::with_capacity(addrs.len() * 6);
    for a in addrs {
        if let SocketAddr::V4(v4) = a {
            out.extend_from_slice(&v4.ip().octets());
            out.extend_from_slice(&v4.port().to_be_bytes());
        }
    }
    out
}

fn encode_compact_v6(addrs: &[SocketAddr]) -> Vec<u8> {
    let mut out = Vec::new();
    for a in addrs {
        if let SocketAddr::V6(v6) = a {
            out.extend_from_slice(&v6.ip().octets());
            out.extend_from_slice(&v6.port().to_be_bytes());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `peer_encryption`: absent, empty or unknown is `allow`; the policy
    /// starts there and takes the three spellings live.
    #[test]
    fn peer_encryption_parses_and_defaults_to_allow() {
        let p = PeerPolicy::default();
        assert_eq!(p.encryption(), Encryption::Allow);
        for (s, want) in [
            ("prefer", Encryption::Prefer),
            (" Require ", Encryption::Require),
            ("allow", Encryption::Allow),
            ("", Encryption::Allow),
            ("x", Encryption::Allow),
        ] {
            p.set_encryption(s);
            assert_eq!(p.encryption(), want, "{s:?}");
        }
        assert_eq!(Encryption::Require.as_str(), "require");
    }

    #[derive(Clone, Default)]
    struct Captured(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Captured {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
        type Writer = Captured;
        fn make_writer(&'a self) -> Captured {
            self.clone()
        }
    }

    /// An unknown `peer_encryption` is `allow`, and the log says so once,
    /// naming the value. Run alone in a child process: `tracing` caches per
    /// call site whether anyone listens.
    #[test]
    fn an_unknown_peer_encryption_is_warned_about_once() {
        const NAME: &str =
            "peer::extension::tests::an_unknown_peer_encryption_is_warned_about_once";
        if std::env::var_os("TYPHON_LOG_CHILD").is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
                .env("TYPHON_LOG_CHILD", "1")
                .output()
                .unwrap();
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(out.status.success() && text.contains("1 passed"), "{text}");
            return;
        }
        let out = Captured::default();
        let sub = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_writer(out.clone())
            .finish();
        let _g = tracing::subscriber::set_default(sub);
        let p = PeerPolicy::default();
        p.set_encryption("requier");
        p.set_encryption("requier");
        p.set_encryption("prefer");
        p.set_encryption("");
        p.set_encryption("Require");
        let text = String::from_utf8_lossy(&out.0.lock().unwrap()).into_owned();
        assert_eq!(
            text.matches("requier").count(),
            1,
            "one warning naming the value: {text}"
        );
        assert!(text.contains("allow"), "it says allow is applied: {text}");
        assert_eq!(
            text.matches("WARN").count(),
            1,
            "only the unknown value warns: {text}"
        );
        p.set_encryption("requier");
        let text = String::from_utf8_lossy(&out.0.lock().unwrap()).into_owned();
        assert_eq!(
            text.matches("requier").count(),
            2,
            "a value set again after a valid one warns again: {text}"
        );
    }

    /// ⭐ `peer_timeout`: absent / 0 = the 300 s every session ran before the
    /// key was read, and the template's old 30 / 20 are raised to the floor
    /// rather than cutting quiet peers ten times sooner on upgrade.
    #[test]
    fn peer_timeout_defaults_to_300_and_is_floored() {
        let p = PeerPolicy::default();
        assert_eq!(p.idle_timeout().as_secs(), 300);
        p.set_idle_timeout_secs(0);
        assert_eq!(p.idle_timeout().as_secs(), 300);
        p.set_idle_timeout_secs(20);
        assert_eq!(p.idle_timeout().as_secs(), MIN_PEER_IDLE_TIMEOUT_SECS);
        p.set_idle_timeout_secs(900);
        assert_eq!(p.idle_timeout().as_secs(), 900);
    }

    /// Both directions of the PEX switch. They used to have to share one test
    /// because ENABLE_PEX was a process-wide static and two tests toggling it
    /// would race; a policy is a value, so they no longer can.
    #[test]
    fn pex_off_is_silent_on_the_wire_and_deaf_to_what_arrives() {
        let on = PeerPolicy::default();
        let off = PeerPolicy::default();
        off.set_pex(false);

        // A handshake as a peer that does advertise ut_pex would send it.
        let peer_hs = build_extension_handshake(6881, None, &on);

        let ours = build_extension_handshake(6881, None, &on);
        assert!(
            ours.windows(6).any(|w| w == b"ut_pex"),
            "PEX on but ut_pex is missing from our handshake"
        );
        assert_eq!(
            parse_extension_handshake_full(&peer_hs, &on)
                .unwrap()
                .ut_pex_id,
            Some(OUR_UT_PEX_ID),
            "PEX on but we dropped the peer's ut_pex id"
        );

        let quiet = build_extension_handshake(6881, None, &off);
        assert!(
            !quiet.windows(6).any(|w| w == b"ut_pex"),
            "PEX off but we still advertise ut_pex, which tells the swarm we trade peers"
        );
        assert!(
            quiet.windows(11).any(|w| w == b"ut_metadata"),
            "PEX off must not take ut_metadata down with it"
        );
        assert_eq!(
            parse_extension_handshake_full(&peer_hs, &off)
                .unwrap()
                .ut_pex_id,
            None,
            "PEX off but we kept the peer's ut_pex id"
        );
    }

    /// The reason the switch stopped being a static. Race with PEX on and
    /// hoard with PEX off, in one process: under the old design the second
    /// engine to start decided for both.
    #[test]
    fn two_engines_hold_opposite_pex_settings_at_once() {
        let race = PeerPolicy::default();
        let hoard = PeerPolicy::default();
        hoard.set_pex(false);

        assert!(race.pex());
        assert!(!hoard.pex());
        assert!(build_extension_handshake(6881, None, &race)
            .windows(6)
            .any(|w| w == b"ut_pex"));
        assert!(!build_extension_handshake(6881, None, &hoard)
            .windows(6)
            .any(|w| w == b"ut_pex"));
    }
}

#[cfg(test)]
mod protocol_tests {
    use super::*;

    // -----------------------------------------------------------------------
    // BEP 9 -- metadata exchange
    // -----------------------------------------------------------------------

    /// BEP 9 splits the info dict into fixed 16 KiB blocks; only the last is
    /// short. Getting the count wrong asks for a block that does not exist, and
    /// the peer answers `reject` forever.
    #[test]
    fn bep9_the_dict_is_cut_into_sixteen_kib_blocks() {
        assert_eq!(metadata_block_count(0), 0);
        assert_eq!(metadata_block_count(1), 1);
        assert_eq!(metadata_block_count(METADATA_BLOCK), 1, "exactly one block");
        assert_eq!(metadata_block_count(METADATA_BLOCK + 1), 2, "one byte over");
        assert_eq!(metadata_block_count(METADATA_BLOCK * 4), 4);
    }

    #[test]
    fn bep9_a_request_round_trips() {
        let m = parse_metadata_message(&build_metadata_request(7)).expect("parses");
        assert_eq!(m.msg_type, METADATA_REQUEST);
        assert_eq!(m.piece, 7);
        assert_eq!(m.total_size, None, "a request states no size");
    }

    #[test]
    fn bep9_a_reject_round_trips() {
        let m = parse_metadata_message(&build_metadata_reject(3)).expect("parses");
        assert_eq!(m.msg_type, METADATA_REJECT);
        assert_eq!(m.piece, 3);
    }

    /// ⭐ The shape of BEP 9 that catches people out: the block is NOT inside
    /// the bencoded dictionary, it is appended after it. `data_offset` is where
    /// the dict ended and the bytes begin -- read it wrong and the info dict is
    /// assembled from the tail of its own header and never hashes.
    #[test]
    fn bep9_the_block_follows_the_dictionary_rather_than_sitting_in_it() {
        let block = b"the raw bytes of the info dict";
        let msg = build_metadata_data(2, 40000, block);

        let m = parse_metadata_message(&msg).expect("parses");
        assert_eq!(m.msg_type, METADATA_DATA);
        assert_eq!(m.piece, 2);
        assert_eq!(m.total_size, Some(40000), "data carries the total size");
        assert_eq!(
            &msg[m.data_offset..],
            block,
            "everything past the dictionary is the block, byte for byte"
        );
    }

    /// The peer is unauthenticated and we index on what it says. A piece index
    /// that is negative or past u32 is refused rather than wrapped.
    #[test]
    fn bep9_an_impossible_piece_index_is_refused() {
        let mut d = BTreeMap::new();
        d.insert(b"msg_type".to_vec(), Bencode::Int(METADATA_DATA));
        d.insert(b"piece".to_vec(), Bencode::Int(-1));
        assert!(parse_metadata_message(&Bencode::Dict(d).to_vec()).is_none());

        let mut d = BTreeMap::new();
        d.insert(b"msg_type".to_vec(), Bencode::Int(METADATA_DATA));
        d.insert(b"piece".to_vec(), Bencode::Int(i64::from(u32::MAX) + 1));
        assert!(parse_metadata_message(&Bencode::Dict(d).to_vec()).is_none());
    }

    #[test]
    fn bep9_a_message_that_is_not_one_is_refused() {
        assert!(parse_metadata_message(b"").is_none());
        assert!(parse_metadata_message(b"not bencode").is_none());
        // A dict with no msg_type is not a metadata message.
        assert!(parse_metadata_message(b"d5:piecei0ee").is_none());
    }

    // -----------------------------------------------------------------------
    // BEP 10 -- the extension handshake
    // -----------------------------------------------------------------------

    /// `ut_metadata` is offered whatever the PEX setting: serving our own info
    /// dict to a peer resolving a magnet is not peer discovery, and a private
    /// torrent has every reason to answer it.
    #[test]
    fn bep10_metadata_is_offered_even_with_pex_off() {
        let off = PeerPolicy::default();
        off.set_pex(false);
        let hs = build_extension_handshake(6881, Some(1234), &off);
        assert!(hs.windows(11).any(|w| w == b"ut_metadata"));
        assert!(
            !hs.windows(6).any(|w| w == b"ut_pex"),
            "PEX off means the key is absent, not advertised and ignored"
        );
    }

    /// BEP 54: four bytes, big-endian, and a payload of any other length names
    /// no piece.
    #[test]
    fn bep54_a_dont_have_is_the_piece_index_big_endian() {
        assert_eq!(build_dont_have(0x0102_0304), [1, 2, 3, 4]);
        assert_eq!(parse_dont_have(&[0, 0, 1, 0]), Some(256));
        assert_eq!(parse_dont_have(&[0, 0, 1]), None);
        assert_eq!(parse_dont_have(&[0, 0, 1, 0, 0]), None);
    }

    /// BEP 54 is offered whatever the PEX switch says, and its id is no other
    /// extension's.
    #[test]
    fn bep54_the_handshake_offers_lt_donthave() {
        let on = PeerPolicy::default();
        let parsed =
            parse_extension_handshake_full(&build_extension_handshake(6881, None, &on), &on)
                .unwrap();
        assert_eq!(parsed.lt_donthave_id, Some(OUR_LT_DONTHAVE_ID));
        for other in [
            parsed.ut_pex_id,
            parsed.ut_metadata_id,
            parsed.ut_holepunch_id,
        ] {
            assert_ne!(other, Some(OUR_LT_DONTHAVE_ID));
        }
    }

    /// BEP 21: a partial seed says so with `upload_only: 1`, and a peer that
    /// says so is read as upload-only. The key is absent otherwise, so ordinary
    /// handshakes are byte-for-byte what they were.
    #[test]
    fn bep21_a_partial_seed_says_upload_only_and_nobody_else_does() {
        let on = PeerPolicy::default();

        let partial = build_extension_handshake_with(16171, None, &on, true);
        assert!(partial.windows(11).any(|w| w == b"upload_only"));
        let parsed = parse_extension_handshake_full(&partial, &on).expect("parses");
        assert!(parsed.upload_only, "a peer's upload_only is read");

        let ordinary = build_extension_handshake(16171, None, &on);
        assert!(!ordinary.windows(11).any(|w| w == b"upload_only"));
        assert!(
            !parse_extension_handshake_full(&ordinary, &on)
                .unwrap()
                .upload_only
        );
    }

    /// The bare handshake a private partial seed sends is read back as
    /// upload-only and offers no extension.
    #[test]
    fn bep21_the_bare_handshake_offers_no_extension() {
        let on = PeerPolicy::default();
        let parsed = parse_extension_handshake_full(&build_upload_only_handshake(), &on)
            .expect("our own handshake parses");
        assert!(parsed.upload_only);
        assert_eq!(parsed.ut_pex_id, None);
        assert_eq!(parsed.ut_metadata_id, None);
        assert_eq!(parsed.ut_holepunch_id, None);
        assert_eq!(parsed.listen_port, None);
        assert_eq!(parsed.metadata_size, None);
    }

    /// BEP 21 is read leniently: zero, a non-integer, or a missing key all mean
    /// the peer is not upload-only.
    #[test]
    fn bep21_zero_or_junk_upload_only_is_read_as_no() {
        let on = PeerPolicy::default();
        let zero = b"d1:md11:ut_metadatai3ee11:upload_onlyi0ee".to_vec();
        assert!(
            !parse_extension_handshake_full(&zero, &on)
                .unwrap()
                .upload_only
        );
        let junk = b"d1:md11:ut_metadatai3ee11:upload_only3:yese".to_vec();
        assert!(
            !parse_extension_handshake_full(&junk, &on)
                .unwrap()
                .upload_only
        );
    }

    /// The handshake states our listen port and the size of the dict we can
    /// serve, which is how a peer knows it may ask at all.
    #[test]
    fn bep10_the_handshake_states_the_port_and_the_dict_size() {
        let on = PeerPolicy::default();
        let hs = build_extension_handshake(16171, Some(40000), &on);
        let parsed = parse_extension_handshake_full(&hs, &on).expect("our own handshake parses");
        assert_eq!(parsed.metadata_size, Some(40000));
        assert_eq!(parsed.ut_metadata_id, Some(OUR_UT_METADATA_ID));

        // No dict to serve: the key is left out rather than sent as zero.
        let hs = build_extension_handshake(16171, None, &on);
        assert_eq!(
            parse_extension_handshake_full(&hs, &on)
                .unwrap()
                .metadata_size,
            None
        );
    }

    /// BEP 10: an id of zero means the peer is withdrawing an extension it
    /// offered before. Treating it as a real id would address messages to 0,
    /// which is the handshake itself.
    #[test]
    fn bep10_an_id_of_zero_is_a_withdrawal_not_an_id() {
        let on = PeerPolicy::default();
        let mut m = BTreeMap::new();
        m.insert(b"ut_pex".to_vec(), Bencode::Int(0));
        m.insert(b"ut_metadata".to_vec(), Bencode::Int(0));
        let mut root = BTreeMap::new();
        root.insert(b"m".to_vec(), Bencode::Dict(m));
        let payload = Bencode::Dict(root).to_vec();

        let parsed = parse_extension_handshake_full(&payload, &on).expect("parses");
        assert_eq!(parsed.ut_pex_id, None);
        assert_eq!(parsed.ut_metadata_id, None);
    }

    #[test]
    fn bep10_a_handshake_without_an_m_dict_is_not_one() {
        let on = PeerPolicy::default();
        assert!(parse_extension_handshake_full(b"de", &on).is_none());
        assert!(parse_extension_handshake_full(b"not bencode", &on).is_none());
    }

    // -----------------------------------------------------------------------
    // BEP 11 -- peer exchange
    // -----------------------------------------------------------------------

    /// BEP 11 carries peers in the compact form BEP 23 defines: six bytes each.
    #[test]
    fn bep11_peers_travel_in_the_compact_form() {
        let on = PeerPolicy::default();
        let peers: Vec<std::net::SocketAddr> = vec![
            "93.184.216.34:6881".parse().unwrap(),
            "45.33.32.156:51413".parse().unwrap(),
        ];
        let msg = build_pex_message(&peers, &[]);
        let back = parse_pex(&msg, &on);
        assert_eq!(back, peers, "what went out is what comes back");
    }

    /// ⭐ PEX arrives from strangers and feeds the dial queue. Only the port
    /// was checked before, so a peer naming `127.0.0.1:631` had us open a
    /// connection to a service on our own machine.
    #[test]
    fn bep11_an_address_that_cannot_be_a_peer_is_dropped() {
        let on = PeerPolicy::default();
        let junk: Vec<std::net::SocketAddr> = vec![
            "127.0.0.1:631".parse().unwrap(),
            "0.0.0.0:6881".parse().unwrap(),
            "169.254.1.1:6881".parse().unwrap(),
            "93.184.216.34:0".parse().unwrap(),
        ];
        let good: std::net::SocketAddr = "93.184.216.34:6881".parse().unwrap();
        let mut all = junk.clone();
        all.push(good);

        let back = parse_pex(&build_pex_message(&all, &[]), &on);
        assert_eq!(back, vec![good], "only the one that could be a peer");
    }

    /// And NOT stricter than that: two machines of one LAN in a swarm is an
    /// ordinary thing, so a private address is a peer. This is where the rule
    /// parts company with `holepunch::is_punchable`, which refuses them --
    /// because a rendezvous makes somebody ELSE dial what the asker named.
    #[test]
    fn bep11_a_private_address_is_still_a_peer() {
        let on = PeerPolicy::default();
        let lan: std::net::SocketAddr = "192.168.99.50:6881".parse().unwrap();
        assert_eq!(parse_pex(&build_pex_message(&[lan], &[]), &on), vec![lan]);
    }

    fn swarm(n: u8) -> HashSet<SocketAddr> {
        (0..n)
            .map(|i| SocketAddr::from(([93, 184, 216, i], 6881)))
            .collect()
    }

    fn pex_peer() -> PeerExt {
        let mut ext = PeerExt::new();
        ext.ut_pex_id = Some(7);
        ext
    }

    /// A peer that advertised `ut_pex` is told who else is in the swarm, under
    /// the id IT advertised.
    #[test]
    fn bep11_a_peer_that_speaks_pex_is_told_about_the_swarm() {
        let mut ext = pex_peer();
        let (id, msg) = ext
            .next_pex(Instant::now(), || swarm(3))
            .expect("a PEX message");
        assert_eq!(id, 7, "sent under the peer's id, not ours");
        let mut told = parse_pex(&msg, &PeerPolicy::default());
        told.sort();
        let mut want: Vec<_> = swarm(3).into_iter().collect();
        want.sort();
        assert_eq!(told, want);
    }

    #[test]
    fn bep11_a_peer_that_did_not_advertise_ut_pex_is_sent_nothing() {
        let mut ext = PeerExt::new();
        assert!(ext.next_pex(Instant::now(), || swarm(3)).is_none());
    }

    /// BEP 11: at most one message a minute, and the swarm is not even looked
    /// at before the minute is up.
    #[test]
    fn bep11_pex_goes_out_at_most_once_a_minute() {
        let mut ext = pex_peer();
        let t0 = Instant::now();
        assert!(ext.next_pex(t0, || swarm(1)).is_some());
        let soon = t0 + std::time::Duration::from_secs(59);
        assert!(
            ext.next_pex(soon, || panic!("scanned the swarm inside the minute"))
                .is_none(),
            "a second message inside the minute"
        );
        let later = t0 + PEX_INTERVAL;
        assert!(
            ext.next_pex(later, || swarm(2)).is_some(),
            "the new peer is told once the minute is up"
        );
    }

    /// BEP 11: at most 50 added per message; the rest go in the next one, and
    /// nobody is told twice.
    #[test]
    fn bep11_at_most_fifty_peers_are_added_per_message() {
        let mut ext = pex_peer();
        let on = PeerPolicy::default();
        let t0 = Instant::now();
        let (_, first) = ext.next_pex(t0, || swarm(70)).unwrap();
        let first = parse_pex(&first, &on);
        assert_eq!(first.len(), PEX_MAX_PER_MESSAGE);
        let (_, second) = ext.next_pex(t0 + PEX_INTERVAL, || swarm(70)).unwrap();
        let second = parse_pex(&second, &on);
        assert_eq!(second.len(), 20, "the twenty that did not fit");
        assert!(second.iter().all(|a| !first.contains(a)), "told twice");
    }

    /// A peer that left since the last message is listed as dropped, and a
    /// swarm that did not change sends nothing.
    #[test]
    fn bep11_a_peer_that_left_is_sent_as_dropped() {
        let mut ext = pex_peer();
        let t0 = Instant::now();
        ext.next_pex(t0, || swarm(2)).unwrap();
        assert!(
            ext.next_pex(t0 + PEX_INTERVAL, || swarm(2)).is_none(),
            "nothing changed, nothing to say"
        );
        let (_, msg) = ext.next_pex(t0 + PEX_INTERVAL * 2, || swarm(1)).unwrap();
        let bv = decode(&msg).unwrap();
        let dropped = bv.dict_get(b"dropped").and_then(|v| v.as_bytes()).unwrap();
        assert_eq!(
            parse_compact_v4(dropped),
            vec![SocketAddr::from(([93, 184, 216, 1], 6881))]
        );
        assert!(parse_pex(&msg, &PeerPolicy::default()).is_empty());
    }

    /// An IPv6 peer goes in `added6`, so `added.f` keeps one flag per IPv4
    /// peer and a client reading both lists pairs them correctly.
    #[test]
    fn bep11_an_ipv6_peer_travels_in_added6() {
        let v4: SocketAddr = "93.184.216.34:6881".parse().unwrap();
        let v6: SocketAddr = "[2001:4860::1]:6881".parse().unwrap();
        let msg = build_pex_message(&[v4, v6], &[]);
        let bv = decode(&msg).unwrap();
        assert_eq!(
            bv.dict_get(b"added.f")
                .and_then(|v| v.as_bytes())
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            bv.dict_get(b"added6.f")
                .and_then(|v| v.as_bytes())
                .unwrap()
                .len(),
            1
        );
        let v6_on = PeerPolicy::default();
        v6_on.set_ipv6(true);
        assert_eq!(parse_pex(&msg, &v6_on), vec![v4, v6]);
    }

    /// The listen port a peer gives in its handshake is what PEX advertises
    /// for it; 0 or out of range is no port.
    #[test]
    fn bep10_the_listen_port_is_read_from_the_handshake() {
        let hs = |p: i64| {
            let mut root = BTreeMap::new();
            root.insert(b"m".to_vec(), Bencode::Dict(BTreeMap::new()));
            root.insert(b"p".to_vec(), Bencode::Int(p));
            parse_extension_handshake_full(&Bencode::Dict(root).to_vec(), &DEFAULT_POLICY)
                .unwrap()
                .listen_port
        };
        assert_eq!(hs(51413), Some(51413));
        assert_eq!(hs(0), None);
        assert_eq!(hs(70000), None);
    }

    const PUBLIC: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(93, 184, 216, 9));

    /// A private-network address named by a public peer is not dialled; the
    /// same address named by a peer on a private network is. Public addresses
    /// pass from either.
    #[test]
    fn a_public_peer_cannot_have_us_dial_a_private_address() {
        let lan = SocketAddr::from(([192, 168, 1, 20], 6881));
        let public = SocketAddr::from(([93, 184, 216, 10], 6881));
        let lan_sender: IpAddr = "10.0.0.5".parse().unwrap();
        let named = || vec![lan, public];
        let dial = |from| {
            pex_dials(
                named(),
                from,
                |_| false,
                &mut PexDialBudget::default(),
                Instant::now(),
            )
        };
        assert_eq!(dial(PUBLIC), vec![public], "public sender: private refused");
        assert_eq!(dial(lan_sender), vec![lan, public], "LAN sender: both");
    }

    /// Received PEX peers are dialled, except the ones already connected,
    /// and one sender gets at most one message's worth a minute.
    #[test]
    fn bep11_received_peers_are_dialled_within_the_senders_budget() {
        let mut budget = PexDialBudget::default();
        let t0 = Instant::now();
        let connected = SocketAddr::from(([93, 184, 216, 0], 6881));
        let named: Vec<SocketAddr> = swarm(60).into_iter().collect();
        let dials = pex_dials(named.clone(), PUBLIC, |a| *a == connected, &mut budget, t0);
        assert_eq!(dials.len(), PEX_DIALS_PER_MINUTE as usize);
        assert!(
            !dials.contains(&connected),
            "dialled a peer already connected"
        );
        assert!(
            pex_dials(named.clone(), PUBLIC, |_| false, &mut budget, t0).is_empty(),
            "over budget inside the minute"
        );
        assert!(
            !pex_dials(named, PUBLIC, |_| false, &mut budget, t0 + PEX_INTERVAL).is_empty(),
            "the budget comes back with the next minute"
        );
    }

    #[test]
    fn bep11_an_empty_or_malformed_message_yields_no_peers() {
        let on = PeerPolicy::default();
        assert!(parse_pex(b"", &on).is_empty());
        assert!(parse_pex(b"not bencode", &on).is_empty());
        assert!(parse_pex(&build_pex_message(&[], &[]), &on).is_empty());
    }
}
