//! A whole piece as it was received: its blocks, in order, never joined.
//!
//! Joining them took a second buffer as large as the piece, up to 16 MiB of
//! memory asked of the kernel and given back for each one.

use std::ops::Range;
use std::sync::Arc;

/// The bytes of a complete piece. A clone shares them.
#[derive(Clone, Default)]
pub struct PieceBytes {
    blocks: Arc<Vec<Box<[u8]>>>,
    /// Size of every block but the last, which may be shorter.
    each: usize,
    len: usize,
}

impl PieceBytes {
    /// `blocks` all have the size of the first, but the last may be shorter.
    pub fn new(blocks: Vec<Box<[u8]>>) -> Self {
        let each = blocks.first().map_or(0, |b| b.len());
        debug_assert!(blocks.iter().rev().skip(1).all(|b| b.len() == each));
        PieceBytes {
            len: blocks.iter().map(|b| b.len()).sum(),
            each,
            blocks: Arc::new(blocks),
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The bytes of `range`, in order, as the slices that hold them. What of
    /// it lies past the end is left out.
    pub fn parts(&self, range: Range<usize>) -> impl Iterator<Item = &[u8]> {
        let end = range.end.min(self.len);
        let mut at = range.start;
        std::iter::from_fn(move || {
            if at >= end {
                return None;
            }
            let (block, from) = (at / self.each, at % self.each);
            let b = &self.blocks[block];
            let part = &b[from..b.len().min(from + end - at)];
            at += part.len();
            Some(part)
        })
    }

    pub fn sha1(&self, range: Range<usize>) -> [u8; 20] {
        use sha1::{Digest, Sha1};
        let mut h = Sha1::new();
        self.parts(range).for_each(|p| h.update(p));
        h.finalize().into()
    }

    pub fn to_vec(&self) -> Vec<u8> {
        self.parts(0..self.len).collect::<Vec<_>>().concat()
    }
}

impl From<Vec<u8>> for PieceBytes {
    fn from(piece: Vec<u8>) -> Self {
        Self::new(vec![piece.into_boxed_slice()])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cut(data: &[u8], each: usize) -> PieceBytes {
        PieceBytes::new(data.chunks(each).map(Box::from).collect())
    }

    /// Whatever the range and the size of the blocks, the slices hold the same
    /// bytes as the joined piece.
    #[test]
    fn the_parts_of_a_range_are_its_bytes() {
        let data: Vec<u8> = (0..50u8).collect();
        for each in [1, 7, 16, 25, 50, 64] {
            let p = cut(&data, each);
            assert_eq!((p.len(), p.to_vec()), (50, data.clone()));
            for a in 0..=51 {
                for b in a..=60 {
                    let got = p.parts(a..b).collect::<Vec<_>>().concat();
                    assert_eq!(got, data[a.min(50)..b.min(50)], "{each} {a}..{b}");
                    assert!(p.parts(a..b).all(|s| !s.is_empty()));
                }
            }
        }
    }

    #[test]
    fn an_empty_piece_has_no_parts() {
        for p in [
            PieceBytes::default(),
            PieceBytes::new(Vec::new()),
            Vec::new().into(),
        ] {
            assert!(p.is_empty());
            assert_eq!(p.parts(0..10).count(), 0);
        }
    }
}
