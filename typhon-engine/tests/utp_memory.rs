//! What a uTP connection holds in heap, measured with a counting allocator,
//! with the library's buffers and with the lean ones.
//!
//! `cargo test --test utp_memory -- --nocapture`
//!
//! Its own test binary: the counting allocator is global to it.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::Duration;

/// The counter is the process's: one test measures at a time.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn exclusive() -> std::sync::MutexGuard<'static, ()> {
    ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner())
}

struct Counting;
static BYTES: AtomicIsize = AtomicIsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        BYTES.fetch_add(l.size() as isize, Ordering::Relaxed);
        System.alloc(l)
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        BYTES.fetch_sub(l.size() as isize, Ordering::Relaxed);
        System.dealloc(p, l)
    }
}

#[global_allocator]
static A: Counting = Counting;

/// Bytes allocated now.
fn held() -> isize {
    BYTES.load(Ordering::Relaxed)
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
        let b0 = held();
        const N: usize = 100;
        for _ in 0..N {
            let (c, s) = tokio::join!(a.connect(b.bind_addr()), b.accept());
            keep.push((c.unwrap(), s.unwrap()));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        let b1 = held();
        drop(keep);
        (b1 - b0) / N as isize
    })
}

#[test]
fn a_utp_connection_costs() {
    let _one = exclusive();
    let library = utp_cost(None, None) / 2;
    let lean = utp_cost(Some(256 * 1024), Some(8 * 1024)) / 2;
    println!("uTP connection, per end: library {library} B, lean {lean} B");
    // Measured when this was written: about 94 KiB and 34 KiB.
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
