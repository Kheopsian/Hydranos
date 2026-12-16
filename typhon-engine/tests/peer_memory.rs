//! What an idle connected peer holds in heap, by allocation size, measured
//! with a counting allocator. A seedbox holds tens of thousands of
//! connections, so each byte here is multiplied by that many.
//!
//! `cargo test --test peer_memory -- --nocapture`
//!
//! Its own test binary: the counting allocator is global to it.

use std::alloc::{GlobalAlloc, Layout, System};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::codec::Framed;
use typhon_engine::peer::message::Message;

use typhon_engine::crypto::stream::CryptoStream;
use typhon_engine::disk::DiskManager;
use typhon_engine::peer::session;
use typhon_engine::peer::transport::PeerTransport;
use typhon_engine::torrent::meta::{TorrentMeta, TorrentState, TorrentStatus};
use typhon_engine::wire::codec::{peer_framed, BtCodec};

/// The counters are the process's: one test measures at a time.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn exclusive() -> std::sync::MutexGuard<'static, ()> {
    ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner())
}

struct Counting;
/// Live bytes and live blocks per power-of-two size class.
static BYTES: [AtomicIsize; 40] = [const { AtomicIsize::new(0) }; 40];
static BLOCKS: [AtomicIsize; 40] = [const { AtomicIsize::new(0) }; 40];

fn class(n: usize) -> usize {
    (usize::BITS - n.max(1).leading_zeros()) as usize
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let c = class(l.size());
        BYTES[c].fetch_add(l.size() as isize, Ordering::Relaxed);
        BLOCKS[c].fetch_add(1, Ordering::Relaxed);
        System.alloc(l)
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        let c = class(l.size());
        BYTES[c].fetch_sub(l.size() as isize, Ordering::Relaxed);
        BLOCKS[c].fetch_sub(1, Ordering::Relaxed);
        System.dealloc(p, l)
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        let (a, b) = (class(l.size()), class(n));
        BYTES[a].fetch_sub(l.size() as isize, Ordering::Relaxed);
        BLOCKS[a].fetch_sub(1, Ordering::Relaxed);
        BYTES[b].fetch_add(n as isize, Ordering::Relaxed);
        BLOCKS[b].fetch_add(1, Ordering::Relaxed);
        System.realloc(p, l, n)
    }
}

#[global_allocator]
static A: Counting = Counting;

fn snapshot() -> (Vec<isize>, Vec<isize>) {
    (
        BYTES.iter().map(|a| a.load(Ordering::Relaxed)).collect(),
        BLOCKS.iter().map(|a| a.load(Ordering::Relaxed)).collect(),
    )
}

const OUR_ID: [u8; 20] = *b"-TY4R00-aaaaaaaaaaaa";
const THEIR_ID: [u8; 20] = *b"-qB5220-bbbbbbbbbbbb";

#[test]
fn an_idle_seeding_peer_costs() {
    let _one = exclusive();
    let (per_peer, _) = idle_seeding_peer(300, 200, false);
    // Measured 7.5 KiB when this was written: two 1 KiB buffers, the
    // session's own state, and the client ends' read buffers. Before the
    // buffers started small it was 8 KiB more. Raise it on purpose.
    assert!(
        per_peer <= 10_000,
        "an idle connection holds {} bytes",
        per_peer
    );
}

/// What the remote peer's bitfield adds to a connection, by piece count.
/// `with_picker` is the state of a torrent that is still downloading.
#[test]
fn a_remote_bitfield_costs_a_connection_one_bit_per_piece() {
    let _one = exclusive();
    let base = idle_seeding_peer(300, 100, false).0;
    for pieces in [4_096u32, 30_000, 200_000] {
        let (cost, _) = idle_seeding_peer(pieces, 100, false);
        println!(
            "{:>8} pieces: {:>8} B per peer ({:+} over 300 pieces; bitfield itself {} B)",
            pieces,
            cost,
            cost - base,
            pieces.div_ceil(8)
        );
        // Measured: about twice the bitfield (the copy kept, and the read
        // buffer that grew to take it). Bound it so a third copy shows.
        assert!(
            cost - base <= 3 * pieces.div_ceil(8) as isize + 2_000,
            "{} pieces cost {} B over the base",
            pieces,
            cost - base
        );
    }
}

