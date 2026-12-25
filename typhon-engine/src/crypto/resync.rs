//! Finding where the padding ends in an MSE handshake.
//!
//! Each side follows its public key with 0-512 random bytes and never says how
//! many: the reader looks for a mark it can work out (`HASH('req1', S)`, or
//! the encrypted VC). Read a byte at a time, that was one system call per byte
//! of padding, 256 of them for an average connection.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf};

/// Read `stream` until `mark`, which must end within its first `max` bytes,
/// and return what was read past it; `None` if it is not there.
///
/// `after` is how many bytes of the handshake always follow the mark. No read
/// asks for more than what must still come, so at most `after` bytes are read
/// past the mark: the rest of the handshake uses them up, and the peer's first
/// messages stay in the stream.
pub(crate) async fn read_past<S: AsyncRead + Unpin>(
    stream: &mut S,
    mark: &[u8],
    max: usize,
    after: usize,
) -> io::Result<Option<Vec<u8>>> {
    let mut buf: Vec<u8> = Vec::with_capacity(max + after);
    let mut chunk = [0u8; 128];
    loop {
        // What `buf` ends with may be the start of the mark.
        let begun = (0..mark.len())
            .rev()
            .find(|&n| buf.ends_with(&mark[..n]))
            .unwrap_or(0);
        let due = (mark.len() - begun + after).min(chunk.len());
        let n = stream.read(&mut chunk[..due]).await?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        // A mark may straddle the last read and this one.
        let from = (buf.len() + 1).saturating_sub(mark.len());
        buf.extend_from_slice(&chunk[..n]);
        if let Some(at) = buf[from..].windows(mark.len()).position(|w| w == mark) {
            let end = from + at + mark.len();
            return Ok((end <= max).then(|| buf.split_off(end)));
        }
        if buf.len() >= max {
            return Ok(None);
        }
    }
}

/// A stream with bytes already taken from it put back in front.
pub(super) struct PutBack<'a, S> {
    front: Vec<u8>,
    taken: usize,
    inner: &'a mut S,
}

impl<'a, S> PutBack<'a, S> {
    pub(super) fn new(front: Vec<u8>, inner: &'a mut S) -> Self {
        Self {
            front,
            taken: 0,
            inner,
        }
    }

    /// Whether everything put back was read again. Until then the stream
    /// underneath must not be read directly.
    pub(super) fn is_drained(&self) -> bool {
        self.taken == self.front.len()
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for PutBack<'_, S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if !this.is_drained() {
            let left = &this.front[this.taken..];
            let n = left.len().min(out.remaining());
            out.put_slice(&left[..n]);
            this.taken += n;
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut *this.inner).poll_read(cx, out)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for PutBack<'_, S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut *self.get_mut().inner).poll_write(cx, data)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.get_mut().inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{rngs::StdRng, Rng, SeedableRng};
    use std::time::Duration;
    use tokio::io::AsyncWriteExt;

    /// A peer that sends `data`, at most `step` bytes per read, then says
    /// nothing more: a read past the end waits for ever, as a socket would.
    struct Peer {
        data: Vec<u8>,
        at: usize,
        step: usize,
        reads: usize,
    }

    impl Peer {
        fn new(data: Vec<u8>, step: usize) -> Self {
            Self {
                data,
                at: 0,
                step,
                reads: 0,
            }
        }
    }

