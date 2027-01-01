//! Transparent RC4 encryption wrapper over a peer transport.
//! Implements AsyncRead + AsyncWrite so it works with tokio Framed codec.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Mutex;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::{Instant, Sleep};

use super::rc4::Rc4;
use crate::peer::transport::PeerTransport;

/// The largest allocation an empty `pending_write` keeps after a flush: enough
/// for the small messages of an idle connection, not for a block.
const PENDING_WRITE_KEEP: usize = 1024;

/// A peer transport (TCP or uTP) wrapped with optional RC4 encryption/decryption.
///
/// Write-side note: RC4 is a stream cipher — both peers' keystreams must
/// advance by exactly the same byte count or every subsequent decryption
/// produces garbage. The naïve "encrypt buf then poll_write" pattern
/// races with congestion: when the inner socket returns `Ok(n < buf.len())`
/// or `Pending`, the cipher has already advanced for the full buf but only
/// `n` (or zero) bytes hit the wire. The next poll_write call advances
/// the cipher again — silently desyncing both sides. We saw this manifest
/// as "frame too large: 1.2 GB" decoder errors after ~3-8 MB on
/// typhon-vs-typhon loopback transfers (rqbit and other peers fall back
/// to plaintext, so the bug only triggers when both sides actually
/// negotiate MSE).
///
/// Fix: encrypt incoming buf into an internal `pending_write` buffer and
/// drain it through inner.poll_write across calls. We always tell the
/// caller their full buf was accepted (it's queued internally, encrypted
/// once), and `poll_flush` blocks until the queue empties.
pub struct CryptoStream {
    inner: PeerTransport,
    encrypt: Option<Mutex<Rc4>>,
    decrypt: Option<Mutex<Rc4>>,
    pending_write: Vec<u8>,
    stall: WriteStall,
    #[cfg(test)]
    pub(crate) calls: std::sync::Arc<Calls>,
}

/// Reads that returned and writes made, for the tests that count them.
#[cfg(test)]
pub(crate) type Calls = (
    std::sync::atomic::AtomicUsize,
    std::sync::atomic::AtomicUsize,
);

/// Notices a peer that has stopped taking what we write. Counted from the last
/// byte the transport took, never over a whole message, so a slow peer that
/// keeps reading is not affected however long a message takes it.
#[derive(Default)]
struct WriteStall {
    /// How long a write may wait without progress. `None`: for ever.
    limit: Option<Duration>,
    /// Since when the transport has taken nothing; `None` while it does.
    since: Option<Instant>,
    /// Kept across waits and only moved when it fires, so that a transfer
    /// that waits at every block does not touch the timer wheel each time.
    timer: Option<Pin<Box<Sleep>>>,
    /// The limit was reached. Final: the stream reads and writes no more.
    expired: bool,
}

impl WriteStall {
    fn error() -> io::Error {
        io::Error::new(io::ErrorKind::TimedOut, "the peer stopped reading")
    }

    fn check(&self) -> io::Result<()> {
        if self.expired {
            return Err(Self::error());
        }
        Ok(())
    }

    /// Pass on what the transport answered to a write or a flush, as an error
    /// once it has been `Pending` for `limit` on end.
    fn watch<T>(
        &mut self,
        cx: &mut Context<'_>,
        answer: Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        if answer.is_ready() {
            self.since = None;
            return answer;
        }
        let Some(limit) = self.limit else {
            return answer;
        };
        let now = Instant::now();
        let end = *self.since.get_or_insert(now) + limit;
        let timer = self
            .timer
            .get_or_insert_with(|| Box::pin(tokio::time::sleep_until(end)));
        while timer.as_mut().poll(cx).is_ready() {
            // Read again: `now` may be from just before the end.
            if Instant::now() >= end {
                self.expired = true;
                return Poll::Ready(Err(Self::error()));
            }
            timer.as_mut().reset(end);
        }
        Poll::Pending
    }
}

impl CryptoStream {
    /// Wrap a transport with RC4 encryption. Pass None for plaintext.
    pub fn new(stream: PeerTransport, encrypt: Option<Rc4>, decrypt: Option<Rc4>) -> Self {
        Self {
            inner: stream,
            encrypt: encrypt.map(Mutex::new),
            decrypt: decrypt.map(Mutex::new),
            pending_write: Vec::new(),
            stall: WriteStall::default(),
            #[cfg(test)]
            calls: Default::default(),
        }
    }

    /// Plaintext wrapper (no encryption).
    pub fn plain(stream: PeerTransport) -> Self {
        Self {
            inner: stream,
            encrypt: None,
            decrypt: None,
            pending_write: Vec::new(),
            stall: WriteStall::default(),
            #[cfg(test)]
            calls: Default::default(),
        }
    }

    /// Fail the stream once the peer has taken no byte of a write for `limit`:
    /// that write, and every read and write after it, returns `TimedOut`.
    pub fn set_write_stall(&mut self, limit: Duration) {
        self.stall.limit = Some(limit);
    }