/// Returns (bytes per peer, peers connected).
#[allow(non_snake_case)]
fn idle_seeding_peer(num_pieces: u32, n: usize, _with_picker: bool) -> (isize, usize) {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut m = TorrentMeta::default();
        m.info_hash = [0x5A; 20];
        m.name = "t".into();
        m.num_pieces = num_pieces;
        m.piece_length = 262144;
        m.total_size = num_pieces as u64 * 262144;
        let t = Arc::new(TorrentState::new(m, PathBuf::from("/tmp"), true));
        t.status
            .store(TorrentStatus::Seeding as u8, Ordering::Relaxed);
        let disk = Arc::new(DiskManager::new(16));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();

        let N: usize = n;
        let mut theirs = Vec::new();
        let mut ours = Vec::new();
        for _ in 0..N {
            let c = TcpStream::connect(at).await.unwrap();
            let (s, _) = listener.accept().await.unwrap();
            theirs.push(Framed::new(
                CryptoStream::plain(PeerTransport::Tcp(c)),
                BtCodec::new(),
            ));
            ours.push(s);
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        let (b0, n0) = snapshot();
        for (i, s) in ours.into_iter().enumerate() {
            let addr: SocketAddr = format!("10.1.{}.{}:6881", i / 250, i % 250 + 1)
                .parse()
                .unwrap();
            let framed = peer_framed(CryptoStream::plain(PeerTransport::Tcp(s)));
            tokio::spawn(session::run(
                framed,
                addr,
                t.clone(),
                disk.clone(),
                OUR_ID,
                THEIR_ID,
                false,
                true,
                true,
                None,
                6881,
                false,
            ));
        }
        for c in theirs.iter_mut() {
            let _ = c
                .send(Message::Bitfield {
                    data: bytes::Bytes::from(vec![0x0Fu8; (num_pieces as usize).div_ceil(8)]),
                })
                .await;
            let _ = c.send(Message::Interested).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), c.next()).await;
            let _ = tokio::time::timeout(Duration::from_millis(50), c.next()).await;
        }
        tokio::time::sleep(Duration::from_millis(800)).await;
        let (b1, n1) = snapshot();
        let mut total = 0isize;
        for c in 0..40 {
            let db = b1[c] - b0[c];
            let dn = n1[c] - n0[c];
            total += db;
            if dn.abs() >= (N as isize) / 2 {
                println!(
                    "class 2^{:<2} ({:>7} B): {:>5.2} blocks/peer, {:>8.1} B/peer",
                    c - 1,
                    1usize << (c.max(1) - 1),
                    dn as f64 / N as f64,
                    db as f64 / N as f64
                );
            }
        }
        println!(
            "TOTAL {:.0} B per peer, {} sessions (includes the client ends' read buffers)",
            total as f64 / N as f64,
            t.peers_connected.load(Ordering::Relaxed)
        );
        assert_eq!(t.peers_connected.load(Ordering::Relaxed), N);
        (total / N as isize, N)
    })
}

