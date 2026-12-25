#![no_main]
use libfuzzer_sys::fuzz_target;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, ReadBuf};
use typhon_engine::fuzz_api::mse_read_past;

// The search for the end of the MSE padding, held against the plain one: the
// first place the mark is found, byte by byte.
//
//   byte 0      length of the mark, 1 to 20
//   byte 1      most bytes a read returns
//   byte 2      bytes the peer always sends behind the mark
//   bytes 3..5  how far in the mark must end (read as u16)
//   then        the mark, then the stream
struct Peer<'a> {
    left: &'a [u8],
    step: usize,
    asked: usize,
    given: usize,
}

impl AsyncRead for Peer<'_> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        out: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.asked = self.given + out.remaining();
        let n = self.left.len().min(self.step).min(out.remaining());
        let (now, later) = self.left.split_at(n);
        out.put_slice(now);
        self.left = later;
        self.given += n;
        Poll::Ready(Ok(()))
    }
}

fuzz_target!(|data: &[u8]| {
    let Some((head, rest)) = data.split_first_chunk::<5>() else {
        return;
    };
    let mark_len = 1 + head[0] as usize % 20;
    if rest.len() < mark_len {
        return;
    }
    let step = 1 + head[1] as usize;
    let after = head[2] as usize % 100;
    let max = mark_len + u16::from_be_bytes([head[3], head[4]]) as usize % 600;
    let (mark, wire) = rest.split_at(mark_len);

    let mut peer = Peer {
        left: wire,
        step,
        asked: 0,
        given: 0,
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime");
    let got = rt.block_on(mse_read_past(&mut peer, mark, max, after));

    let end = wire
        .windows(mark_len)
        .position(|w| w == mark)
        .map(|at| at + mark_len);
    match end.filter(|&end| end <= max) {
        Some(end) => {
            let past = got.expect("no error").expect("the mark is there");
            assert_eq!(past, wire[end..peer.given], "bytes lost or invented");
            // A read past this would take the start of the next message.
            assert!(peer.asked <= end + after, "asked for more than is owed");
        }
        None if wire.len() < max => assert!(got.is_err(), "the peer hung up"),
        None => assert!(got.expect("no error").is_none(), "found too far in"),
    }
});
