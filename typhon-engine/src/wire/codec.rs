use bytes::{Buf, BufMut, BytesMut};
use std::io;
use tokio_util::codec::{Decoder, Encoder, Framed, FramedParts};

use crate::peer::message::Message;

/// BitTorrent wire protocol codec: 4-byte big-endian length prefix + payload.
/// Keepalive = length 0 (no payload).
pub struct BtCodec {
    max_frame_len: usize,
    /// The peer sends blocks fast: read `BULK_READ` at a time. See `set_bulk`.
    bulk: bool,
}

impl BtCodec {
    pub fn new() -> Self {
        // Max piece = 16 KiB data + 13 bytes header, plus some margin
        Self {
            max_frame_len: 1 << 18, // 256 KiB
            bulk: false,
        }
    }

    pub fn is_bulk(&self) -> bool {
        self.bulk
    }

    /// Whether to read in large steps. The buffer that takes is only worth
    /// holding while blocks pour in: whoever turns this off hands the buffer to
    /// `give_back_read_buffer`.
    pub fn set_bulk(&mut self, bulk: bool) {
        self.bulk = bulk;
    }

    /// Room for the next read, once every whole message has been taken out.
    /// With under half a buffer left, the few bytes that remain move to its
    /// front (the blocks cut from it are gone by then): nothing is reallocated.
    fn make_room(&self, src: &mut BytesMut) {
        if self.bulk && src.capacity() - src.len() < BULK_READ / 2 {
            src.reserve(BULK_READ.saturating_sub(src.len()));
        }
    }
}

/// What a peer connection's read and write buffers start at. `Framed::new`
/// gives each 8 KiB up front, 16 KiB a connection, and a seedbox holds tens of
/// thousands of connections that mostly say a handful of 17-byte messages: a
/// buffer grows when a frame needs more (`decode` reserves a step at a time),
/// so starting small costs a busy connection one early growth and an idle one
/// nothing.
pub const PEER_FRAME_CAPACITY: usize = 1024;

/// How much is gathered before it is written, the same as with `Framed::new`.
/// `with_capacity` would lower it with the buffers, and cut the batches of
/// requests a fast peer gets into many small writes.
const PEER_WRITE_BATCH: usize = 8 * 1024;

/// A peer connection's framing: the wire codec over `io`, with small buffers.
pub fn peer_framed<T>(io: T) -> Framed<T, BtCodec>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite,
{
    let mut framed = Framed::with_capacity(io, BtCodec::new(), PEER_FRAME_CAPACITY);
    framed.set_backpressure_boundary(PEER_WRITE_BATCH);
    framed
}

/// `peer_framed`, with bytes already taken from the peer: they are decoded
/// before `io` is read.
pub fn peer_framed_after<T>(io: T, early: &[u8]) -> Framed<T, BtCodec>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite,
{
    if early.is_empty() {
        return peer_framed(io);
    }
    let mut parts = FramedParts::new(io, BtCodec::new());
    parts.read_buf.extend_from_slice(early);
    // Only `from_parts` marks the bytes as ready to decode, and it grows both
    // buffers to 8 KiB: put small ones back.
    let mut framed = Framed::from_parts(parts);
    let mut read = BytesMut::with_capacity(PEER_FRAME_CAPACITY.max(early.len()));
    read.extend_from_slice(early);
    *framed.read_buffer_mut() = read;
    *framed.write_buffer_mut() = BytesMut::with_capacity(PEER_FRAME_CAPACITY);
    framed
}

impl Default for BtCodec {
    fn default() -> Self {
        Self::new()
    }
}

/// A read buffer that once had to hold a large frame keeps that capacity for
/// the life of the connection: `BytesMut::reserve` grows by doubling, and
/// `split_to` below hands the payload out on the same allocation, so the
/// buffer cannot be reclaimed in place while that payload is alive. Production
/// at 192k torrents showed 2042 live read/write buffers averaging ~131 KB --
/// 128 KiB apiece, on connections whose steady state is 17-byte Requests.
///
/// So: when the buffer is *empty* and has ratcheted past the high-water mark,
/// swap in a right-sized one. Empty means there is nothing to copy, and the
/// check is one comparison on a path that already returns early. A connection
/// actively receiving 16 KiB blocks stays above the mark between frames and is
/// left alone; it is the seeding majority, which never needs more than a few
/// hundred bytes, that gets its 128 KiB back.
const READ_BUF_HIGH_WATER: usize = 64 * 1024;
const READ_BUF_TARGET: usize = 32 * 1024;
/// Sized so a full 16 KiB Piece plus its header always fits after a swap: an
/// actively serving connection must never trade a shrink for a regrow.
const WRITE_BUF_HIGH_WATER: usize = 64 * 1024;
/// The most a partial frame reserves at once; see `decode`.
const READ_RESERVE_STEP: usize = 32 * 1024;
const WRITE_BUF_TARGET: usize = 32 * 1024;
/// What one read may bring from a peer that sends blocks fast. At 32 KiB, a
/// read brought two blocks at most, and each cost its own turn of the session.
const BULK_READ: usize = 256 * 1024;