/// Sending a block leaves nothing behind. An encrypted block goes through two
/// buffers, the framing's and the cipher's queue, each grown to the block's 16
/// KiB; a connection that then idles must hold neither. Driven through a real
/// session, so it is `serve_block` itself that is measured.
#[test]
fn a_connection_that_served_a_block_holds_no_more_than_before() {
    use typhon_engine::crypto::rc4::Rc4;
    use typhon_engine::torrent::meta::FileEntry;
    let _one = exclusive();
    let dir = std::env::temp_dir().join(format!("peer-memory-served-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("payload.bin"), vec![0x5Au8; 4 * 16384]).unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let grew = rt.block_on(async {
        const N: usize = 50;
        let mut m = TorrentMeta::default();
        m.info_hash = [0x5B; 20];
        m.name = "payload.bin".into();
        m.num_pieces = 4;
        m.piece_length = 16384;
        m.total_size = 4 * 16384;
        m.files = vec![FileEntry {
            path: PathBuf::from("payload.bin"),
            offset: 0,
            length: 4 * 16384,
        }];
        let t = Arc::new(TorrentState::new(m, dir.clone(), true));
        t.status
            .store(TorrentStatus::Seeding as u8, Ordering::Relaxed);
        let disk = Arc::new(DiskManager::new(16));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let mut peers = Vec::new();
        for i in 0..N {
            let c = TcpStream::connect(at).await.unwrap();
            let (s, _) = listener.accept().await.unwrap();
            let (down, up) = (|| Rc4::new(b"seed to peer"), || Rc4::new(b"peer to seed"));
            let ours = CryptoStream::new(PeerTransport::Tcp(s), Some(down()), Some(up()));
            let theirs = CryptoStream::new(PeerTransport::Tcp(c), Some(up()), Some(down()));
            let addr: SocketAddr = format!("10.2.0.{}:6881", i + 1).parse().unwrap();
            tokio::spawn(session::run(
                peer_framed(ours),
                addr,
                t.clone(),
                disk.clone(),
                OUR_ID,
                THEIR_ID,
                true,
                true,
                false,
                None,
                0,
                false,
            ));
            peers.push(peer_framed(theirs));
        }
        /// Read until `want`, then let go of this end's own read buffer, which
        /// is the test's and not the connection's under measure.
        async fn until(p: &mut Framed<CryptoStream, BtCodec>, want: impl Fn(&Message) -> bool) {
            tokio::time::timeout(Duration::from_secs(10), async {
                while !want(&p.next().await.expect("still open").expect("readable")) {}
            })
            .await
            .expect("the message came");
            assert!(p.read_buffer().is_empty(), "nothing was left unread");
            *p.read_buffer_mut() = bytes::BytesMut::new();
        }
        for p in peers.iter_mut() {
            p.send(Message::Interested).await.unwrap();
            until(p, |m| matches!(m, Message::Unchoke)).await;
        }
        // One block first: what serving builds once for everybody (the open
        // file, the cached piece) is not a connection's.
        let ask = async |peers: &mut [Framed<CryptoStream, BtCodec>]| {
            for p in peers.iter_mut() {
                p.send(Message::Request {
                    index: 0,
                    begin: 0,
                    length: 16384,
                })
                .await
                .unwrap();
                until(p, |m| matches!(m, Message::Piece { .. })).await;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        };
        let (first, rest) = peers.split_at_mut(1);
        ask(first).await;
        let (b0, _) = snapshot();
        ask(rest).await;
        let (b1, _) = snapshot();
        (0..40).map(|c| b1[c] - b0[c]).sum::<isize>() / (N as isize - 1)
    });
    let _ = std::fs::remove_dir_all(&dir);
    println!("a served block leaves {grew} B on its connection");
    assert!(
        grew <= 4_096,
        "a connection kept {grew} bytes after sending one block"
    );
}

/// The size of the futures a connection's task holds for its whole life: a
/// spawned future is allocated whole, at its largest state.
#[test]
fn the_futures_a_connection_holds() {
    let _one = exclusive();
    use typhon_engine::tracker::dial_peer;
    let t = Arc::new(TorrentState::new(
        TorrentMeta::default(),
        PathBuf::from("/tmp"),
        true,
    ));
    let disk = Arc::new(DiskManager::new(16));
    let egress = typhon_engine::netpin::Egress::default();
    let addr: SocketAddr = "10.0.0.1:6881".parse().unwrap();
    let dial = dial_peer(addr, t.clone(), disk.clone(), OUR_ID, None, 6881, &egress);
    let size = std::mem::size_of_val(&dial);
    println!("dial_peer future: {size} B");
    assert!(
        size <= 8192,
        "the dial task grew to {size} bytes: it is held per connection"
    );
}

/// What a uTP connection holds, both ends together, for the library's default
/// receive window and for a smaller one. The out-of-order queue is sized from
/// the window (window / segment size slots) and built whole when the
/// connection opens, so it is paid per connection, idle or not.
fn utp_cost(rx: Option<usize>, tx_initial: Option<usize>) -> isize {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let opts = || librqbit_utp::SocketOpts {
            vsock_rx_bufsize_bytes: rx.and_then(std::num::NonZeroUsize::new),
            vsock_tx_bufsize_bytes_initial: tx_initial.and_then(std::num::NonZeroUsize::new),
            max_live_vsocks: std::num::NonZeroUsize::new(4096),
            ..Default::default()
        };
        let a = librqbit_utp::UtpSocketUdp::new_udp_with_opts(
            "127.0.0.1:0".parse().unwrap(),
            opts(),
            Default::default(),
        )
        .await
        .unwrap();
        let b = librqbit_utp::UtpSocketUdp::new_udp_with_opts(
            "127.0.0.1:0".parse().unwrap(),
            opts(),
            Default::default(),
        )
        .await
        .unwrap();
        // One first, so the sockets' own lazily built state is not counted.
        let mut keep = Vec::new();
        let (c, s) = tokio::join!(a.connect(b.bind_addr()), b.accept());
        keep.push((c.unwrap(), s.unwrap()));
        tokio::time::sleep(Duration::from_millis(200)).await;
        let (b0, _) = snapshot();
        const N: usize = 100;
        for _ in 0..N {
            let (c, s) = tokio::join!(a.connect(b.bind_addr()), b.accept());
            keep.push((c.unwrap(), s.unwrap()));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        let (b1, _) = snapshot();
        let total: isize = (0..40).map(|c| b1[c] - b0[c]).sum();
        drop(keep);
        total / N as isize
    })
}