    impl AsyncRead for Peer {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            out: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            if self.at == self.data.len() {
                return Poll::Pending;
            }
            self.reads += 1;
            let n = (self.data.len() - self.at)
                .min(self.step)
                .min(out.remaining());
            out.put_slice(&self.data[self.at..self.at + n]);
            self.at += n;
            Poll::Ready(Ok(()))
        }
    }

    async fn find(peer: &mut Peer, mark: &[u8], max: usize, after: usize) -> Option<Vec<u8>> {
        tokio::time::timeout(Duration::from_secs(5), read_past(peer, mark, max, after))
            .await
            .expect("waited for bytes the peer never owed")
            .expect("no i/o error")
    }

    /// Every padding length, whatever the size of the reads: the mark is
    /// found, nothing behind it is lost, and no read asks for a byte past the
    /// `after` ones, which belongs to what follows the handshake.
    #[tokio::test(start_paused = true)]
    async fn every_padding_length_is_found_and_no_more_than_owed_is_read() {
        let mut rng = StdRng::seed_from_u64(1);
        for (mark_len, after) in [(20usize, 36usize), (8, 74), (8, 0), (20, 1)] {
            for pad in 0..=512usize {
                let mut wire = vec![0u8; pad + mark_len + after + 50];
                rng.fill(&mut wire[..]);
                let mark = wire[pad..pad + mark_len].to_vec();
                for step in [1, 7, 1500] {
                    let mut peer = Peer::new(wire.clone(), step);
                    let mut got = find(&mut peer, &mark, 512 + mark_len, after)
                        .await
                        .unwrap_or_else(|| panic!("pad {pad}, step {step}: mark not found"));
                    assert!(got.len() <= after, "read into the next message");
                    got.extend_from_slice(&peer.data[peer.at..]);
                    assert_eq!(got, wire[pad + mark_len..], "pad {pad}, step {step}");
                }
            }
        }
    }

    /// Padding made of beginnings of the mark, where a search that forgets
    /// what it has already matched, or counts too much of it, goes wrong.
    #[tokio::test(start_paused = true)]
    async fn padding_that_imitates_the_mark_does_not_hide_it() {
        let mut rng = StdRng::seed_from_u64(2);
        for _ in 0..4000 {
            // Two letters: the mark overlaps itself and the padding constantly.
            let mark: Vec<u8> = (0..8).map(|_| rng.gen_range(0..2)).collect();
            let mut wire = Vec::new();
            for _ in 0..rng.gen_range(0..12) {
                wire.extend_from_slice(&mark[..rng.gen_range(0..8)]);
            }
            wire.extend_from_slice(&mark);
            wire.extend((0..60).map(|_| rng.gen_range(0..2u8)));
            let first = wire.windows(8).position(|w| w == mark).unwrap() + 8;
            let mut peer = Peer::new(wire.clone(), rng.gen_range(1..40));
            let mut got = find(&mut peer, &mark, 200, 10).await.expect("found");
            assert!(got.len() <= 10, "read into the next message");
            got.extend_from_slice(&peer.data[peer.at..]);
            assert_eq!(got, wire[first..]);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_mark_counts_up_to_max_and_not_one_byte_further() {
        for (pad, found) in [(511, true), (512, true), (513, false), (900, false)] {
            let mut wire = vec![0u8; pad];
            wire.extend_from_slice(&[7u8; 8]);
            wire.extend_from_slice(&[1u8; 74]);
            for step in [1, 13, 1500] {
                let mut peer = Peer::new(wire.clone(), step);
                let got = find(&mut peer, &[7u8; 8], 520, 74).await;
                assert_eq!(got.is_some(), found, "pad {pad}, step {step}");
            }
        }
    }

    #[tokio::test]
    async fn a_peer_that_hangs_up_in_the_padding_is_an_error() {
        let mut gone: &[u8] = &[0u8; 100];
        let err = read_past(&mut gone, &[7u8; 20], 600, 36).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }

    /// The point of the module: a byte at a time, 256 bytes of padding took
    /// 276 reads.
    #[tokio::test(start_paused = true)]
    async fn an_average_padding_takes_a_handful_of_reads() {
        let mut wire = vec![0u8; 256];
        wire.extend_from_slice(&[7u8; 20]);
        wire.extend_from_slice(&[1u8; 36]);
        let mut peer = Peer::new(wire, 1500);
        find(&mut peer, &[7u8; 20], 600, 36).await.expect("found");
        assert!(peer.reads <= 8, "{} reads", peer.reads);
    }

    #[tokio::test]
    async fn what_is_put_back_is_read_first_and_once() {
        let mut inner: &[u8] = b"world";
        let mut s = PutBack::new(b"hello ".to_vec(), &mut inner);
        let mut head = [0u8; 2];
        s.read_exact(&mut head).await.unwrap();
        assert!(!s.is_drained());
        let mut rest = String::new();
        s.read_to_string(&mut rest).await.unwrap();
        assert!(s.is_drained());
        assert_eq!((&head[..], rest.as_str()), (&b"he"[..], "llo world"));
    }
    #[tokio::test]
    async fn writes_go_through_to_the_stream_underneath() {
        let (ours, mut theirs) = tokio::io::duplex(64);
        let mut ours = tokio::io::BufWriter::new(ours);
        let mut s = PutBack::new(b"unread".to_vec(), &mut ours);
        s.write_all(b"hello").await.unwrap();
        s.flush().await.unwrap();
        let mut got = [0; 5];
        theirs.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"hello");
        s.shutdown().await.unwrap();
        assert_eq!(theirs.read(&mut got).await.unwrap(), 0, "closed");
    }
}
