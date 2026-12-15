//! What the lean uTP buffers cost a download over a path with real latency.
//!
//! A relay on loopback holds every datagram for a fixed time in each direction,
//! so the round trip is the sum. The lean receive window (256 KiB against the
//! library's 1 MiB) caps one connection at about `window / round trip`; this
//! measures it, so the figure in the changelog is a reading and not arithmetic.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UdpSocket;
use typhon_engine::peer::{UtpHandle, UtpMemory};

/// Relay datagrams between a client and `server`, each held for `one_way`.
/// Returns the address the client dials.
async fn delaying_relay(server: SocketAddr, one_way: Duration) -> SocketAddr {
    let front = std::sync::Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let back = std::sync::Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let at = front.local_addr().unwrap();
    let client: std::sync::Arc<std::sync::Mutex<Option<SocketAddr>>> = Default::default();
    {
        let (front, back, client) = (front.clone(), back.clone(), client.clone());
        tokio::spawn(async move {
            let mut buf = vec![0u8; 65_536];
            while let Ok((n, from)) = front.recv_from(&mut buf).await {
                *client.lock().unwrap() = Some(from);
                let pkt = buf[..n].to_vec();
                let back = back.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(one_way).await;
                    let _ = back.send_to(&pkt, server).await;
                });
            }
        });
    }
    tokio::spawn(async move {
        let mut buf = vec![0u8; 65_536];
        while let Ok((n, _)) = back.recv_from(&mut buf).await {
            let Some(to) = *client.lock().unwrap() else {
                continue;
            };
            let pkt = buf[..n].to_vec();
            let front = front.clone();
            tokio::spawn(async move {
                tokio::time::sleep(one_way).await;
                let _ = front.send_to(&pkt, to).await;
            });
        }
    });
    at
}

/// MB/s for `len` bytes sent from the dialling side to the accepting one over a
/// path of `rtt`, the receiver using `memory`.
async fn rate(memory: UtpMemory, rtt: Duration, len: usize) -> f64 {
    let a = UtpHandle::bind_with(0, None, UtpMemory::LIBRARY)
        .await
        .unwrap();
    let b = UtpHandle::bind_with(0, None, memory).await.unwrap();
    let (sa, sb) = (a.get().unwrap(), b.get().unwrap());
    let server = SocketAddr::from(([127, 0, 0, 1], sb.bind_addr().port()));
    let relay = delaying_relay(server, rtt / 2).await;
    let (c, s) = tokio::join!(sa.connect(relay), sb.accept());
    let (mut c, mut s) = (c.unwrap(), s.unwrap());
    let data = vec![0x5Au8; len];
    let writer = tokio::spawn(async move {
        c.write_all(&data).await.unwrap();
        c.shutdown().await.ok();
    });
    let t0 = Instant::now();
    let mut got = vec![0u8; len];
    tokio::time::timeout(Duration::from_secs(120), s.read_exact(&mut got))
        .await
        .expect("the transfer finished")
        .unwrap();
    let secs = t0.elapsed().as_secs_f64();
    writer.await.unwrap();
    len as f64 / secs / 1e6
}

/// Over a path with latency the lean window must carry a download as fast as
/// the library's. Measured when this was written, at 20, 60 and 100 ms: lean
/// 0.14 / 0.057 / 0.048 MB/s against library 0.15 / 0.054 / 0.042. The window
/// is a ceiling (256 KiB per round trip is 2.6 MB/s at 100 ms), and on this path
/// it is never reached: uTP's own congestion control holds a connection far
/// lower, so the smaller window costs nothing. If a change ever makes the
/// window the limit, the lean engine falls behind here first.
#[test]
fn a_lean_receive_window_costs_a_download_nothing_over_a_path_with_latency() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let rtt = Duration::from_millis(40);
        const LEN: usize = 512 * 1024;
        // Library first and last, so a slow patch of the machine hits both.
        let library_a = rate(UtpMemory::LIBRARY, rtt, LEN).await;
        let lean = rate(UtpMemory::LEAN, rtt, LEN).await;
        let library_b = rate(UtpMemory::LIBRARY, rtt, LEN).await;
        let library = library_a.max(library_b);
        println!(
            "512 KiB at 40 ms: lean {lean:.3} MB/s, library {library_a:.3} / {library_b:.3} MB/s"
        );
        assert!(
            lean >= library * 0.6,
            "a lean window carries {lean:.3} MB/s where the library's carries {library:.3}"
        );
    });
}
