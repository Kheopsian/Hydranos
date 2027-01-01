//! A real peer session, driven over a loopback TCP pair.
//!
//! `peer/session.rs` is the loop every connection lives in, and nothing had
//! ever run it in a test: it takes a framed stream, so the only way to exercise
//! it is to be the peer on the other end. That is what this does -- our session
//! on one socket, a hand-written peer speaking the same codec on the other.
//!
//! What it asserts is the opening of a BitTorrent conversation, which is
//! precisely the part a port can lose without anything failing to compile: a
//! seeding client says what it has and then that it is willing to give it.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::codec::Framed;

use typhon_engine::crypto::stream::CryptoStream;
use typhon_engine::disk::DiskManager;
use typhon_engine::peer::message::Message;
use typhon_engine::peer::session;
use typhon_engine::peer::transport::PeerTransport;
use typhon_engine::torrent::meta::{TorrentMeta, TorrentState, TorrentStatus};
use typhon_engine::wire::codec::BtCodec;

const OUR_ID: [u8; 20] = *b"-TY4R00-aaaaaaaaaaaa";
const THEIR_ID: [u8; 20] = *b"-qB5220-bbbbbbbbbbbb";

fn meta(num_pieces: u32) -> TorrentMeta {
    // Field by field: `trackers` is the crate's own, so a literal from out
    // here cannot name it. Every field not set is its default.
    let mut m = TorrentMeta::default();
    m.info_hash = [0x5A; 20];
    m.name = "session-under-test".into();
    m.num_pieces = num_pieces;
    m.piece_length = 16384;
    m.total_size = num_pieces as u64 * 16384;
    m
}

/// A torrent we hold in full: `seed_mode` skips the picker, which is what a
/// seeding torrent looks like in production.
fn seeding(num_pieces: u32) -> Arc<TorrentState> {
    let t = Arc::new(TorrentState::new(
        meta(num_pieces),
        PathBuf::from("/tmp"),
        true,
    ));
    t.status
        .store(TorrentStatus::Seeding as u8, Ordering::Relaxed);
    t
}

/// A connected pair: the session's end, and ours.
async fn pair() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().unwrap();
    let dial = tokio::spawn(async move { TcpStream::connect(addr).await.expect("connect") });
    let (server, _) = listener.accept().await.expect("accept");
    (server, dial.await.expect("dialled"))
}

fn framed(s: TcpStream) -> Framed<CryptoStream, BtCodec> {
    Framed::new(CryptoStream::plain(PeerTransport::Tcp(s)), BtCodec::new())
}

/// Start a session on one end and hand back the other, as a peer would hold it.
fn start(
    torrent: Arc<TorrentState>,
    fast_ext: bool,
    ours: TcpStream,
    theirs: TcpStream,
) -> Framed<CryptoStream, BtCodec> {
    let addr: SocketAddr = "127.0.0.1:6881".parse().unwrap();
    tokio::spawn(session::run(
        framed(ours),
        addr,
        torrent,
        Arc::new(DiskManager::new(16)),
        OUR_ID,
        THEIR_ID,
        false, // not encrypted
        fast_ext,
        false, // no BEP 10: this is about the BEP 3 opening
        None,  // no uTP socket
        0,     // listen port unknown, which disables the extension handshake
        false, // we did not dial
    ));
    framed(theirs)
}

/// Read messages until one matches, or give up. A session sends what it has to
/// say in its own order and may interleave keepalives.
async fn wait_for<F: Fn(&Message) -> bool>(
    peer: &mut Framed<CryptoStream, BtCodec>,
    what: &str,
    pred: F,
) -> Message {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut seen = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            panic!("no {what} in {seen:?}");
        }
        match tokio::time::timeout(left, peer.next()).await {
            Ok(Some(Ok(m))) => {
                if pred(&m) {
                    return m;
                }
                seen.push(format!("{m:?}"));
            }
            Ok(Some(Err(e))) => panic!("the session sent something unreadable: {e}"),
            Ok(None) => panic!("the session hung up before sending {what}; saw {seen:?}"),
            Err(_) => panic!("no {what} within five seconds; saw {seen:?}"),
        }
    }
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime")
}

/// BEP 6: a peer that negotiated the fast extension and holds everything says
/// `have all` -- one byte instead of a bitfield that, on a 300k-piece torrent,
/// is tens of kilobytes per connection.
#[test]
fn a_complete_seed_opens_with_have_all_when_fast_is_on() {
    rt().block_on(async {
        let (ours, theirs) = pair().await;
        let mut peer = start(seeding(64), true, ours, theirs);
        wait_for(&mut peer, "have all", |m| matches!(m, Message::HaveAll)).await;
    });
}

/// Without the fast extension there is no `have all`, so the same thing has to
/// be said as a bitfield. Saying nothing leaves the peer believing we hold
/// nothing, and it never asks.
#[test]
fn the_same_seed_opens_with_a_bitfield_when_fast_is_off() {
    rt().block_on(async {
        let (ours, theirs) = pair().await;
        let mut peer = start(seeding(64), false, ours, theirs);
        let m = wait_for(&mut peer, "bitfield", |m| {
            matches!(m, Message::Bitfield { .. })
        })
        .await;
        match m {
            Message::Bitfield { data } => {
                assert_eq!(data.len(), 8, "sixty-four pieces fit in eight bytes");
                assert!(
                    data.iter().all(|b| *b == 0xFF),
                    "a complete torrent has every bit set: {data:?}"
                );
            }
            other => panic!("{other:?}"),
        }
    });
}

/// And then it unchokes. A seed that announces what it has and never lets
/// anybody take it uploads nothing, which is the failure that looks like
/// working: the connection is up, the peer is there, no bytes move.
#[test]
fn a_seed_unchokes_so_the_peer_may_actually_ask() {
    rt().block_on(async {
        let (ours, theirs) = pair().await;
        let mut peer = start(seeding(64), true, ours, theirs);
        wait_for(&mut peer, "unchoke", |m| matches!(m, Message::Unchoke)).await;
    });
}