    /// I2P has no Internet listening port to publish in BEP 10.
    pub(crate) fn advertised_port(&self, configured: u16) -> u16 {
        if matches!(self.inner, PeerTransport::I2p(_)) {
            6881
        } else {
            configured
        }
    }

    /// Raw TCP socket ref for the zero-copy `sendfile` serve fast-path.
    /// `Some` ONLY when plaintext (no RC4 to apply), no half-encrypted bytes
    /// queued, and the transport is TCP (uTP has no fd sendfile can target).
    /// Caller MUST flush the `Framed` sink first so codec bytes precede the
    /// spliced block on the wire.
    pub fn plain_tcp(&self) -> Option<&tokio::net::TcpStream> {
        if self.encrypt.is_some() || !self.pending_write.is_empty() {
            return None;
        }
        match &self.inner {
            PeerTransport::Tcp(s) => Some(s),
            _ => None,
        }
    }
}

impl AsyncRead for CryptoStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        this.stall.check()?;
        let before = buf.filled().len();
        let result = Pin::new(&mut this.inner).poll_read(cx, buf);
        #[cfg(test)]
        if result.is_ready() {
            this.calls
                .0
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }

        if let Poll::Ready(Ok(())) = &result {
            let after = buf.filled().len();
            if after > before {
                if let Some(ref dec) = this.decrypt {
                    let mut dec = dec.lock().unwrap();
                    dec.process(&mut buf.filled_mut()[before..after]);
                }
            }
        }
        result
    }
}