#[test]
fn a_utp_connection_costs() {
    let _one = exclusive();
    let library = utp_cost(None, None) / 2;
    let lean = utp_cost(Some(256 * 1024), Some(8 * 1024)) / 2;
    println!("uTP connection, per end: library {library} B, lean {lean} B");
    // Measured when this was written: about 94 KiB and 34 KiB. A TCP
    // connection is 15 KiB; the lean figure must stay within a few of those.
    assert!(
        library > 70_000,
        "the library's own buffers are not what they were: {library}"
    );
    assert!(lean < 45_000, "a lean uTP connection holds {lean} bytes");
}

#[test]
fn a_hoard_sized_engine_gets_lean_utp_buffers_and_a_race_engine_the_library_ones() {
    let _one = exclusive();
    use typhon_engine::peer::UtpMemory;
    // The two defaults: hoard 12,000 connections, race 4,000.
    assert_eq!(UtpMemory::for_connections(12_000), UtpMemory::LEAN);
    assert_eq!(UtpMemory::for_connections(120_000), UtpMemory::LEAN);
    assert_eq!(UtpMemory::for_connections(0), UtpMemory::LEAN, "no ceiling");
    assert_eq!(UtpMemory::for_connections(4_000), UtpMemory::LIBRARY);
    assert_eq!(UtpMemory::for_connections(7_999), UtpMemory::LIBRARY);
    assert_eq!(UtpMemory::for_connections(8_000), UtpMemory::LEAN);
}

/// The lean buffers still carry a transfer, both ways, whole.
#[test]
fn a_lean_utp_connection_still_carries_data() {
    let _one = exclusive();
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use typhon_engine::peer::UtpHandle;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        use typhon_engine::peer::UtpMemory;
        let a = UtpHandle::bind_with(0, None, UtpMemory::LEAN)
            .await
            .unwrap();
        let b = UtpHandle::bind_with(0, None, UtpMemory::LEAN)
            .await
            .unwrap();
        let (sa, sb) = (a.get().unwrap(), b.get().unwrap());
        let (c, s) = tokio::join!(
            sa.connect(std::net::SocketAddr::from((
                [127, 0, 0, 1],
                sb.bind_addr().port()
            ))),
            sb.accept()
        );
        let (mut c, mut s) = (c.unwrap(), s.unwrap());
        const LEN: usize = 4 * 1024 * 1024;
        let data: Vec<u8> = (0..LEN).map(|i| (i % 251) as u8).collect();
        let up = data.clone();
        let writer = tokio::spawn(async move {
            c.write_all(&up).await.unwrap();
            let mut back = vec![0u8; 1024];
            c.read_exact(&mut back).await.unwrap();
            c.shutdown().await.ok();
            back
        });
        let mut got = vec![0u8; LEN];
        tokio::time::timeout(Duration::from_secs(60), s.read_exact(&mut got))
            .await
            .expect("four MiB over a lean window")
            .unwrap();
        assert!(got == data, "the bytes arrived changed");
        s.write_all(&vec![7u8; 1024]).await.unwrap();
        assert_eq!(writer.await.unwrap(), vec![7u8; 1024]);
    });
}