/// The session registers itself on the torrent for as long as it lives. That
/// count is what the choking engine ranks and what the interface shows, and a
/// session that never registered is invisible to both.
#[test]
fn a_live_session_is_counted_on_the_torrent() {
    rt().block_on(async {
        let torrent = seeding(64);
        let (ours, theirs) = pair().await;
        let mut peer = start(torrent.clone(), true, ours, theirs);
        wait_for(&mut peer, "unchoke", |m| matches!(m, Message::Unchoke)).await;

        assert_eq!(torrent.peers_connected.load(Ordering::Relaxed), 1);
        assert!(
            !torrent.peers.is_empty(),
            "and it is in the peer table the choking engine reads"
        );
    });
}

/// A peer that hangs up is released. The guard is RAII precisely because the
/// session has many ways out, and a leaked entry holds a piece-sized buffer
/// that nothing frees -- measured at 459 MB of growth in half an hour.
#[test]
fn a_peer_that_hangs_up_is_released() {
    rt().block_on(async {
        let torrent = seeding(64);
        let (ours, theirs) = pair().await;
        let mut peer = start(torrent.clone(), true, ours, theirs);
        wait_for(&mut peer, "unchoke", |m| matches!(m, Message::Unchoke)).await;
        assert_eq!(torrent.peers_connected.load(Ordering::Relaxed), 1);

        drop(peer); // the peer goes away

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while torrent.peers_connected.load(Ordering::Relaxed) != 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the session did not release its registration"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(torrent.peers.is_empty(), "and the table is empty again");
    });
}