/// Whether `buf` starts with a whole message: the next `decode` returns without
/// waiting for the peer.
pub fn holds_a_message(buf: &[u8]) -> bool {
    buf.first_chunk::<4>()
        .is_some_and(|n| buf.len() - 4 >= u32::from_be_bytes(*n) as usize)
}

/// Swap a buffer grown for bulk reads for a small one, bytes received included.
/// Its `capacity` is only what is left past the last message, so it cannot tell
/// a large allocation from a small one.
pub fn give_back_read_buffer(buf: &mut BytesMut) {
    let mut small = BytesMut::with_capacity(READ_BUF_TARGET.max(buf.len()));
    small.extend_from_slice(buf);
    *buf = small;
}

impl Decoder for BtCodec {
    type Item = Message;
    type Error = io::Error;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Message>, io::Error> {
        if src.is_empty() && src.capacity() > READ_BUF_HIGH_WATER && !self.bulk {
            *src = BytesMut::with_capacity(READ_BUF_TARGET);
        }
        if src.len() < 4 {
            self.make_room(src);
            return Ok(None);
        }
        let len = u32::from_be_bytes([src[0], src[1], src[2], src[3]]) as usize;
        if len == 0 {
            src.advance(4);
            return Ok(Some(Message::KeepAlive));
        }
        if len > self.max_frame_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("frame too large: {}", len),
            ));
        }
        if src.len() < 4 + len {
            // Room for what has to arrive next, never more than a step at a
            // time: the length is the peer's claim, and reserving all of it
            // up front would hold 256 KiB per connection for a frame that a
            // silent peer never sends. A 16 KiB Piece still fits in one step.
            self.make_room(src);
            src.reserve((4 + len - src.len()).min(READ_RESERVE_STEP));
            return Ok(None);
        }
        src.advance(4);
        let mut payload = src.split_to(len);
        let id = payload.get_u8();
        Message::decode(id, &mut payload)
            .map(Some)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }
}

impl Encoder<Message> for BtCodec {
    type Error = io::Error;

