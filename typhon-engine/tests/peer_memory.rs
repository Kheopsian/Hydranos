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
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut m = TorrentMeta::default();
        m.info_hash = [0x5A; 20];
        m.name = "t".into();
        m.num_pieces = 300;
        m.piece_length = 262144;
        m.total_size = 300 * 262144;
        let t = Arc::new(TorrentState::new(m, PathBuf::from("/tmp"), true));
        t.status
            .store(TorrentStatus::Seeding as u8, Ordering::Relaxed);
        let disk = Arc::new(DiskManager::new(16));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();

        const N: usize = 200;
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
                    data: bytes::Bytes::from(vec![0x0Fu8; 38]),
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
        assert_eq!(t.peers_connected.load(Ordering::Relaxed), N as usize);
        // Measured 7.5 KiB when this was written: two 1 KiB buffers, the
        // session's own state, and the client ends' read buffers. Before the
        // buffers started small it was 8 KiB more. Raise it on purpose.
        assert!(
            total / (N as isize) <= 10_000,
            "an idle connection holds {} bytes",
            total / N as isize
        );
    });
}

/// The size of the futures a connection's task holds for its whole life: a
/// spawned future is allocated whole, at its largest state.
#[test]
fn the_futures_a_connection_holds() {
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