/// Interest is recorded: the choking engine only ranks peers that asked, so a
/// lost `interested` means a peer that is never unchoked on merit.
#[test]
fn an_interested_peer_is_recorded_as_interested() {
    rt().block_on(async {
        let torrent = seeding(64);
        let (ours, theirs) = pair().await;
        let mut peer = start(torrent.clone(), true, ours, theirs);
        wait_for(&mut peer, "unchoke", |m| matches!(m, Message::Unchoke)).await;

        peer.send(Message::Interested).await.expect("sent");

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let interested = torrent
                .peers
                .snapshot()
                .iter()
                .any(|p| p.interested.load(Ordering::Relaxed));
            if interested {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the session never recorded the interest"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
}

/// A session with the extension protocol on, as production runs it.
fn start_extended(
    torrent: Arc<TorrentState>,
    ours: TcpStream,
    theirs: TcpStream,
) -> Framed<CryptoStream, BtCodec> {
    let addr: SocketAddr = "127.0.0.1:6881".parse().unwrap();
    tokio::spawn(session::run(
        framed(ours),
        addr,
        torrent,
        Arc::new(DiskManager::new(16)),
        OUR_ID,
        THEIR_ID,
        false,
        true,
        true, // BEP 10 negotiated
        None,
        16171, // a listen port: the extension handshake is on
        false, // we did not dial
    ));
    framed(theirs)
}

fn private_seed(num_pieces: u32) -> Arc<TorrentState> {
    let mut m = meta(num_pieces);
    m.private = true;
    let t = Arc::new(TorrentState::new(m, PathBuf::from("/tmp"), true));
    t.status
        .store(TorrentStatus::Seeding as u8, Ordering::Relaxed);
    t
}

/// A private torrent set to seed only and still incomplete: its extension
/// handshake says so.
fn private_partial_seed(num_pieces: u32) -> Arc<TorrentState> {
    let mut m = meta(num_pieces);
    m.private = true;
    let t = Arc::new(TorrentState::new(m, PathBuf::from("/tmp"), false));
    t.seed_only.store(true, Ordering::Relaxed);
    t
}

/// Held by every test that dials or counts dials. The dial counters are the
/// process's, and tests run side by side: a public torrent's PEX dial landing
/// inside a private test's window would read as the private torrent dialling.
static DIAL_COUNTERS: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn dial_counters() -> std::sync::MutexGuard<'static, ()> {
    DIAL_COUNTERS.lock().unwrap_or_else(|p| p.into_inner())
}

fn dials() -> u64 {
    use typhon_engine::tracker::{DIAL_ENQUEUED, DIAL_ENQUEUE_DROPPED};
    DIAL_ENQUEUED.load(Ordering::Relaxed) + DIAL_ENQUEUE_DROPPED.load(Ordering::Relaxed)
}

/// Send one PEX message naming a public peer, and report how many peers the
/// torrent says it learned from PEX.
async fn pex_learned(torrent: Arc<TorrentState>) -> u64 {
    use typhon_engine::peer::extension::{build_pex_message, OUR_UT_PEX_ID};
    let (ours, theirs) = pair().await;
    let mut peer = start_extended(torrent.clone(), ours, theirs);
    wait_for(&mut peer, "unchoke", |m| matches!(m, Message::Unchoke)).await;
    let added: SocketAddr = "93.184.216.34:6881".parse().unwrap();
    peer.send(Message::Extended {
        ext_id: OUR_UT_PEX_ID,
        payload: bytes::Bytes::from(build_pex_message(&[added], &[])),
    })
    .await
    .expect("sent");
    // A keepalive behind it: once the session has read that, it has read the
    // PEX message too -- messages on one connection are handled in order.
    peer.send(Message::KeepAlive).await.expect("sent");
    tokio::time::sleep(Duration::from_millis(300)).await;
    torrent.pex_peers_discovered.load(Ordering::Relaxed)
}

/// ⭐⭐ BEP 27: a private torrent learns nothing from PEX, even from a peer
/// that sends it unasked. The public control proves the probe can see a
/// learned peer at all -- a probe that always reads zero proves nothing.
#[test]
fn bep27_a_private_torrent_learns_no_peer_from_pex_even_unasked() {
    let _dials = dial_counters();
    rt().block_on(async {
        assert!(
            pex_learned(seeding(8)).await > 0,
            "control: a public torrent does learn from PEX"
        );
        assert_eq!(
            pex_learned(private_seed(8)).await,
            0,
            "a private torrent takes peers from its tracker only"
        );
        assert_eq!(
            pex_learned(private_partial_seed(8)).await,
            0,
            "nor does one that says it is a partial seed"
        );
    });
}

/// ⭐⭐ BEP 27 / BEP 55: a hole-punch `connect` names a peer to dial. On a
/// private torrent that is a peer from outside the tracker, and it is not
/// dialled. The public control shows the same message IS acted on there.
#[test]
fn bep27_a_private_torrent_dials_no_peer_a_hole_punch_names() {
    use typhon_engine::peer::holepunch::{Punch, OUR_UT_HOLEPUNCH_ID};
    async fn punched(torrent: Arc<TorrentState>) -> u64 {
        let (ours, theirs) = pair().await;
        let mut peer = start_extended(torrent, ours, theirs);
        wait_for(&mut peer, "unchoke", |m| matches!(m, Message::Unchoke)).await;
        let before = dials();
        let target: SocketAddr = "93.184.216.34:6881".parse().unwrap();
        peer.send(Message::Extended {
            ext_id: OUR_UT_HOLEPUNCH_ID,
            payload: bytes::Bytes::from(Punch::Connect(target).encode()),
        })
        .await
        .expect("sent");
        peer.send(Message::KeepAlive).await.expect("sent");
        tokio::time::sleep(Duration::from_millis(300)).await;
        dials() - before
    }
    let _dials = dial_counters();
    rt().block_on(async {
        assert!(
            punched(seeding(8)).await > 0,
            "control: a public torrent acts on the connect"
        );
        assert_eq!(
            punched(private_seed(8)).await,
            0,
            "a private torrent dials nobody a peer names"
        );
        assert_eq!(
            punched(private_partial_seed(8)).await,
            0,
            "nor does one that says it is a partial seed"
        );
    });
}

/// Send one PEX message naming `n` public peers and report how many dials it
/// put on the engine's queue.
async fn pex_dialled(torrent: Arc<TorrentState>, n: u8) -> u64 {
    use typhon_engine::peer::extension::{build_pex_message, OUR_UT_PEX_ID};
    let (ours, theirs) = pair().await;
    let mut peer = start_extended(torrent, ours, theirs);
    wait_for(&mut peer, "unchoke", |m| matches!(m, Message::Unchoke)).await;
    let before = dials();
    let added: Vec<SocketAddr> = (0..n)
        .map(|i| SocketAddr::from(([93, 184, 216, i], 6881)))
        .collect();
    peer.send(Message::Extended {
        ext_id: OUR_UT_PEX_ID,
        payload: bytes::Bytes::from(build_pex_message(&added, &[])),
    })
    .await
    .expect("sent");
    peer.send(Message::KeepAlive).await.expect("sent");
    tokio::time::sleep(Duration::from_millis(300)).await;
    dials() - before
}

/// ⭐ BEP 11: the peers a PEX message names are dialled -- they used to be
/// counted and dropped -- and one sender gets at most one message's worth a
/// minute, so a peer cannot make us open connections without end.
#[test]
fn bep11_peers_learned_over_pex_are_dialled_within_a_budget() {
    use typhon_engine::peer::extension::PEX_DIALS_PER_MINUTE;
    let _dials = dial_counters();
    rt().block_on(async {
        assert_eq!(
            pex_dialled(seeding(8), 3).await,
            3,
            "every peer PEX named is put on the dial queue"
        );
        assert_eq!(
            pex_dialled(seeding(8), 60).await,
            u64::from(PEX_DIALS_PER_MINUTE),
            "past the sender's budget a named peer is not dialled"
        );
        assert_eq!(
            pex_dialled(private_seed(8), 3).await,
            0,
            "a private torrent dials nobody PEX names"
        );
        assert_eq!(
            pex_dialled(private_partial_seed(8), 3).await,
            0,
            "nor does one that says it is a partial seed"
        );
    });
}

/// A session with the extension protocol on, registered under `addr`.
fn start_extended_at(
    addr: SocketAddr,
    torrent: Arc<TorrentState>,
    ours: TcpStream,
    theirs: TcpStream,
) -> Framed<CryptoStream, BtCodec> {
    tokio::spawn(session::run(
        framed(ours),
        addr,
        torrent,
        Arc::new(DiskManager::new(16)),
        OUR_ID,
        THEIR_ID,
        false,
        true,
        true,
        None,
        16171,
        false, // we did not dial
    ));
    framed(theirs)
}

/// A BEP 10 handshake: `ut_pex` under `pex_id` if any, listening on `port`.
fn ext_handshake(pex_id: Option<i64>, port: i64) -> Message {
    use std::collections::BTreeMap;
    use typhon_engine::peer::bencode::Bencode;
    let mut m = BTreeMap::new();
    if let Some(id) = pex_id {
        m.insert(b"ut_pex".to_vec(), Bencode::Int(id));
    }
    let mut root = BTreeMap::new();
    root.insert(b"m".to_vec(), Bencode::Dict(m));
    root.insert(b"p".to_vec(), Bencode::Int(port));
    Message::Extended {
        ext_id: 0,
        payload: bytes::Bytes::from(Bencode::Dict(root).to_vec()),
    }
}

/// Two peers on one torrent; the first says it listens on 51413. Report what
/// the second, which advertised `ut_pex` under 7, is told over PEX.
async fn pex_told(torrent: Arc<TorrentState>) -> Option<Vec<SocketAddr>> {
    let other: SocketAddr = "93.184.216.34:40000".parse().unwrap();
    let (ours, theirs) = pair().await;
    let mut first = start_extended_at(other, torrent.clone(), ours, theirs);
    wait_for(&mut first, "unchoke", |m| matches!(m, Message::Unchoke)).await;
    first.send(ext_handshake(None, 51413)).await.expect("sent");
    first.send(Message::KeepAlive).await.expect("sent");
    tokio::time::sleep(Duration::from_millis(300)).await;

    let (ours, theirs) = pair().await;
    let me: SocketAddr = "93.184.216.35:40001".parse().unwrap();
    let mut second = start_extended_at(me, torrent, ours, theirs);
    wait_for(&mut second, "unchoke", |m| matches!(m, Message::Unchoke)).await;
    second
        .send(ext_handshake(Some(7), 6881))
        .await
        .expect("sent");
    let deadline = tokio::time::Instant::now() + Duration::from_millis(800);
    while let Ok(Some(Ok(msg))) = tokio::time::timeout_at(deadline, second.next()).await {
        if let Message::Extended { ext_id: 7, payload } = msg {
            return Some(typhon_engine::peer::extension::parse_pex(
                &payload,
                &typhon_engine::peer::extension::DEFAULT_POLICY,
            ));
        }
    }
    None
}

/// ⭐ BEP 11: we advertise `ut_pex`, so we send it. A peer that speaks it is
/// told who else is connected, at the port that peer LISTENS on -- not the
/// one its connection came from -- and a private torrent tells nobody.
#[test]
fn bep11_a_peer_that_speaks_pex_is_told_who_else_is_connected() {
    rt().block_on(async {
        assert_eq!(
            pex_told(seeding(8)).await,
            Some(vec!["93.184.216.34:51413".parse().unwrap()]),
            "the other peer, at its listen port"
        );
        assert_eq!(
            pex_told(private_seed(8)).await,
            None,
            "a private torrent sends no PEX"
        );
        assert_eq!(
            pex_told(private_partial_seed(8)).await,
            None,
            "nor does one that says it is a partial seed"
        );
    });
}

/// BEP 10: an extended message goes out under the id the RECEIVER announced
/// in its handshake. A peer that maps ut_metadata to 3 is answered under 3;
/// one that announced no id, or 0, is sent no ut_metadata message.
async fn metadata_reply_id(announce: Option<i64>) -> Option<u8> {
    use std::collections::BTreeMap;
    use typhon_engine::peer::bencode::Bencode;
    use typhon_engine::peer::extension::{build_metadata_request, OUR_UT_METADATA_ID};
    let (ours, theirs) = pair().await;
    let mut peer = start_extended(seeding(8), ours, theirs);
    wait_for(&mut peer, "unchoke", |m| matches!(m, Message::Unchoke)).await;
    let mut m = BTreeMap::new();
    if let Some(id) = announce {
        m.insert(b"ut_metadata".to_vec(), Bencode::Int(id));
    }
    let mut root = BTreeMap::new();
    root.insert(b"m".to_vec(), Bencode::Dict(m));
    peer.send(Message::Extended {
        ext_id: 0,
        payload: bytes::Bytes::from(Bencode::Dict(root).to_vec()),
    })
    .await
    .expect("sent");
    peer.send(Message::Extended {
        ext_id: OUR_UT_METADATA_ID,
        payload: bytes::Bytes::from(build_metadata_request(0)),
    })
    .await
    .expect("sent");
    // A reply, if one comes, comes at once; the wait only bounds the case
    // where none does.
    let deadline = tokio::time::Instant::now() + Duration::from_millis(800);
    while let Ok(Some(Ok(msg))) = tokio::time::timeout_at(deadline, peer.next()).await {
        if let Message::Extended { ext_id, payload } = msg {
            if ext_id != 0
                && typhon_engine::peer::extension::parse_metadata_message(&payload).is_some()
            {
                return Some(ext_id);
            }
        }
    }
    None
}

#[test]
fn a_metadata_reply_goes_out_under_the_id_the_peer_announced() {
    rt().block_on(async {
        assert_eq!(
            metadata_reply_id(Some(3)).await,
            Some(3),
            "the reply must carry the ut_metadata id the peer announced (3), not ours"
        );
        assert_eq!(
            metadata_reply_id(None).await,
            None,
            "a peer that announced no ut_metadata is sent no metadata message"
        );
        assert_eq!(
            metadata_reply_id(Some(0)).await,
            None,
            "an announced id of 0 withdraws ut_metadata: nothing is sent"
        );
    });
}

/// A public torrent of one metadata block, whose metainfo the store can hand
/// out, in the seeding state.
fn seeding_with_info_dict() -> Arc<TorrentState> {
    let name = "metadata-under-test";
    let mut bytes = b"d4:infod".to_vec();
    bytes.extend_from_slice(
        format!(
            "6:lengthi16384e4:name{}:{name}12:piece lengthi16384e6:pieces20:",
            name.len()
        )
        .as_bytes(),
    );
    bytes.extend_from_slice(&[7u8; 20]);
    bytes.extend_from_slice(b"ee");
    let parsed =
        typhon_engine::torrent::metainfo::parse_torrent_bytes(&bytes).expect("a valid torrent");
    let t = Arc::new(TorrentState::new(parsed, PathBuf::from("/tmp"), true));
    t.status
        .store(TorrentStatus::Seeding as u8, Ordering::Relaxed);
    let _ = t
        .blob_source
        .set(Arc::new(move |_: &str| Some(bytes.clone())));
    t
}

/// A peer that fetches the dict is served. One that asks for the same block
/// without end is not answered with data without end: past a bound the answer
/// is a reject.
#[test]
fn a_peer_asking_for_metadata_without_end_is_not_served_without_end() {
    use std::collections::BTreeMap;
    use typhon_engine::peer::bencode::Bencode;
    use typhon_engine::peer::extension::{
        build_metadata_request, parse_metadata_message, METADATA_DATA, METADATA_REJECT,
        OUR_UT_METADATA_ID,
    };
    const ASKED: usize = 300;
    rt().block_on(async {
        let (ours, theirs) = pair().await;
        let mut peer = start_extended(seeding_with_info_dict(), ours, theirs);
        wait_for(&mut peer, "unchoke", |m| matches!(m, Message::Unchoke)).await;
        let mut m = BTreeMap::new();
        m.insert(b"ut_metadata".to_vec(), Bencode::Int(3));
        let mut root = BTreeMap::new();
        root.insert(b"m".to_vec(), Bencode::Dict(m));
        peer.send(Message::Extended {
            ext_id: 0,
            payload: bytes::Bytes::from(Bencode::Dict(root).to_vec()),
        })
        .await
        .expect("sent");
        for _ in 0..ASKED {
            peer.send(Message::Extended {
                ext_id: OUR_UT_METADATA_ID,
                payload: bytes::Bytes::from(build_metadata_request(0)),
            })
            .await
            .expect("sent");
        }
        let (mut data, mut reject) = (0usize, 0usize);
        let mut first = None;
        while data + reject < ASKED {
            let left = Duration::from_secs(5);
            let Ok(Some(Ok(msg))) = tokio::time::timeout(left, peer.next()).await else {
                break;
            };
            if let Message::Extended { ext_id: 3, payload } = msg {
                match parse_metadata_message(&payload).map(|p| p.msg_type) {
                    Some(METADATA_DATA) => {
                        first.get_or_insert(METADATA_DATA);
                        data += 1;
                    }
                    Some(METADATA_REJECT) => {
                        first.get_or_insert(METADATA_REJECT);
                        reject += 1;
                    }
                    _ => {}
                }
            }
        }
        assert_eq!(first, Some(METADATA_DATA), "the first request is served");
        assert_eq!(
            data + reject,
            ASKED,
            "every request is answered, by data or by reject"
        );
        assert!(data >= 3, "a few retries are served: {data} data");
        assert!(
            data < 50,
            "{data} blocks of data to one peer for {ASKED} requests of one block"
        );
    });
}

// ---------------------------------------------------------------------------
// Upload rate cap
// ---------------------------------------------------------------------------

/// A seeding torrent with a real payload on disk, so requests are actually
/// served: `pieces` blocks of 16 KiB in one file.
fn seeding_with_payload(tag: &str, pieces: u32) -> (Arc<TorrentState>, PathBuf) {
    let dir = std::env::temp_dir().join(format!("peer-session-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let len = pieces as u64 * 16384;
    std::fs::write(dir.join("payload.bin"), vec![0x5Au8; len as usize]).unwrap();
    let mut m = meta(pieces);
    m.name = "payload.bin".into();
    m.files = vec![typhon_engine::torrent::meta::FileEntry {
        path: PathBuf::from("payload.bin"),
        offset: 0,
        length: len,
    }];
    let t = Arc::new(TorrentState::new(m, dir.clone(), true));
    t.status
        .store(TorrentStatus::Seeding as u8, Ordering::Relaxed);
    (t, dir)
}

/// Ask for every block, then count the payload bytes that arrive within
/// `window`, and the Rejects.
async fn pull(
    peer: &mut Framed<CryptoStream, BtCodec>,
    pieces: u32,
    window: Duration,
) -> (u64, u32) {
    wait_for(peer, "unchoke", |m| matches!(m, Message::Unchoke)).await;
    peer.send(Message::Interested).await.expect("sent");
    for i in 0..pieces {
        peer.feed(Message::Request {
            index: i,
            begin: 0,
            length: 16384,
        })
        .await
        .expect("fed");
    }
    peer.flush().await.expect("flushed");
    let deadline = tokio::time::Instant::now() + window;
    let (mut bytes, mut rejects) = (0u64, 0u32);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            break;
        }
        match tokio::time::timeout(left, peer.next()).await {
            Ok(Some(Ok(Message::Piece { data, .. }))) => {
                bytes += data.len() as u64;
                if bytes >= pieces as u64 * 16384 {
                    break;
                }
            }
            Ok(Some(Ok(Message::Reject { .. }))) => rejects += 1,
            Ok(Some(Ok(_))) => {}
            Ok(Some(Err(e))) => panic!("unreadable: {e}"),
            Ok(None) => panic!("the session hung up"),
            Err(_) => break,
        }
    }
    (bytes, rejects)
}

/// ⭐⭐ The cap is MEASURED on the wire: a torrent capped at 256 KiB/s sends,
/// over three seconds, 768 KiB give or take the burst -- not the 2 MiB the
/// peer asked for, which the uncapped control delivers in well under that.
/// Before 4.4 the setting existed and capped nothing.
#[test]
fn an_upload_cap_holds_on_the_wire() {
    rt().block_on(async {
        const PIECES: u32 = 128; // 2 MiB
                                 // Control: uncapped, everything arrives at once.
        let (t, dir) = seeding_with_payload("uncapped", PIECES);
        let (ours, theirs) = pair().await;
        let mut peer = start(t, true, ours, theirs);
        let (bytes, _) = pull(&mut peer, PIECES, Duration::from_secs(3)).await;
        assert_eq!(
            bytes,
            PIECES as u64 * 16384,
            "control: uncapped, the whole 2 MiB arrives"
        );
        let _ = std::fs::remove_dir_all(dir);

        // Capped at 256 KiB/s.
        let (t, dir) = seeding_with_payload("capped", PIECES);
        t.set_rate_limits(Some(256 * 1024), None);
        let (ours, theirs) = pair().await;
        let mut peer = start(t, true, ours, theirs);
        let (bytes, rejects) = pull(&mut peer, PIECES, Duration::from_secs(3)).await;
        let kib = bytes / 1024;
        // 3 s x 256 KiB/s = 768 KiB, plus the 64 KiB burst and the block in
        // hand. -15% / +15% around that.
        assert!(
            (650..=900).contains(&kib),
            "256 KiB/s over 3 s sent {kib} KiB"
        );
        assert_eq!(rejects, 0, "a capped request is deferred, not refused");
        let _ = std::fs::remove_dir_all(dir);
    });
}

/// ⭐ A capped session keeps READING: a Cancel sent while its requests wait
/// on the cap is acted on at once (BEP 6: answered with a Reject), instead of
/// sitting in the socket until the queue ahead of it has drained.
#[test]
fn a_capped_session_still_hears_the_peer() {
    rt().block_on(async {
        const PIECES: u32 = 32;
        let (t, dir) = seeding_with_payload("cancel", PIECES);
        t.set_rate_limits(Some(16 * 1024), None); // one block a second
        let (ours, theirs) = pair().await;
        let mut peer = start(t, true, ours, theirs);
        wait_for(&mut peer, "unchoke", |m| matches!(m, Message::Unchoke)).await;
        peer.send(Message::Interested).await.expect("sent");
        for i in 0..PIECES {
            peer.feed(Message::Request {
                index: i,
                begin: 0,
                length: 16384,
            })
            .await
            .expect("fed");
        }
        peer.flush().await.expect("flushed");
        let last = PIECES - 1;
        peer.send(Message::Cancel {
            index: last,
            begin: 0,
            length: 16384,
        })
        .await
        .expect("sent");
        // At 16 KiB/s the last block is ~30 s away; its Reject must come now.
        let started = tokio::time::Instant::now();
        let m = wait_for(
            &mut peer,
            "reject of the cancelled block",
            |m| matches!(m, Message::Reject { index, .. } if *index == last),
        )
        .await;
        assert!(matches!(m, Message::Reject { .. }));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "took {:?}",
            started.elapsed()
        );
        let _ = std::fs::remove_dir_all(dir);
    });
}

/// The bitfield a session sends first.
async fn opening_bitfield(t: Arc<TorrentState>) -> Vec<u8> {
    let (ours, theirs) = pair().await;
    let mut peer = start(t, false, ours, theirs);
    match wait_for(&mut peer, "bitfield", |m| {
        matches!(m, Message::Bitfield { .. })
    })
    .await
    {
        Message::Bitfield { data } => data.to_vec(),
        _ => unreachable!(),
    }
}

fn cut_to_pieces(dir: &std::path::Path, pieces: u64) {
    std::fs::OpenOptions::new()
        .write(true)
        .open(dir.join("payload.bin"))
        .unwrap()
        .set_len(pieces * 16384)
        .unwrap();
}

/// ⭐ What the saved state says we hold is checked against the files before a
/// peer is told: a record claiming all four pieces of a file that holds two
/// offers two, not four.
#[test]
fn a_seed_whose_file_is_cut_short_does_not_claim_the_missing_pieces() {
    rt().block_on(async {
        let (t, dir) = seeding_with_payload("cutshort", 4);
        cut_to_pieces(&dir, 2);
        let bits = opening_bitfield(t).await;
        assert_eq!(bits[0], 0b1100_0000, "only the two pieces the file holds");
        let _ = std::fs::remove_dir_all(dir);
    });
}

/// A file that is gone: nothing is offered.
#[test]
fn a_seed_whose_file_is_gone_claims_nothing() {
    rt().block_on(async {
        let (t, dir) = seeding_with_payload("filegone", 4);
        std::fs::remove_file(dir.join("payload.bin")).unwrap();
        let bits = opening_bitfield(t).await;
        assert_eq!(bits[0], 0, "no piece of a file that is not there");
        let _ = std::fs::remove_dir_all(dir);
    });
}

/// A download whose picker was restored claiming everything, over a file
/// that holds half of it.
#[test]
fn a_restored_picker_claiming_more_than_the_file_holds_is_cut_down() {
    rt().block_on(async {
        let (seed, dir) = seeding_with_payload("pickerclaim", 4);
        let t = Arc::new(TorrentState::new(seed.meta.clone(), dir.clone(), false));
        t.status
            .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
        t.picker
            .get()
            .expect("a download has a picker")
            .lock()
            .unwrap()
            .import_bitfield(&[0xF0]);
        cut_to_pieces(&dir, 2);
        let bits = opening_bitfield(t).await;
        assert_eq!(bits[0], 0b1100_0000);
        let _ = std::fs::remove_dir_all(dir);
    });
}

/// A file that is whole changes nothing.
#[test]
fn a_seed_whose_file_is_whole_still_says_it_has_everything() {
    rt().block_on(async {
        let (t, dir) = seeding_with_payload("filewhole", 4);
        let (ours, theirs) = pair().await;
        let mut peer = start(t, true, ours, theirs);
        wait_for(&mut peer, "have all", |m| matches!(m, Message::HaveAll)).await;
        let _ = std::fs::remove_dir_all(dir);
    });
}

/// Endgame: the piece is asked of this peer while another peer is fetching it
/// too. When it is in (the torrent's Have broadcast), what is still on the
/// wire to this peer is cancelled, so it stops sending bytes we would throw
/// away.
#[test]
fn a_request_in_flight_is_cancelled_when_another_peer_completes_the_piece() {
    rt().block_on(async {
        let torrent = Arc::new(TorrentState::new(meta(1), PathBuf::from("/tmp"), false));
        torrent
            .status
            .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
        // Subscribed at session start only when the channel exists.
        let have = torrent.have_sender();
        // Another peer already fetches the only piece: no free piece, endgame.
        torrent
            .picker
            .get()
            .unwrap()
            .lock()
            .unwrap()
            .start_piece(0, 16384, 16384, 777);

        let (ours, theirs) = pair().await;
        let mut peer = start(torrent.clone(), true, ours, theirs);
        peer.send(Message::HaveAll).await.expect("sent");
        peer.send(Message::Unchoke).await.expect("sent");
        let req = wait_for(&mut peer, "request", |m| {
            matches!(m, Message::Request { .. })
        })
        .await;

        // The other peer finishes it.
        torrent.picker.get().unwrap().lock().unwrap().set_have(0);
        have.send(0).ok();

        let cancel = wait_for(&mut peer, "cancel", |m| matches!(m, Message::Cancel { .. })).await;
        match (req, cancel) {
            (
                Message::Request {
                    index,
                    begin,
                    length,
                },
                Message::Cancel {
                    index: ci,
                    begin: cb,
                    length: cl,
                },
            ) => assert_eq!((index, begin, length), (ci, cb, cl)),
            other => panic!("{other:?}"),
        }
    });
}

/// ⭐ An address blocked between the check at the accept (or the dial) and the
/// start of the session: that session has no later change of the list to wait
/// for, so it has to look for itself. It used to take the list as already
/// checked, and the blocked peer stayed for as long as it liked.
#[test]
fn a_peer_blocked_during_its_handshake_is_not_kept() {
    use typhon_engine::ipfilter as f;
    // An address of this test alone: the filter is the whole process's.
    let addr: SocketAddr = "198.51.100.66:6881".parse().unwrap();
    f::install(Some(f::IpFilter::parse("198.51.100.66").0));
    let dropped = f::DROPPED.load(Ordering::Relaxed);
    rt().block_on(async {
        let (ours, theirs) = pair().await;
        let torrent = seeding(4);
        let run = tokio::spawn(session::run(
            framed(ours),
            addr,
            torrent.clone(),
            Arc::new(DiskManager::new(16)),
            OUR_ID,
            THEIR_ID,
            false,
            true,
            false,
            None,
            0,
            false,
        ));
        // Held open by the peer: only the session can end it.
        let _peer = framed(theirs);
        let ended = tokio::time::timeout(Duration::from_secs(5), run).await;
        f::install(None);
        assert!(ended.is_ok(), "the blocked peer is still connected");
        assert_eq!(torrent.peers_connected.load(Ordering::Relaxed), 0);
    });
    assert_eq!(f::DROPPED.load(Ordering::Relaxed), dropped + 1);
}

/// ⭐ On a private torrent the handshake that reaches the wire offers no
/// extension: no PEX, no hole punch, no metadata. A partial seed's says
/// `upload_only` (BEP 21), a complete one's does not.
#[test]
fn bep21_a_private_torrent_says_what_it_is_and_offers_no_extension() {
    rt().block_on(async {
        for (torrent, upload_only) in [(private_partial_seed(8), true), (private_seed(8), false)] {
            let (ours, theirs) = pair().await;
            let mut peer = start_extended(torrent, ours, theirs);
            let said = wait_for(&mut peer, "extension handshake", |m| {
                matches!(m, Message::Extended { ext_id: 0, .. })
            })
            .await;
            let Message::Extended { payload, .. } = said else {
                unreachable!("waited for it")
            };
            let said = String::from_utf8(payload.to_vec()).unwrap();
            assert!(said.starts_with("d1:mde1:pi16171e"), "{said}");
            assert_eq!(said.contains("11:upload_onlyi1e"), upload_only, "{said}");
            for never in ["ut_pex", "ut_holepunch", "ut_metadata", "metadata_size"] {
                assert!(!said.contains(never), "{never} in {said}");
            }
        }
    });
}

/// A BEP 10 handshake that offers `lt_donthave` under 9.
fn speaks_donthave() -> Message {
    Message::Extended {
        ext_id: 0,
        payload: bytes::Bytes::from_static(b"d1:md11:lt_donthavei9eee"),
    }
}

/// Every message up to and including the one that matches.
async fn read_until<F: Fn(&Message) -> bool>(
    peer: &mut Framed<CryptoStream, BtCodec>,
    pred: F,
) -> Vec<Message> {
    let mut seen = Vec::new();
    loop {
        let m = tokio::time::timeout(Duration::from_secs(5), peer.next())
            .await
            .expect("in time")
            .expect("still open")
            .expect("readable");
        let done = pred(&m);
        seen.push(m);
        if done {
            return seen;
        }
    }
}

fn dont_haves(seen: &[Message]) -> Vec<u32> {
    seen.iter()
        .filter_map(|m| match m {
            Message::Extended { ext_id: 9, payload } => {
                typhon_engine::peer::extension::parse_dont_have(payload)
            }
            _ => None,
        })
        .collect()
}

/// ⭐ BEP 54: a seed that loses pieces says so to the peer it had offered them
/// to, under the id that peer gave, and says Have again once they are back.
/// The session is idle: nothing but the loss wakes it.
#[test]
fn bep54_a_seed_that_loses_a_piece_tells_its_peer_and_says_when_it_is_back() {
    rt().block_on(async {
        let torrent = seeding(8);
        let (ours, theirs) = pair().await;
        let mut peer = start_extended(torrent.clone(), ours, theirs);
        wait_for(&mut peer, "unchoke", |m| matches!(m, Message::Unchoke)).await;
        peer.send(speaks_donthave()).await.expect("sent");
        tokio::time::sleep(Duration::from_millis(200)).await;

        assert_eq!(torrent.retract_pieces(&[2, 5], "gone"), 2);
        let seen = read_until(&mut peer, |m| {
            matches!(m, Message::Extended { ext_id: 9, payload } if payload[..] == [0, 0, 0, 5])
        })
        .await;
        assert_eq!(dont_haves(&seen), [2, 5]);

        let was_lost = torrent.picker.get().unwrap().lock().unwrap().set_have(2);
        assert!(was_lost);
        torrent.wake_sessions();
        let seen = read_until(&mut peer, |m| matches!(m, Message::Have { .. })).await;
        assert!(matches!(seen.last(), Some(Message::Have { piece: 2 })));
        assert!(dont_haves(&seen).is_empty(), "each loss is told once");
    });
}

/// BEP 54: a loss that comes before the peer's own handshake is told once the
/// peer has said it speaks the extension.
#[test]
fn bep54_a_loss_before_the_peers_handshake_is_told_after_it() {
    rt().block_on(async {
        let torrent = seeding(8);
        let (ours, theirs) = pair().await;
        let mut peer = start_extended(torrent.clone(), ours, theirs);
        wait_for(&mut peer, "unchoke", |m| matches!(m, Message::Unchoke)).await;
        torrent.retract_pieces(&[3], "gone");
        tokio::time::sleep(Duration::from_millis(200)).await;
        peer.send(speaks_donthave()).await.expect("sent");
        let seen = read_until(&mut peer, |m| {
            matches!(m, Message::Extended { ext_id: 9, .. })
        })
        .await;
        assert_eq!(dont_haves(&seen), [3]);
    });
}

/// BEP 54 / BEP 27: a private torrent offers no extension, so it says nothing
/// of a loss, and a peer's unasked `lt_donthave` changes nothing.
#[test]
fn bep54_a_private_torrent_neither_says_nor_hears_a_lost_piece() {
    async fn pieces_left(torrent: Arc<TorrentState>) -> (u32, Vec<u32>) {
        let (ours, theirs) = pair().await;
        let mut peer = start_extended(torrent.clone(), ours, theirs);
        wait_for(&mut peer, "unchoke", |m| matches!(m, Message::Unchoke)).await;
        peer.send(speaks_donthave()).await.expect("sent");
        for piece in [1, 4] {
            peer.send(Message::Have { piece }).await.expect("sent");
        }
        peer.send(Message::Extended {
            ext_id: typhon_engine::peer::extension::OUR_LT_DONTHAVE_ID,
            payload: bytes::Bytes::from(typhon_engine::peer::extension::build_dont_have(4)),
        })
        .await
        .expect("sent");
        tokio::time::sleep(Duration::from_millis(200)).await;
        torrent.retract_pieces(&[2], "gone");
        let mut seen = Vec::new();
        while let Ok(Some(Ok(m))) =
            tokio::time::timeout(Duration::from_millis(400), peer.next()).await
        {
            seen.push(m);
        }
        let held = torrent.peers.snapshot()[0]
            .num_pieces_have
            .load(Ordering::Relaxed);
        (held, dont_haves(&seen))
    }
    rt().block_on(async {
        assert_eq!(
            pieces_left(seeding(8)).await,
            (1, vec![2]),
            "control: a public torrent does both"
        );
        assert_eq!(pieces_left(private_seed(8)).await, (2, vec![]));
    });
}

/// An incomplete torrent, as a download that was added and never run: a picker,
/// nothing held, `Downloading`.
fn incomplete(num_pieces: u32, seed_only: bool) -> Arc<TorrentState> {
    let t = Arc::new(TorrentState::new(
        meta(num_pieces),
        PathBuf::from("/tmp"),
        false,
    ));
    t.status
        .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);
    t.seed_only.store(seed_only, Ordering::Relaxed);
    t
}