impl AsyncWrite for CryptoStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        this.stall.check()?;
        #[cfg(test)]
        this.calls
            .1
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        // Plaintext path: forward as-is — keystream desync isn't possible
        // when there's no keystream.
        if this.encrypt.is_none() {
            let wrote = Pin::new(&mut this.inner).poll_write(cx, buf);
            return this.stall.watch(cx, wrote);
        }

        // Encrypted path: append the just-encrypted bytes to our internal
        // queue (never re-encrypt the same bytes twice — that's exactly
        // the desync bug). Then drain the queue through the inner socket.
        {
            let mut enc = this.encrypt.as_ref().unwrap().lock().unwrap();
            let at = this.pending_write.len();
            this.pending_write.extend_from_slice(buf);
            enc.process(&mut this.pending_write[at..]);
        }

        // Try to push the queue out. Partial inner writes are fine — what's
        // not consumed stays in pending_write for the next poll, no
        // re-encryption.
        let wrote = Pin::new(&mut this.inner).poll_write(cx, &this.pending_write);
        match this.stall.watch(cx, wrote) {
            Poll::Ready(Ok(n)) => {
                this.pending_write.drain(..n);
                // Tell the caller we accepted the entire input. Their buf
                // is durably queued (encrypted). poll_flush will guarantee
                // delivery before reporting flushed.
                Poll::Ready(Ok(buf.len()))
            }
            Poll::Ready(Err(e)) => Poll::Ready(Err(e)),
            Poll::Pending => {
                // Same story — the bytes are queued, even if the inner
                // socket isn't ready right now.
                Poll::Ready(Ok(buf.len()))
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        this.stall.check()?;
        // Drain the pending_write queue before flushing the inner socket.
        // Until it is empty or the transport itself says `Pending`: only that
        // answer arms a wake-up. A write that took part of the queue arms
        // none, and returning `Pending` on it left the task asleep.
        while !this.pending_write.is_empty() {
            let wrote = Pin::new(&mut this.inner).poll_write(cx, &this.pending_write);
            match this.stall.watch(cx, wrote) {
                Poll::Ready(Ok(0)) => {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "crypto stream pending_write: inner returned 0",
                    )));
                }
                Poll::Ready(Ok(n)) => {
                    this.pending_write.drain(..n);
                }
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Pending => return Poll::Pending,
            }
        }
        // Empty, and draining a `Vec` keeps its allocation: a queue that took
        // a block would hold its 16 KiB for as long as the connection idled.
        if this.pending_write.capacity() > PENDING_WRITE_KEEP {
            this.pending_write = Vec::new();
        }
        let flushed = Pin::new(&mut this.inner).poll_flush(cx);
        this.stall.watch(cx, flushed)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::peer::message::Message;
    use crate::wire::codec::BtCodec;
    use futures::SinkExt;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpSocket, TcpStream};

    /// A loopback TCP pair with small buffers, the sending side first.
    async fn narrow_pair() -> (TcpStream, TcpStream) {
        let l = TcpSocket::new_v4().unwrap();
        l.set_send_buffer_size(4096).unwrap();
        l.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let l = l.listen(1).unwrap();
        let c = TcpSocket::new_v4().unwrap();
        c.set_recv_buffer_size(4096).unwrap();
        let (c, s) = tokio::join!(c.connect(l.local_addr().unwrap()), l.accept());
        (s.unwrap().0, c.unwrap())
    }

    fn encrypted(t: PeerTransport) -> CryptoStream {
        CryptoStream::new(t, Some(Rc4::new(b"to")), Some(Rc4::new(b"from")))
    }

    /// Read `want` bytes a little at a time, writing nothing back. Returns the
    /// stream, so that it is not closed under a writer waiting for its last ack.
    async fn sip<R: tokio::io::AsyncRead + Unpin>(mut from: R, want: usize) -> R {
        let (mut got, mut buf) = (0, [0u8; 2048]);
        while got < want {
            tokio::time::sleep(Duration::from_millis(1)).await;
            let n = from.read(&mut buf).await.unwrap();
            assert!(n > 0, "closed after {got} of {want} bytes");
            got += n;
        }
        from
    }

    /// An encrypted block goes out whole to a peer that reads slowly and says
    /// nothing, although the socket takes it in several writes.
    #[tokio::test]
    async fn an_encrypted_block_reaches_a_slow_silent_tcp_reader() {
        let (s, c) = narrow_pair().await;
        let mut framed =
            tokio_util::codec::Framed::new(encrypted(PeerTransport::Tcp(s)), BtCodec::new());
        let reader = tokio::spawn(sip(c, 4 * (16384 + 13)));
        let sent = tokio::time::timeout(Duration::from_secs(60), async {
            for index in 0..4 {
                let data = vec![7u8; 16384].into();
                let piece = Message::Piece {
                    index,
                    begin: 0,
                    data,
                };
                framed.send(piece).await.unwrap();
            }
            let _open = reader.await.unwrap();
        });
        assert!(sent.await.is_ok(), "the write was never woken again");
    }

    /// The limit counts the time without progress, not the length of a write:
    /// a peer that takes something just before each end is never cut.
    #[tokio::test(start_paused = true)]
    async fn only_a_reader_that_stops_ends_a_long_write() {
        use std::future::poll_fn;
        const LIMIT: Duration = Duration::from_secs(120);
        let mut stall = WriteStall {
            limit: Some(LIMIT),
            ..Default::default()
        };
        for _ in 0..5 {
            let wait = poll_fn(|cx| stall.watch(cx, Poll::<io::Result<()>>::Pending));
            let waited = tokio::time::timeout(LIMIT - Duration::from_secs(1), wait).await;
            assert!(waited.is_err(), "cut although the peer still reads");
            poll_fn(|cx| stall.watch(cx, Poll::Ready(Ok(()))))
                .await
                .unwrap();
        }
        let start = Instant::now();
        let end = poll_fn(|cx| stall.watch(cx, Poll::<io::Result<()>>::Pending)).await;
        assert_eq!(end.unwrap_err().kind(), io::ErrorKind::TimedOut);
        let took = start.elapsed();
        assert!(
            took >= LIMIT && took < LIMIT + Duration::from_secs(1),
            "{took:?}"
        );
        assert!(stall.check().is_err(), "final");
    }

    /// Encrypted or not, a stream whose peer reads nothing fails, and then
    /// neither writes nor reads any more.
    #[tokio::test(start_paused = true)]
    async fn a_stream_whose_peer_never_reads_fails_for_good() {
        for encrypt in [false, true] {
            let (s, _open) = narrow_pair().await;
            let mut w = if encrypt {
                encrypted(PeerTransport::Tcp(s))
            } else {
                CryptoStream::plain(PeerTransport::Tcp(s))
            };
            w.set_write_stall(Duration::from_secs(120));
            let more = vec![7u8; 16 * 1024];
            let writes = async {
                loop {
                    if let Err(e) = w.write_all(&more).await {
                        break e;
                    }
                    if let Err(e) = w.flush().await {
                        break e;
                    }
                }
            };
            let end = tokio::time::timeout(Duration::from_secs(3600), writes)
                .await
                .expect("still waiting for the peer after an hour");
            assert_eq!(end.kind(), io::ErrorKind::TimedOut);
            assert!(w.write_all(&more).await.is_err());
            let read = w.read(&mut [0u8; 16]).await;
            assert_eq!(read.unwrap_err().kind(), io::ErrorKind::TimedOut);
        }
    }

    /// The same over uTP, for a write larger than its send buffer.
    #[tokio::test]
    async fn an_encrypted_write_reaches_a_slow_silent_utp_reader() {
        let new = || librqbit_utp::UtpSocketUdp::new_udp("127.0.0.1:0".parse().unwrap());
        let (a, b) = (new().await.unwrap(), new().await.unwrap());
        let (c, s) = tokio::join!(a.connect(b.bind_addr()), b.accept());
        // The dialer speaks first, as in the protocol: until then the other
        // side has not seen the connection through.
        let (mut c, mut s) = (c.unwrap(), s.unwrap());
        c.write_all(&[0]).await.unwrap();
        s.read_exact(&mut [0]).await.unwrap();
        let mut w = encrypted(PeerTransport::Utp(s));
        const LEN: usize = 512 * 1024;
        let reader = tokio::spawn(sip(c, LEN));
        let sent = tokio::time::timeout(Duration::from_secs(60), async {
            w.write_all(&vec![7u8; LEN]).await.unwrap();
            w.flush().await.unwrap();
            let _open = reader.await.unwrap();
        });
        assert!(sent.await.is_ok(), "the write was never woken again");
    }
}
