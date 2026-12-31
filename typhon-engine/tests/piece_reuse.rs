// The memory of a written piece serves the next one: freed, it went back to the
// kernel at once and was asked for again, page by page, for each block.
//
// The only test of this binary: the allocator below watches the whole process.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use sha1::{Digest, Sha1};
use typhon_engine::disk::DiskManager;
use typhon_engine::peer::download::DownloadState;
use typhon_engine::torrent::meta::{TorrentState, TorrentStatus};
use typhon_engine::torrent::metainfo::parse_torrent_bytes;

struct Blocks;
static BLOCKS: AtomicUsize = AtomicUsize::new(0);
unsafe impl std::alloc::GlobalAlloc for Blocks {
    unsafe fn alloc(&self, l: std::alloc::Layout) -> *mut u8 {
        BLOCKS.fetch_add((l.size() == BLOCK) as usize, Ordering::Relaxed);
        unsafe { std::alloc::System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: std::alloc::Layout) {
        unsafe { std::alloc::System.dealloc(p, l) }
    }
}
#[global_allocator]
static ALLOC: Blocks = Blocks;

const PIECE: usize = 1 << 20;
const BLOCK: usize = 16 << 10;

/// A torrent of one piece, and a peer that has it all.
fn download(data: &[u8], dir: &std::path::Path) -> (Arc<TorrentState>, DownloadState) {
    let mut metainfo =
        format!("d4:infod6:lengthi{PIECE}e4:name1:f12:piece lengthi{PIECE}e6:pieces20:")
            .into_bytes();
    metainfo.extend_from_slice(&Sha1::digest(data));
    metainfo.extend_from_slice(b"ee");

    let meta = parse_torrent_bytes(&metainfo).unwrap();
    let t = Arc::new(TorrentState::new(meta, dir.into(), false));
    let _ = t
        .blob_source
        .set(Arc::new(move |_: &str| Some(metainfo.clone())));
    t.status
        .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);

    let mut dl = DownloadState::new(t.clone(), Arc::new(DiskManager::new(4)));
    dl.on_have_all();
    dl.on_unchoke();
    (t, dl)
}

#[test]
fn the_next_piece_takes_the_memory_of_the_last() {
    let data: Vec<u8> = (0..PIECE).map(|i| (i % 251) as u8).collect();
    let dir = std::env::temp_dir().join(format!("piece-reuse-{}", std::process::id()));
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut taken = Vec::new();
    for turn in ["first", "second"] {
        let dir = dir.join(turn);
        std::fs::create_dir_all(&dir).unwrap();
        let (_, mut dl) = download(&data, &dir);
        let before = BLOCKS.load(Ordering::Relaxed);
        let mut owned = None;
        while owned.is_none() {
            let asked = dl.get_requests();
            assert!(!asked.is_empty(), "the piece is not finished");
            for (index, begin, len) in asked {
                let at = begin as usize;
                if let Some(work) = dl.receive(index, begin, &data[at..at + len as usize]) {
                    owned = dl.on_landed(rt.block_on(work));
                }
            }
        }
        taken.push(BLOCKS.load(Ordering::Relaxed) - before);
        assert!(std::fs::read(dir.join("f")).unwrap() == data);
    }
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(taken[0] >= PIECE / BLOCK, "the first piece has no other");
    assert!(taken[1] < 8, "{} blocks taken anew", taken[1]);
}
