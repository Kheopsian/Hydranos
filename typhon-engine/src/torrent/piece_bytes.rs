//! A whole piece as it was received: its blocks, in order, never joined.
//!
//! Joining them took a second buffer as large as the piece, up to 16 MiB of
//! memory asked of the kernel and given back for each one.

use std::ops::Range;
use std::sync::{Arc, Mutex};

const BLOCK: usize = crate::torrent::merkle::BLOCK;

/// Blocks of pieces already written, kept for the next ones.
///
/// Freed instead, the blocks of a piece make up a run of memory so large that
/// the allocator gives it back to the kernel at once, and the next blocks have
/// it found and cleared again page by page: over a third of the CPU of a
/// download with large pieces.
struct Spare {
    blocks: Vec<Box<[u8]>>,
    /// The fewest there were since the last `trim`: that many were not needed.
    fewest: usize,
}

/// The most blocks kept: 64 MiB.
const MOST_SPARE: usize = (64 << 20) / BLOCK;

impl Spare {
    const fn new() -> Self {
        Spare {
            blocks: Vec::new(),
            fewest: 0,
        }
    }

    fn take(&mut self) -> Option<Box<[u8]>> {
        let block = self.blocks.pop();
        self.fewest = self.fewest.min(self.blocks.len());
        block
    }

    /// Keep what there is room for in `freed`, and leave the rest in it.
    fn keep(&mut self, freed: &mut Vec<Box<[u8]>>) {
        freed.retain_mut(|b| {
            let kept = b.len() == BLOCK && self.blocks.len() < MOST_SPARE;
            if kept {
                self.blocks.push(std::mem::take(b));
            }
            !kept
        });
    }

    /// The blocks nobody needed since the last call, to be freed.
    fn trim(&mut self) -> Vec<Box<[u8]>> {
        let unused = self.blocks.drain(..self.fewest).collect();
        self.fewest = self.blocks.len();
        if self.blocks.is_empty() {
            self.blocks = Vec::new();
        }
        unused
    }
}

static SPARE: Mutex<Spare> = Mutex::new(Spare::new());

fn spare() -> std::sync::MutexGuard<'static, Spare> {
    SPARE.lock().unwrap_or_else(|e| e.into_inner())
}

/// A copy of a received block, in the memory of one already written if any.
pub fn copy_block(data: &[u8]) -> Box<[u8]> {
    if data.len() == BLOCK {
        let block = spare().take();
        if let Some(mut block) = block {
            block.copy_from_slice(data);
            return block;
        }
    }
    data.into()
}

/// Called every second by each engine: gives back the memory of the blocks that were kept and
/// not needed since the last call.
pub fn trim_spare_blocks() {
    // Freed once the lock is dropped.
    let _unused = spare().trim();
}

struct Blocks(Vec<Box<[u8]>>);

impl Drop for Blocks {
    fn drop(&mut self) {
        spare().keep(&mut self.0);
    }
}

/// The bytes of a complete piece. A clone shares them.
#[derive(Clone)]
pub struct PieceBytes {
    blocks: Arc<Blocks>,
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
            blocks: Arc::new(Blocks(blocks)),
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
            let b = &self.blocks.0[block];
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

    fn blocks(n: usize) -> Vec<Box<[u8]>> {
        (0..n).map(|_| vec![0; BLOCK].into()).collect()
    }

    /// Blocks are kept up to the limit, only those of the usual size, and the
    /// last one given back is the first taken.
    #[test]
    fn written_blocks_are_kept_for_the_next_piece() {
        let mut s = Spare::new();
        let mut freed = blocks(3);
        freed.insert(1, vec![0; 100].into());
        let last = freed[3].as_ptr();
        s.keep(&mut freed);
        assert_eq!((s.blocks.len(), freed.len()), (3, 1));
        let taken = s.take().unwrap();
        assert_eq!(taken.as_ptr(), last);
        let mut many = blocks(MOST_SPARE);
        s.keep(&mut many);
        assert_eq!((s.blocks.len(), many.len()), (MOST_SPARE, 2));
    }

    /// What a second of download never touched goes back, and all of it once
    /// nothing downloads.
    #[test]
    fn blocks_nobody_needs_are_given_back() {
        let mut s = Spare::new();
        s.keep(&mut blocks(10));
        assert_eq!(s.trim().len(), 0, "just given back");
        let used: Vec<_> = (0..4).map(|_| s.take().unwrap()).collect();
        s.keep(&mut { used });
        assert_eq!(s.trim().len(), 6);
        assert_eq!(s.blocks.len(), 4);
        assert_eq!(s.trim().len(), 4);
        assert!(s.take().is_none());
    }

    #[test]
    fn an_empty_piece_has_no_parts() {
        for p in [PieceBytes::new(Vec::new()), Vec::new().into()] {
            assert!(p.is_empty());
            assert_eq!(p.parts(0..10).count(), 0);
        }
    }
}