/// What an idle torrent in the catalogue holds: no peers, no session, only the
/// state the manager keeps for it. Printed by size class so a heavy field is
/// visible; the bound is on the total.
#[test]
fn an_idle_torrent_in_the_catalogue_costs() {
    use typhon_engine::torrent::meta::FileEntry;
    use typhon_engine::torrent::TorrentManager;
    let _one = exclusive();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let disk = Arc::new(DiskManager::new(16));
        let mgr = TorrentManager::new("/tmp/data".into(), "/tmp/resume".into(), disk);
        let build = |i: u32, paused: bool| {
            let picker = paused;
            let mut m = TorrentMeta::default();
            let mut h = [0u8; 20];
            h[..4].copy_from_slice(&i.to_be_bytes());
            h[4] = paused as u8;
            m.info_hash = h;
            m.name = format!("Some.Release.Name.{:06}.1080p.WEB-DL.x264-GROUP", i);
            m.num_pieces = 1500;
            m.piece_length = 1 << 20;
            m.total_size = 1500 << 20;
            m.multi_file = true;
            m.files = (0..4)
                .map(|f| FileEntry {
                    path: PathBuf::from(format!("{}/file.{}.mkv", m.name, f)),
                    offset: (f as u64 * 400) << 20,
                    length: 400 << 20,
                })
                .collect();
            let t = Arc::new(TorrentState::new_with_times(
                m,
                PathBuf::from("/data/hoard"),
                false,
                None,
                None,
                picker,
            ));
            if paused {
                t.is_paused.store(true, Ordering::Relaxed);
                t.status
                    .store(TorrentStatus::Stopped as u8, Ordering::Relaxed);
            } else {
                t.status
                    .store(TorrentStatus::Seeding as u8, Ordering::Relaxed);
            }
            t
        };
        for (label, paused) in [
            ("seeding, complete", false),
            ("paused, incomplete (picker)", true),
        ] {
            const N: u32 = 5_000;
            // Built first so only what the manager adds is counted.
            let built: Vec<_> = (0..N).map(|i| build(i, paused)).collect();
            let (b0, n0) = snapshot();
            for t in built {
                mgr.insert_prebuilt(t);
            }
            let (b1, n1) = snapshot();
            let mut total = 0isize;
            for c in 0..40 {
                let db = b1[c] - b0[c];
                total += db;
                if (n1[c] - n0[c]).abs() >= (N as isize) / 2 {
                    println!(
                        "{label}: class 2^{:<2}: {:>5.2} blocks/torrent, {:>8.1} B/torrent",
                        c - 1,
                        (n1[c] - n0[c]) as f64 / N as f64,
                        db as f64 / N as f64
                    );
                }
            }
            println!(
                "{label}: the manager adds {:.0} B per torrent",
                total as f64 / N as f64
            );
        }
        // What the state itself weighs, counted around its construction.
        let (b0, _) = snapshot();
        let keep: Vec<_> = (0..2_000).map(|i| build(100_000 + i, false)).collect();
        let (b1, _) = snapshot();
        let (_, n1) = snapshot();
        let _ = n1;
        let sum: isize = (0..40).map(|c| b1[c] - b0[c]).sum();
        for c in 0..40 {
            if b1[c] - b0[c] != 0 {
                println!(
                    "  state class 2^{:<2}: {:>8.1} B/torrent",
                    c - 1,
                    (b1[c] - b0[c]) as f64 / 2000.0
                );
            }
        }
        println!(
            "a seeding torrent's own state: {:.0} B (size_of TorrentState = {})",
            sum as f64 / 2000.0,
            std::mem::size_of::<TorrentState>()
        );
        // Measured 1.7 KB for 4 files and a 56-character name; the picker
        // (5 B per piece) is what an incomplete torrent adds on top.
        assert!(
            sum / 2000 <= 2_500,
            "a complete torrent's state holds {} B",
            sum / 2000
        );
        drop(keep);
    });
}

/// An incomplete torrent keeps a picker; at rest, with no peer connected, it
/// should cost one bit a piece for what we hold and nothing for the counts of
/// what peers hold. It was 3 B a piece.
#[test]
fn a_picker_holds_one_bit_a_piece_for_what_we_have() {
    use typhon_engine::torrent::piece_picker::PiecePicker;
    let _one = exclusive();
    const PIECES: u32 = 80_000;
    let (b0, _) = snapshot();
    let p = PiecePicker::new(PIECES);
    let (b1, _) = snapshot();
    let held: isize = (0..40).map(|c| b1[c] - b0[c]).sum();
    println!(
        "{} B for {} pieces = {:.2} B a piece",
        held,
        PIECES,
        held as f64 / PIECES as f64
    );
    assert!(
        held <= PIECES as isize / 8 + 1_024,
        "a picker holds {} B for {} pieces",
        held,
        PIECES
    );
    drop(p);
}

/// The counts come with the first peer and go with the last.
#[test]
fn a_picker_holds_the_peer_counts_only_while_a_peer_is_there() {
    use typhon_engine::torrent::piece_picker::PiecePicker;
    let _one = exclusive();
    const PIECES: u32 = 80_000;
    let mut p = PiecePicker::new(PIECES);
    let bf = vec![0xFFu8; (PIECES as usize).div_ceil(8)];
    let held = |p: &PiecePicker| {
        let _ = p;
        let (b, _) = snapshot();
        b.iter().sum::<isize>()
    };
    let idle = held(&p);
    p.add_bitfield(&bf);
    let with_peer = held(&p);
    p.remove_bitfield(&bf);
    let after = held(&p);
    println!("idle {idle}, with a peer {with_peer}, after it left {after}");
    assert!(
        with_peer - idle >= PIECES as isize * 2 - 1_024,
        "the counts exist while a peer is there"
    );
    // The totals are the process's, so other threads add noise; the counts
    // are 2 B a piece (160 KB here) and a leak of them is far above this.
    assert!(
        after - idle <= PIECES as isize / 2,
        "and are released when it leaves ({} B still held)",
        after - idle
    );
}
