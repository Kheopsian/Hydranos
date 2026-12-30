// A finished piece is verified and written from the blocks it came in: no
// buffer of its own size is asked for, which for each piece of 16 MiB meant
// taking as much memory from the kernel and giving it back.
//
// The allocator below watches the whole process: these tests run one at a time.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sha1::{Digest, Sha1};
use typhon_engine::disk::DiskManager;
use typhon_engine::peer::download::DownloadState;
use typhon_engine::torrent::meta::{TorrentState, TorrentStatus};
use typhon_engine::torrent::metainfo::parse_torrent_bytes;

struct Largest;
static LARGEST: AtomicUsize = AtomicUsize::new(0);
static BLOCKS: AtomicUsize = AtomicUsize::new(0);
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
unsafe impl std::alloc::GlobalAlloc for Largest {
    unsafe fn alloc(&self, l: std::alloc::Layout) -> *mut u8 {
        LARGEST.fetch_max(l.size(), Ordering::Relaxed);
        BLOCKS.fetch_add((l.size() == BLOCK) as usize, Ordering::Relaxed);
        unsafe { std::alloc::System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: std::alloc::Layout) {
        unsafe { std::alloc::System.dealloc(p, l) }
    }
}
#[global_allocator]
static ALLOC: Largest = Largest;

const PIECE: usize = 4 << 20;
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

/// Every session of a torrent waits for the picker at each block. The copy of
/// a block, and the memory it takes, are not part of that wait.
#[test]
fn a_block_is_copied_before_the_picker_is_locked() {
    let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let data = vec![5u8; PIECE];
    let (t, mut dl) = download(&data, "/nowhere".as_ref());
    let (index, begin, len) = dl.get_requests()[0];
    // None left from another test, whose memory the copy would take.
    (0..2).for_each(|_| typhon_engine::torrent::piece_bytes::trim_spare_blocks());
    let picker = t.picker.get().unwrap().lock().unwrap();
    let before = BLOCKS.load(Ordering::Relaxed);
    let copied = std::thread::scope(|s| {
        s.spawn(|| assert!(dl.receive(index, begin, &data[..len as usize]).is_none()));
        let end = Instant::now() + Duration::from_secs(5);
        while BLOCKS.load(Ordering::Relaxed) == before && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(1));
        }
        let copied = BLOCKS.load(Ordering::Relaxed) - before;
        drop(picker);
        copied
    });
    assert_eq!(copied, 1, "the copy waited for the lock");
    assert_eq!(BLOCKS.load(Ordering::Relaxed) - before, 1, "copied once");
}

#[test]
fn a_finished_piece_takes_no_buffer_of_its_size() {
    let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let data: Vec<u8> = (0..PIECE).map(|i| (i % 251) as u8).collect();
    let dir = std::env::temp_dir().join(format!("piece-memory-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (_, mut dl) = download(&data, &dir);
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