async fn released(torrent: &Arc<TorrentState>) -> bool {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while torrent.peers_connected.load(Ordering::Relaxed) != 0 {
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    true
}

/// A seed-only torrent never asks for a piece, and a peer that holds every one
/// wants nothing from it: the connection is dead both ways, and is dropped as
/// it is for a complete torrent. The torrent stays `Downloading` while it is
/// incomplete, so the status alone used to keep the socket for ever.
#[test]
fn a_seed_only_torrent_drops_a_peer_that_has_everything() {
    rt().block_on(async {
        let torrent = incomplete(64, true);
        let (ours, theirs) = pair().await;
        let mut peer = start(torrent.clone(), true, ours, theirs);
        wait_for(&mut peer, "unchoke", |m| matches!(m, Message::Unchoke)).await;
        peer.send(Message::HaveAll).await.expect("have all");
        assert!(
            released(&torrent).await,
            "a seed kept on a seed-only torrent"
        );
    });
}

/// The same with a bitfield, for a peer that did not negotiate the fast extension.
#[test]
fn a_seed_only_torrent_drops_a_full_bitfield_too() {
    rt().block_on(async {
        let torrent = incomplete(64, true);
        let (ours, theirs) = pair().await;
        let mut peer = start(torrent.clone(), false, ours, theirs);
        wait_for(&mut peer, "unchoke", |m| matches!(m, Message::Unchoke)).await;
        peer.send(Message::Bitfield {
            data: bytes::Bytes::from(vec![0xFFu8; 8]),
        })
        .await
        .expect("bitfield");
        assert!(
            released(&torrent).await,
            "a seed kept on a seed-only torrent"
        );
    });
}

/// A torrent that does download keeps the seeds: they are where it gets its pieces.
#[test]
fn a_downloading_torrent_keeps_a_peer_that_has_everything() {
    rt().block_on(async {
        let torrent = incomplete(64, false);
        let (ours, theirs) = pair().await;
        let mut peer = start(torrent.clone(), true, ours, theirs);
        wait_for(&mut peer, "unchoke", |m| matches!(m, Message::Unchoke)).await;
        peer.send(Message::HaveAll).await.expect("have all");
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(torrent.peers_connected.load(Ordering::Relaxed), 1);
    });
}

/// A seed-only torrent still serves a peer that is missing pieces.
#[test]
fn a_seed_only_torrent_keeps_a_peer_that_lacks_pieces() {
    rt().block_on(async {
        let torrent = incomplete(64, true);
        let (ours, theirs) = pair().await;
        let mut peer = start(torrent.clone(), true, ours, theirs);
        wait_for(&mut peer, "unchoke", |m| matches!(m, Message::Unchoke)).await;
        peer.send(Message::HaveNone).await.expect("have none");
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(torrent.peers_connected.load(Ordering::Relaxed), 1);
    });
}

/// CHARACTERISATION of a flag changed under a live connection. The drop is
/// decided when a peer says what it holds (or finishes piece by piece), so a
/// seed kept while the torrent still downloaded is not cut by the flag
/// alone: it goes the next time it announces something that completes it.
/// A torrent that is made seed-only keeps its seeds until then. If that is
/// ever changed to drop them at once, this is the test that says so.
#[test]
fn a_seed_kept_before_the_flag_was_set_is_not_cut_by_the_flag_alone() {
    rt().block_on(async {
        let torrent = incomplete(64, false);
        let (ours, theirs) = pair().await;
        let mut peer = start(torrent.clone(), true, ours, theirs);
        wait_for(&mut peer, "unchoke", |m| matches!(m, Message::Unchoke)).await;
        peer.send(Message::HaveAll).await.expect("have all");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(torrent.peers_connected.load(Ordering::Relaxed), 1, "kept");
        torrent.seed_only.store(true, Ordering::Relaxed);
        // Something that says nothing new: the peer already holds everything.
        peer.send(Message::KeepAlive).await.expect("keep alive");
        peer.send(Message::Have { piece: 3 }).await.expect("have");
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(
            torrent.peers_connected.load(Ordering::Relaxed),
            1,
            "the flag alone cut a connection that said nothing new"
        );
    });
}

/// And a seed that is announced after the flag is on is dropped, whatever the
/// connection did before: a peer that opened with nothing and then finishes
/// piece by piece reaches the same state by another road.
#[test]
fn a_peer_that_becomes_a_seed_after_the_flag_was_set_is_dropped() {
    rt().block_on(async {
        let torrent = incomplete(8, true);
        let (ours, theirs) = pair().await;
        let mut peer = start(torrent.clone(), true, ours, theirs);
        wait_for(&mut peer, "unchoke", |m| matches!(m, Message::Unchoke)).await;
        peer.send(Message::HaveNone).await.expect("have none");
        for piece in 0..8u32 {
            peer.send(Message::Have { piece }).await.expect("have");
        }
        assert!(released(&torrent).await, "the finished peer was kept");
    });
}
