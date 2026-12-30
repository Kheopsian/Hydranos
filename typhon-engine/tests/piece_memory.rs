// A finished piece is verified and written from the blocks it came in: no
// buffer of its own size is asked for, which for each piece of 16 MiB meant
// taking as much memory from the kernel and giving it back.
//
// The only test of this binary: the allocator below watches the whole process.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use sha1::{Digest, Sha1};
use typhon_engine::disk::DiskManager;
use typhon_engine::peer::download::DownloadState;
use typhon_engine::torrent::meta::{TorrentState, TorrentStatus};
use typhon_engine::torrent::metainfo::parse_torrent_bytes;

struct Largest;
static LARGEST: AtomicUsize = AtomicUsize::new(0);
unsafe impl std::alloc::GlobalAlloc for Largest {
    unsafe fn alloc(&self, l: std::alloc::Layout) -> *mut u8 {
        LARGEST.fetch_max(l.size(), Ordering::Relaxed);
        unsafe { std::alloc::System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: std::alloc::Layout) {
        unsafe { std::alloc::System.dealloc(p, l) }
    }
}
#[global_allocator]
static ALLOC: Largest = Largest;

const PIECE: usize = 4 << 20;

#[test]
fn a_finished_piece_takes_no_buffer_of_its_size() {
    let data: Vec<u8> = (0..PIECE).map(|i| (i % 251) as u8).collect();
    let mut metainfo =
        format!("d4:infod6:lengthi{PIECE}e4:name1:f12:piece lengthi{PIECE}e6:pieces20:")
            .into_bytes();
    metainfo.extend_from_slice(&Sha1::digest(&data));
    metainfo.extend_from_slice(b"ee");

    let dir = std::env::temp_dir().join(format!("piece-memory-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let meta = parse_torrent_bytes(&metainfo).unwrap();
    let t = Arc::new(TorrentState::new(meta, dir.clone(), false));
    let _ = t
        .blob_source
        .set(Arc::new(move |_: &str| Some(metainfo.clone())));
    t.status
        .store(TorrentStatus::Downloading as u8, Ordering::Relaxed);

    let mut dl = DownloadState::new(t, Arc::new(DiskManager::new(4)));
    dl.on_have_all();
    dl.on_unchoke();
    let rt = tokio::runtime::Runtime::new().unwrap();
    LARGEST.store(0, Ordering::Relaxed);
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
    let largest = LARGEST.load(Ordering::Relaxed);
    let written = std::fs::read(dir.join("f")).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert_eq!(owned, Some(0));
    assert!(written == data, "the file holds the piece");
    assert!(largest < PIECE / 2, "{largest} bytes asked for at once");
}