    fn encode(&mut self, msg: Message, dst: &mut BytesMut) -> Result<(), io::Error> {
        // Same ratchet as the read side, and on a seeding instance this is the
        // half that matters: the write buffer is the one carrying 16 KiB Piece
        // payloads, and messages fed without an intervening flush accumulate
        // before the framing layer drains them. The high-water mark sits well
        // above one full Piece so an actively serving peer never oscillates --
        // it only fires on a buffer that batched far more than it now needs.
        if dst.is_empty() && dst.capacity() > WRITE_BUF_HIGH_WATER {
            *dst = BytesMut::with_capacity(WRITE_BUF_TARGET);
        }
        // A Piece goes straight into the write buffer: through
        // `encode_payload` its 16 KiB were copied once into a growing Vec,
        // then again from there. Each served block is now copied once.
        if let Message::Piece { index, begin, data } = &msg {
            dst.reserve(4 + 9 + data.len());
            dst.put_u32(9 + data.len() as u32);
            dst.put_u8(crate::peer::message::MSG_PIECE);
            dst.put_u32(*index);
            dst.put_u32(*begin);
            dst.extend_from_slice(data);
            return Ok(());
        }
        let payload = msg.encode_payload();
        dst.reserve(4 + payload.len());
        dst.put_u32(payload.len() as u32);
        dst.extend_from_slice(&payload);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Piece written straight into the buffer is byte for byte what the
    /// general path wrote, and reads back as the same message.
    #[test]
    fn a_piece_encodes_as_it_always_did() {
        let msg = Message::Piece {
            index: 7,
            begin: 16384,
            data: bytes::Bytes::from((0..16384).map(|i| (i % 251) as u8).collect::<Vec<_>>()),
        };
        let payload = msg.encode_payload();
        let mut want = BytesMut::new();
        want.put_u32(payload.len() as u32);
        want.extend_from_slice(&payload);

        let mut codec = BtCodec::new();
        let mut got = BytesMut::new();
        codec.encode(msg, &mut got).unwrap();
        assert_eq!(got, want);
        match codec.decode(&mut got).unwrap() {
            Some(Message::Piece { index, begin, data }) => {
                assert_eq!((index, begin, data.len()), (7, 16384, 16384));
            }
            other => panic!("decoded {other:?}"),
        }
    }

    /// The regression itself: a buffer that ratcheted to 128 KiB and then
    /// drained must not keep that capacity. Remove the swap in `decode` and
    /// this fails -- capacity stays at 131072.
    #[test]
    fn empty_oversized_read_buffer_is_reclaimed() {
        let mut codec = BtCodec::new();
        let mut buf = BytesMut::with_capacity(128 * 1024);
        assert!(buf.capacity() > READ_BUF_HIGH_WATER);
        assert!(buf.is_empty());

        let out = codec.decode(&mut buf).expect("decode must not error");
        assert!(out.is_none(), "an empty buffer yields no message");
        assert!(
            buf.capacity() <= READ_BUF_TARGET,
            "oversized empty buffer kept {} bytes",
            buf.capacity()
        );
    }

    #[test]
    fn a_whole_message_is_told_from_a_partial_one() {
        assert!(!holds_a_message(&[]));
        assert!(!holds_a_message(&[0, 0, 0]));
        assert!(holds_a_message(&[0, 0, 0, 0]), "a keep-alive");
        assert!(!holds_a_message(&[0, 0, 0, 5, 4, 0, 0, 0]));
        assert!(holds_a_message(&[0, 0, 0, 5, 4, 0, 0, 0, 1]));
        assert!(!holds_a_message(&[0xff, 0xff, 0xff, 0xff, 1]));
    }

    /// Bulk reads get their room on one allocation, however many blocks go
    /// through it, and it is handed back with the bytes it still holds.
    #[test]
    fn bulk_reads_reuse_one_buffer_and_give_it_back() {
        let mut codec = BtCodec::new();
        codec.set_bulk(true);
        let mut block = BytesMut::new();
        let data = bytes::Bytes::from(vec![7u8; 16384]);
        BtCodec::new()
            .encode(
                Message::Piece {
                    index: 1,
                    begin: 0,
                    data,
                },
                &mut block,
            )
            .unwrap();
        let stream: Vec<u8> = block.iter().copied().cycle().take(64 << 20).collect();
        let (mut buf, mut at, mut got) = (BytesMut::new(), 0, 0);
        while at < stream.len() {
            while codec.decode(&mut buf).unwrap().is_some() {
                got += 1;
            }
            let room = buf.capacity() - buf.len();
            assert!(room >= BULK_READ / 2, "room for {room} bytes only");
            assert!(buf.capacity() <= BULK_READ + READ_RESERVE_STEP, "it grew");
            let n = room.min(stream.len() - at);
            buf.extend_from_slice(&stream[at..at + n]);
            at += n;
        }
        assert!(got > 4000, "{got} blocks came out");
        while codec.decode(&mut buf).unwrap().is_some() {}
        let left = buf.to_vec();
        give_back_read_buffer(&mut buf);
        assert_eq!(buf, left);
        assert!(buf.capacity() <= READ_BUF_TARGET);
    }

    /// The other half of the contract: buffered bytes are never discarded.
    /// A swap on a non-empty buffer would silently eat a partial frame.
    #[test]
    fn buffered_bytes_are_never_dropped() {
        let mut codec = BtCodec::new();
        let mut buf = BytesMut::with_capacity(128 * 1024);
        buf.extend_from_slice(&[0u8, 0, 0]); // 3 bytes: a partial length prefix
        let out = codec.decode(&mut buf).expect("decode must not error");
        assert!(out.is_none(), "3 bytes is not yet a frame");
        assert_eq!(buf.len(), 3, "partial frame was discarded");
    }

    /// A buffer already at a sane size must not be reallocated: that would put
    /// an allocation on the hot path for every message.
    #[test]
    fn right_sized_buffer_is_left_alone() {
        let mut codec = BtCodec::new();
        let mut buf = BytesMut::with_capacity(8 * 1024);
        let before = buf.capacity();
        let _ = codec.decode(&mut buf).expect("decode must not error");
        assert_eq!(
            buf.capacity(),
            before,
            "a small buffer was needlessly swapped"
        );
    }

    /// The write half: a batched-up buffer that drained must not keep its peak.
    /// Remove the swap in `encode` and this fails -- capacity stays at 131072.
    #[test]
    fn empty_oversized_write_buffer_is_reclaimed() {
        let mut codec = BtCodec::new();
        let mut buf = BytesMut::with_capacity(128 * 1024);
        assert!(buf.is_empty());
        codec
            .encode(Message::KeepAlive, &mut buf)
            .expect("encode must not error");
        assert!(
            buf.capacity() <= WRITE_BUF_TARGET,
            "oversized empty write buffer kept {} bytes",
            buf.capacity()
        );
    }

    /// Bytes already queued for the socket must never be discarded by the swap.
    #[test]
    fn queued_write_bytes_are_never_dropped() {
        let mut codec = BtCodec::new();
        let mut buf = BytesMut::with_capacity(128 * 1024);
        buf.extend_from_slice(&[1u8, 2, 3, 4]);
        codec
            .encode(Message::KeepAlive, &mut buf)
            .expect("encode must not error");
        assert_eq!(&buf[..4], &[1u8, 2, 3, 4], "queued bytes were dropped");
        assert_eq!(buf.len(), 8, "keepalive should append 4 bytes");
    }

    /// ⭐ A frame's announced length is not reserved whole before its bytes
    /// arrive: a peer announcing 256 KiB and sending nothing costs a step,
    /// not 256 KiB, for as long as it stays connected.
    #[test]
    fn an_announced_length_is_not_reserved_ahead_of_the_bytes() {
        let mut codec = BtCodec::new();
        let mut buf = BytesMut::with_capacity(8 * 1024);
        buf.extend_from_slice(&(1u32 << 18).to_be_bytes());
        assert!(codec
            .decode(&mut buf)
            .expect("a partial frame is not an error")
            .is_none());
        assert!(
            buf.capacity() <= 64 * 1024,
            "reserved {} bytes for a frame not yet sent",
            buf.capacity()
        );
    }

    /// The frame still decodes when its bytes come in pieces.
    #[test]
    fn a_large_frame_arriving_in_pieces_still_decodes() {
        let mut codec = BtCodec::new();
        let mut frame = (1u32 + 100_000).to_be_bytes().to_vec();
        frame.push(5); // Bitfield
        frame.extend(std::iter::repeat_n(0xAAu8, 100_000));
        let mut buf = BytesMut::new();
        let mut out = None;
        for chunk in frame.chunks(7000) {
            buf.extend_from_slice(chunk);
            if let Some(m) = codec.decode(&mut buf).expect("decodes") {
                out = Some(m);
            }
        }
        match out {
            Some(Message::Bitfield { data }) => assert_eq!(data.len(), 100_000),
            other => panic!("got {other:?}"),
        }
    }

    /// A full keepalive still decodes with the swap in front of it.
    #[test]
    fn keepalive_still_decodes() {
        let mut codec = BtCodec::new();
        let mut buf = BytesMut::with_capacity(8 * 1024);
        buf.extend_from_slice(&[0u8, 0, 0, 0]);
        let out = codec.decode(&mut buf).expect("decode must not error");
        assert!(matches!(out, Some(Message::KeepAlive)));
    }

    /// Bytes taken with the handshake are decoded though the peer sends nothing
    /// more, and the connection still starts small.
    #[tokio::test]
    async fn early_bytes_are_decoded_before_the_stream_is_read() {
        use futures::StreamExt;
        let (ours, _peer) = tokio::io::duplex(64);
        // An Unchoke, then the start of a message that is still to come.
        let mut framed = peer_framed_after(ours, &[0, 0, 0, 1, 1, 0, 0]);
        assert!(framed.read_buffer().capacity() <= PEER_FRAME_CAPACITY);
        assert!(framed.write_buffer().capacity() <= PEER_FRAME_CAPACITY);
        assert_eq!(framed.backpressure_boundary(), PEER_WRITE_BATCH);
        let first = tokio::time::timeout(std::time::Duration::from_secs(5), framed.next()).await;
        assert!(matches!(first, Ok(Some(Ok(Message::Unchoke)))));
        assert_eq!(&framed.read_buffer()[..], [0, 0]);
    }
}
