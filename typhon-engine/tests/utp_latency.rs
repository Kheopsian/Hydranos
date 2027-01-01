//! What the lean uTP buffers cost a download over a path with real latency.
//!
//! A relay on loopback holds every datagram for a fixed time in each direction,
//! so the round trip is the sum. The lean receive window (256 KiB against the
//! library's 1 MiB) caps one connection at about `window / round trip`; this
//! measures it, so the figure in the changelog is a reading and not arithmetic.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UdpSocket;
use typhon_engine::peer::{UtpHandle, UtpMemory};

/// Where a direction of the relay sends: known at once towards the server,
/// and from its first datagram towards the client.
type Target = Arc<Mutex<Option<SocketAddr>>>;

/// Carry what `from` receives to `target` through `to`, each datagram held for
/// `one_way` and all of them in the order they came. One queue, not a task per
/// datagram: those overtake each other, uTP takes the disorder for loss, and
/// the transfer crawls far below either window. `learn` is told the sender.
fn carry(
    from: Arc<UdpSocket>,
    to: Arc<UdpSocket>,
    target: Target,
    learn: Option<Target>,
    one_way: Duration,
) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(tokio::time::Instant, Vec<u8>)>();
    tokio::spawn(async move {
        let mut buf = vec![0u8; 65_536];
        // An error is an earlier datagram's: Windows reports a closed port here.
        loop {
            let Ok((n, sender)) = from.recv_from(&mut buf).await else {
                continue;
            };
            if let Some(l) = &learn {
                *l.lock().unwrap() = Some(sender);
            }
            let due = tokio::time::Instant::now() + one_way;
            if tx.send((due, buf[..n].to_vec())).is_err() {
                return;
            }
        }
    });
    tokio::spawn(async move {
        while let Some((due, pkt)) = rx.recv().await {
            tokio::time::sleep_until(due).await;
            let at = *target.lock().unwrap();
            if let Some(at) = at {
                let _ = to.send_to(&pkt, at).await;
            }
        }
    });
}

/// Relay datagrams between a client and `server`, each held for `one_way`.
/// Returns the address the client dials.
async fn delaying_relay(server: SocketAddr, one_way: Duration) -> SocketAddr {
    let front = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let back = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let at = front.local_addr().unwrap();
    let client: Target = Default::default();
    let server: Target = Arc::new(Mutex::new(Some(server)));
    carry(
        front.clone(),
        back.clone(),
        server,
        Some(client.clone()),
        one_way,
    );
    carry(back, front, client, None, one_way);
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

/// The lean window makes one download slower over a path with latency, and by
/// no more than it is smaller. It is a quarter of the library's, so a quarter
/// of the rate is the worst it may cost; under that, something other than the
/// window is in the way. Measured when this was written, 32 MiB in a release
/// build: 2.4 to 2.7 MB/s against 4.5 at 40 ms, 1.4 to 1.5 against 2.6 to 3.9
/// at 100 ms.
#[test]
fn a_lean_receive_window_costs_a_download_no_more_than_its_share() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let rtt = Duration::from_millis(40);
        // Long enough to leave the slow start, where no window is reached.
        const LEN: usize = 16 * 1024 * 1024;
        let library = rate(UtpMemory::LIBRARY, rtt, LEN).await;
        let lean = rate(UtpMemory::LEAN, rtt, LEN).await;
        println!("16 MiB at 40 ms: lean {lean:.3} MB/s, library {library:.3} MB/s");
        // A quarter, less a margin for a busy machine.
        assert!(
            lean >= library * 0.2,
            "a lean window carries {lean:.3} MB/s where the library's carries {library:.3}"
        );
    });
}
