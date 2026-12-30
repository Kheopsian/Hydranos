use parking_lot::Mutex;
use std::collections::HashMap;
use std::fs::File;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::sync::OnceLock;
#[cfg(test)]
use std::time::Duration;

pub static FD_CACHE_HIT: AtomicU64 = AtomicU64::new(0);
pub static FD_CACHE_MISS: AtomicU64 = AtomicU64::new(0);

/// Global cached File handles, keyed by absolute path.
/// Avoids open()/close() syscall storm under high concurrent peer load.
fn fd_cache() -> &'static Mutex<LruCache<PathBuf, Arc<File>>> {
    static CACHE: OnceLock<Mutex<LruCache<PathBuf, Arc<File>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(LruCache::new(NonZeroUsize::new(10_000).unwrap())))
}

/// Decides whether a data file that is reached through a link may be opened:
/// it is given the canonical target and answers `Err(reason)` to refuse.
pub type LinkPolicy = Arc<dyn Fn(&std::path::Path) -> Result<(), String> + Send + Sync>;

fn link_policy_slot() -> &'static parking_lot::RwLock<Option<LinkPolicy>> {
    static P: OnceLock<parking_lot::RwLock<Option<LinkPolicy>>> = OnceLock::new();
    P.get_or_init(|| parking_lot::RwLock::new(None))
}

/// Install (or, with `None`, remove) the rule a link in a data path is judged
/// by. The daemon installs the one of its download roots; with none, a link to
/// an existing file is followed as before (a dangling one is always refused).
pub fn set_link_policy(policy: Option<LinkPolicy>) {
    *link_policy_slot().write() = policy;
}

/// (device, inode) of a file.
type FileId = (u64, u64);

/// Ask the installed policy about the canonical `target` of `path`.
fn judge_target(path: &std::path::Path, target: &std::path::Path) -> std::io::Result<()> {
    let policy = link_policy_slot().read().clone();
    if let Some(policy) = policy {
        if let Err(why) = policy(target) {
            return Err(std::io::Error::other(format!(
                "{path:?} leads to {target:?}, refused: {why}"
            )));
        }
    }
    Ok(())
}

/// The check made on a descriptor just opened, once its path has been looked
/// at again (pure, so it is tested without racing anything): the path must
/// name a regular file, and the very one the descriptor is. `named` is what
/// the path names now: the target when it goes through a link, else the path
/// itself, not followed.
fn check_open_identity(
    path: &std::path::Path,
    fd: FileId,
    named: FileId,
    named_is_regular: bool,
) -> std::io::Result<()> {
    if !named_is_regular {
        return Err(std::io::Error::other(format!(
            "{path:?} is not a regular file where it was opened (a link put there since), refused"
        )));
    }
    if fd != named {
        return Err(std::io::Error::other(format!(
            "{path:?} changed while it was opened: it is no longer the file it names, refused"
        )));
    }
    Ok(())
}

/// Whether `real`, the canonical form of `path`, names another place: the path
/// goes through a link. On Windows the canonical form is the verbatim one
/// (`\\?\C:\...`, `\\?\UNC\...`) and its case is the disk's, so both are
/// compared without the prefix, without case and with one separator.
#[cfg(any(windows, test))]
fn windows_names_differ(path: &str, real: &str) -> bool {
    fn plain(s: &str) -> String {
        let s = if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{rest}")
        } else if let Some(rest) = s.strip_prefix(r"\\?\") {
            rest.to_string()
        } else {
            s.to_string()
        };
        s.replace('/', r"\").trim_end_matches('\\').to_lowercase()
    }
    plain(path) != plain(real)
}

fn goes_through_link(path: &std::path::Path, real: &std::path::Path) -> bool {
    #[cfg(windows)]
    return windows_names_differ(&path.to_string_lossy(), &real.to_string_lossy());
    #[cfg(not(windows))]
    return real != path;
}

/// (volume serial, file index) of an open file: what tells two handles on the
/// same file from two files.
#[cfg(windows)]
fn windows_file_id(f: &File) -> std::io::Result<FileId> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    // SAFETY: a zeroed plain-data struct, a valid open handle, and a valid out
    // pointer to that struct.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(f.as_raw_handle() as _, &mut info) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok((
        u64::from(info.dwVolumeSerialNumber),
        (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    ))
}

/// After a data file is opened, ALWAYS, as its descriptor enters the cache
/// (never per block): resolve the path; if it goes through a link (a symbolic
/// link, or on Windows a junction too), the target has to pass the installed
/// policy; and in every case the descriptor has to be the file the path (or
/// its target) names now, which closes a link put there between any earlier
/// look and the open.
#[cfg(unix)]
fn vet_opened(path: &std::path::Path, f: &File) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let fm = f.metadata()?;
    let canon = std::fs::canonicalize(path).map_err(|e| {
        std::io::Error::other(format!(
            "{path:?} cannot be resolved after it was opened ({e}), refused"
        ))
    })?;
    let named = if goes_through_link(path, &canon) {
        judge_target(path, &canon)?;
        std::fs::metadata(&canon)?
    } else {
        std::fs::symlink_metadata(path)?
    };
    check_open_identity(
        path,
        (fm.dev(), fm.ino()),
        (named.dev(), named.ino()),
        named.file_type().is_file(),
    )
}

#[cfg(windows)]
fn vet_opened(path: &std::path::Path, f: &File) -> std::io::Result<()> {
    let canon = std::fs::canonicalize(path).map_err(|e| {
        std::io::Error::other(format!(
            "{path:?} cannot be resolved after it was opened ({e}), refused"
        ))
    })?;
    if goes_through_link(path, &canon) {
        judge_target(path, &canon)?;
    }
    // What the path names now, opened by its resolved name (a folder, or a
    // name that no longer opens, is refused).
    let named = File::open(&canon).map_err(|e| {
        std::io::Error::other(format!(
            "{path:?} names something that does not open as a file ({e}), refused"
        ))
    })?;
    check_open_identity(
        path,
        windows_file_id(f)?,
        windows_file_id(&named)?,
        std::fs::metadata(&canon)?.is_file(),
    )
}

#[cfg(not(any(unix, windows)))]
fn vet_opened(_path: &std::path::Path, _f: &File) -> std::io::Result<()> {
    Ok(())
}

/// Before a file or a folder is CREATED: the deepest folder above it that is
/// there, if it is reached through a link, has to pass the policy, so nothing is
/// made (even briefly) where the policy forbids it.
fn vet_creation(path: &std::path::Path) -> std::io::Result<()> {
    #[cfg(any(unix, windows))]
    for above in path.ancestors().skip(1) {
        // Not there yet (or a link to nothing, which no creation goes
        // through): what is above it decides.
        let Ok(real) = std::fs::canonicalize(above) else {
            continue;
        };
        if goes_through_link(above, &real) {
            let rest = path.strip_prefix(above).unwrap_or(path);
            judge_target(path, &real.join(rest))?;
        }
        break;
    }
    #[cfg(not(any(unix, windows)))]
    let _ = path;
    Ok(())
}

/// Make the folders the data file `path` goes into. Called at every write: when
/// they are there it is one `stat`, and only folders about to be made are
/// judged (`vet_creation`). A link put there between that and the creation can
/// at most get empty folders made behind it: the file itself is judged when it
/// is opened.
fn create_parent(path: &std::path::Path) -> Result<(), String> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    if parent.is_dir() {
        return Ok(());
    }
    vet_creation(parent)
        .and_then(|()| std::fs::create_dir_all(parent))
        .map_err(|e| format!("create folder {:?}: {}", parent, e))
}

/// Open `path` for read and write, or, when it is not there, create it with
/// `create_new`, which refuses a link put in its place even meanwhile. The
/// flag says whether this call made it.
fn open_or_create(path: &std::path::Path) -> std::io::Result<(File, bool)> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true).write(true);
    match o.open(path) {
        Ok(f) => Ok((f, false)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            vet_creation(path)?;
            match o.create_new(true).open(path) {
                Ok(f) => Ok((f, true)),
                // Something is there that the open did not find: a link to
                // nothing, or a file made by someone else since.
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    match std::fs::OpenOptions::new().read(true).write(true).open(path) {
                        Ok(f) => Ok((f, false)),
                        Err(_) if std::fs::symlink_metadata(path).is_ok() => {
                            Err(std::io::Error::other(format!(
                                "{path:?} is a link to nothing, refused: it would create a file where it points"
                            )))
                        }
                        Err(e) => Err(e),
                    }
                }
                Err(e) => Err(e),
            }
        }
        Err(e) => Err(e),
    }
}

/// Get or open a File for this path, cached as Arc<File>.
fn get_or_open(path: &PathBuf) -> std::io::Result<Arc<File>> {
    {
        let mut cache = fd_cache().lock();
        if let Some(f) = cache.get(path) {
            FD_CACHE_HIT.fetch_add(1, Ordering::Relaxed);
            return Ok(f.clone());
        }
    }
    FD_CACHE_MISS.fetch_add(1, Ordering::Relaxed);
    // Open read+write (not read-only) even on the read path. The fd_cache is
    // GLOBAL and keyed by path only, shared with get_or_open_rw. If a reader
    // (tit-for-tat serve of an already-have piece) cached an O_RDONLY handle
    // first, a later write to that same not-yet-complete file reused the RO fd
    // and pwrite failed with EBADF, wedging the piece into an infinite
    // re-download loop.
    let f = match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
    {
        Ok(f) => Arc::new(f),
        // A file we may read but not write -- a read-only mount, a 0444 seed
        // -- is still served, from a read-only handle that is NOT cached: a
        // later write to it opens its own, and fails for the real reason.
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem
            ) =>
        {
            let f = std::fs::File::open(path).map_err(|_| e)?;
            vet_opened(path, &f)?;
            return Ok(Arc::new(f));
        }
        Err(e) => return Err(e),
    };
    // Judged once, as the descriptor enters the cache (a file that is not
    // there never gets here, so polling for one costs nothing more).
    vet_opened(path, &f)?;
    let mut cache = fd_cache().lock();
    cache.put(path.clone(), f.clone());
    Ok(f)
}

/// Get or open a File for read+write, creating if missing. Eliminates
/// the per-piece OpenOptions::open() syscall storm in write_piece (was
/// one open() per 1MB piece — for a 4 GB transfer that's ~4096 syscalls
/// on the leecher side, dominating tokio scheduling overhead).
fn get_or_open_rw(path: &PathBuf) -> std::io::Result<Arc<File>> {
    {
        let mut cache = fd_cache().lock();
        if let Some(f) = cache.get(path) {
            FD_CACHE_HIT.fetch_add(1, Ordering::Relaxed);
            return Ok(f.clone());
        }
    }
    FD_CACHE_MISS.fetch_add(1, Ordering::Relaxed);
    let f = Arc::new(open_vetted(path)?);
    let mut cache = fd_cache().lock();
    cache.put(path.clone(), f.clone());
    Ok(f)
}

/// Open (never truncating: the file may already hold pieces) or create the
/// data file at `path`, then judge what was opened (`vet_opened`). A file this
/// call made and that is refused, still empty and still the file the path
/// names, is removed again; anything else is left where it is.
fn open_vetted(path: &std::path::Path) -> std::io::Result<File> {
    let (f, created) = open_or_create(path)?;
    if let Err(e) = vet_opened(path, &f) {
        if created {
            remove_if_ours(path, &f);
        }
        return Err(e);
    }
    // A file made here without preallocation is sparse where the file system
    // has that notion (NTFS): a piece far into it then leaves a hole instead
    // of zero-filling the whole gap. With preallocation the file is grown to
    // its size and its clusters are wanted, so it is left as it is.
    if created && !PREALLOCATE.load(Ordering::Relaxed) {
        mark_sparse(path, &f);
    }
    Ok(f)
}

/// Mark a file just created as sparse (`FSCTL_SET_SPARSE`). A refusal (a
/// file system without sparse files, a share) is only said, once: the file is
/// written as before, with nothing lost. Nothing to do off Windows, where a
/// write past the end already leaves a hole.
#[cfg(windows)]
fn mark_sparse(path: &std::path::Path, f: &File) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    let mut returned = 0u32;
    // SAFETY: a valid open handle, no input or output buffer, a valid out
    // pointer for the byte count, no overlapped I/O.
    let ok = unsafe {
        DeviceIoControl(
            f.as_raw_handle() as _,
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 && !SPARSE_UNSUPPORTED_WARNED.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            path = %path.display(),
            error = %std::io::Error::last_os_error(),
            "this volume would not mark a new file sparse; files are written as they come"
        );
    }
}

#[cfg(windows)]
static SPARSE_UNSUPPORTED_WARNED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(not(windows))]
fn mark_sparse(path: &std::path::Path, _f: &File) {
    #[cfg(test)]
    sparse_marked_for_test().lock().push(path.to_path_buf());
    #[cfg(not(test))]
    let _ = path;
}

/// The files `mark_sparse` was asked about, for tests (Windows does the real
/// call, which a Unix test cannot see).
#[cfg(all(test, not(windows)))]
fn sparse_marked_for_test() -> &'static Mutex<Vec<PathBuf>> {
    static M: OnceLock<Mutex<Vec<PathBuf>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(Vec::new()))
}

/// Remove `path` if it is, still, the empty regular file `f` that this
/// process just created (an unlink never follows a link).
fn remove_if_ours(path: &std::path::Path, f: &File) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(fm), Ok(lm)) = (f.metadata(), std::fs::symlink_metadata(path)) {
            if fm.len() == 0
                && lm.file_type().is_file()
                && (fm.dev(), fm.ino()) == (lm.dev(), lm.ino())
            {
                let _ = std::fs::remove_file(path);
            }
        }
    }
    #[cfg(not(unix))]
    let _ = (path, f);
}

/// `get_or_open_rw`, but always a handle on the file the path names now, which
/// then replaces whatever the cache held for it.
fn open_rw_fresh(path: &std::path::Path) -> std::io::Result<Arc<File>> {
    let f = Arc::new(open_vetted(path)?);
    fd_cache().lock().put(path.to_path_buf(), f.clone());
    Ok(f)
}

// ---------------------------------------------------------------------------
// One lane per volume for piece I/O.
// ---------------------------------------------------------------------------

/// Threads of the blocking pool that piece reads and writes on ONE volume may
/// hold at once. Tokio's pool (512 threads) is shared with everything else
/// the daemon blocks on: the store, the API's file work, moves, imports.
/// Uncapped, a volume that takes writes slower than they arrive (a USB SMR
/// drive behind hundreds of downloads) had every thread of it stuck in D
/// state, and the API and the other volumes waited behind it. Capped, the
/// slow volume's next pieces wait for a turn without holding a thread, and
/// only its own torrents slow down. Disks pooled behind one FUSE mount
/// (mergerfs, shfs) are one volume here and share one lane: a slow one slows
/// its neighbours, not the rest of the daemon. Sampled once a second for 30 s on a
/// library of about a million torrents over three volumes: at most 23 of the
/// daemon's threads were inside an I/O system call (read, write, pread,
/// pwrite, sendfile, fsync, fdatasync) at once, all volumes and all callers
/// together.
pub const VOLUME_LANE: usize = 32;
/// Turns of a volume's lane that writes may hold at once: the others are left
/// to reads. One fast peer has several pieces written at the same time, so a
/// few of them would otherwise take the whole lane, and what we send to others
/// from that disk would wait behind what we receive.
pub const WRITE_LANE: usize = VOLUME_LANE / 2;

/// `write_piece` gave up because the torrent was removed, or its folder
/// changed, while the piece waited or was written: no fault of the disk, and
/// the piece is missing where the torrent now is.
pub const LEFT: &str = "the torrent left this folder before the piece was written";

/// The lane of each volume, by `lane_key`.
fn lanes() -> &'static Mutex<HashMap<String, Arc<tokio::sync::Semaphore>>> {
    static L: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Semaphore>>>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The turns writes may hold in the lane of each volume, by `lane_key`.
fn write_lanes() -> &'static Mutex<HashMap<String, Arc<tokio::sync::Semaphore>>> {
    static L: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Semaphore>>>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(HashMap::new()))
}

/// `on_volume` for a write: it first takes one of the `WRITE_LANE` turns
/// writes share, always before the volume's own, so neither waits for the
/// other in a circle.
async fn write_on_volume<T, F>(
    save_path: &std::path::Path,
    f: F,
) -> Result<T, tokio::task::JoinError>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let share = lane_key(save_path).map(|key| {
        write_lanes()
            .lock()
            .entry(key)
            .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(WRITE_LANE)))
            .clone()
    });
    let turn = match share {
        Some(lane) => Some(
            lane.acquire_owned()
                .await
                .expect("volume lanes are never closed"),
        ),
        None => None,
    };
    on_volume(save_path, move || {
        let _turn = turn;
        f()
    })
    .await
}

/// The lane of the volume holding `save_path`, or none when the volume
/// cannot be told without touching the disk (see `lane_key`): a volume that
/// no longer answers must not be able to hold a thread before its lane caps
/// it, and one lane for every disk would let a slow one hold up the others.
fn volume_lane(save_path: &std::path::Path) -> Option<Arc<tokio::sync::Semaphore>> {
    let key = lane_key(save_path)?;
    Some(
        lanes()
            .lock()
            .entry(key)
            .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(VOLUME_LANE)))
            .clone(),
    )
}

/// A mount, as `/proc/self/mountinfo` gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Mount {
    at: PathBuf,
    /// `major:minor`: what `st_dev` says for the files below it.
    dev: String,
}

/// The mounts in a `/proc/self/mountinfo` text. A line that does not parse is
/// skipped.
fn parse_mountinfo(text: &str) -> Vec<Mount> {
    text.lines()
        .filter_map(|line| {
            let mut f = line.split(' ');
            let dev = f.nth(2)?;
            let at = f.nth(1)?;
            Some(Mount {
                at: PathBuf::from(unescape_mount(at)),
                dev: dev.to_string(),
            })
        })
        .collect()
}

/// Spaces, tabs, newlines and backslashes in a mount point come escaped as
/// `\040`, `\011`, `\012` and `\134`.
fn unescape_mount(s: &str) -> String {
    s.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

/// The volume `path` is on, without a system call on the path itself, so a
/// save path not created yet, or on a disk that hangs, gets an answer at
/// once. On Windows, its drive or share (`C:`, `\\server\share`), read off
/// the path. Elsewhere, the deepest mount point above it in `mounts`, the
/// last one mounted when several are at the same place. None when neither
/// tells (no mount table: macOS, or no /proc; a relative path): that I/O then
/// runs uncapped, as before lanes, rather than in one lane for every disk.
fn lane_key_in(mounts: &[Mount], path: &std::path::Path) -> Option<String> {
    if let Some(std::path::Component::Prefix(p)) = path.components().next() {
        return Some(format!(
            "root:{}",
            p.as_os_str().to_string_lossy().to_lowercase()
        ));
    }
    mounts
        .iter()
        .filter(|m| path.starts_with(&m.at))
        // `max_by_key` keeps the LAST of equal keys: the mount on top.
        .max_by_key(|m| m.at.components().count())
        .map(|m| format!("dev:{}", m.dev))
}

/// How long a read of the mount table is used before it is read again: a
/// disk mounted later gets its own lane at most this long after.
const MOUNTS_TTL: std::time::Duration = std::time::Duration::from_secs(30);

/// The mount table, read again when older than `MOUNTS_TTL`. procfs answers
/// from the kernel's memory, not from any disk. Empty where there is no
/// `/proc` (Windows, macOS): every path then falls back to its root.
fn mounts() -> Arc<Vec<Mount>> {
    type Cached = Mutex<Option<(std::time::Instant, Arc<Vec<Mount>>)>>;
    static M: OnceLock<Cached> = OnceLock::new();
    let mut m = M.get_or_init(|| Mutex::new(None)).lock();
    if let Some((at, list)) = m.as_ref() {
        if at.elapsed() < MOUNTS_TTL {
            return list.clone();
        }
    }
    let list = Arc::new(
        std::fs::read_to_string("/proc/self/mountinfo")
            .map(|t| parse_mountinfo(&t))
            .unwrap_or_default(),
    );
    *m = Some((std::time::Instant::now(), list.clone()));
    list
}

#[cfg(not(test))]
fn lane_key(save_path: &std::path::Path) -> Option<String> {
    lane_key_in(&mounts(), save_path)
}

/// Tests share one file system: a save path can be told which volume it is.
#[cfg(test)]
fn lane_key(save_path: &std::path::Path) -> Option<String> {
    if let Some(k) = lane_keys_for_test().lock().get(save_path) {
        return Some(k.clone());
    }
    lane_key_in(&mounts(), save_path)
}

#[cfg(test)]
fn lane_keys_for_test() -> &'static Mutex<HashMap<PathBuf, String>> {
    static K: OnceLock<Mutex<HashMap<PathBuf, String>>> = OnceLock::new();
    K.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Run `f` on the blocking pool, in the lane of the volume holding
/// `save_path`: it waits for a turn there first, without holding a thread.
/// A volume without a lane (`lane_key`) runs it at once.
async fn on_volume<T, F>(save_path: &std::path::Path, f: F) -> Result<T, tokio::task::JoinError>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let turn = match volume_lane(save_path) {
        // Never closed: the lanes live as long as the process.
        Some(lane) => Some(
            lane.acquire_owned()
                .await
                .expect("volume lanes are never closed"),
        ),
        None => None,
    };
    // The turn goes with the blocking task, not with this future: a caller
    // dropped while the disk hangs (a peer gone mid-read) must not hand the
    // turn back while the thread is still stuck.
    tokio::task::spawn_blocking(move || {
        let _turn = turn;
        f()
    })
    .await
}

/// `write_stall` for the tests of what sits above the disk.
#[cfg(test)]
pub(crate) fn stall_writes_for_test(root: &std::path::Path) {
    write_stall::stall(root);
}
#[cfg(test)]
pub(crate) fn held_writes_for_test(root: &std::path::Path) -> usize {
    write_stall::held(root)
}
#[cfg(test)]
pub(crate) fn release_writes_for_test(root: &std::path::Path) {
    write_stall::release(root);
}

/// A write held at the disk, for tests: every write below a stalled folder
/// waits there until the folder is let go. Counts the writes held at once.
#[cfg(test)]
mod write_stall {
    use std::path::{Path, PathBuf};
    use std::sync::{Condvar, Mutex};

    /// Per stalled folder: tests running side by side keep their counts apart.
    struct Stalled {
        root: PathBuf,
        held: usize,
        most_held: usize,
    }

    struct State {
        stalled: Vec<Stalled>,
    }

    static STATE: Mutex<State> = Mutex::new(State {
        stalled: Vec::new(),
    });
    static WAKE: Condvar = Condvar::new();

    pub(super) fn stall(root: &Path) {
        STATE.lock().unwrap().stalled.push(Stalled {
            root: root.to_path_buf(),
            held: 0,
            most_held: 0,
        });
    }

    pub(super) fn release(root: &Path) {
        STATE.lock().unwrap().stalled.retain(|s| s.root != root);
        WAKE.notify_all();
    }

    /// The most writes held at once below `root`.
    pub(super) fn most_held(root: &Path) -> usize {
        let s = STATE.lock().unwrap();
        s.stalled
            .iter()
            .find(|s| s.root == root)
            .map_or(0, |s| s.most_held)
    }

    /// The writes held below `root` right now.
    pub(super) fn held(root: &Path) -> usize {
        let s = STATE.lock().unwrap();
        s.stalled
            .iter()
            .find(|s| s.root == root)
            .map_or(0, |s| s.held)
    }

    pub(super) fn wait(path: &Path) {
        let mut s = STATE.lock().unwrap();
        let Some(root) = s
            .stalled
            .iter()
            .find(|r| path.starts_with(&r.root))
            .map(|r| r.root.clone())
        else {
            return;
        };
        // Counted until the folder is let go: its entry then goes with it.
        if let Some(r) = s.stalled.iter_mut().find(|r| r.root == root) {
            r.held += 1;
            r.most_held = r.most_held.max(r.held);
        }
        while s.stalled.iter().any(|r| r.root == root) {
            s = WAKE.wait(s).unwrap();
        }
    }
}

// ---------------------------------------------------------------------------
// `[daemon] preallocate`: reserve a torrent's files at its first write.
// ---------------------------------------------------------------------------

static PREALLOCATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static PREALLOC_UNSUPPORTED_WARNED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Set once at startup from `[daemon] preallocate`. Global, like the fd cache
/// it sits beside: the setting is the daemon's, not a torrent's.
pub fn set_preallocate(on: bool) {
    PREALLOCATE.store(on, Ordering::Relaxed);
}

/// What one torrent still has to reserve: every wanted file (priority above 0)
/// with a length, as a path below the save path and its declared size, and the
/// fingerprint of that set. Empty when the option is off or the set is the one
/// already reserved.
fn prealloc_plan(
    torrent: &TorrentState,
    save_path: &std::path::Path,
) -> (Vec<(PathBuf, u64)>, u64) {
    if !PREALLOCATE.load(Ordering::Relaxed) {
        return (Vec::new(), 0);
    }
    // FNV-1a over the save path and the indices of the wanted files; the
    // result is kept off 0, which means "never reserved".
    let print = torrent.with_file_priorities(|prio| {
        let mut h: u64 = 0xcbf29ce484222325;
        for b in save_path.as_os_str().as_encoded_bytes() {
            h = (h ^ *b as u64).wrapping_mul(0x100000001b3);
        }
        for (i, f) in torrent.meta.files.iter().enumerate() {
            let p = prio
                .get(i)
                .copied()
                .unwrap_or(crate::torrent::piece_picker::PRIO_NORMAL);
            if f.length > 0 && p != 0 {
                h = (h ^ (i as u64 + 1)).wrapping_mul(0x100000001b3);
            }
        }
        h | 1
    });
    if torrent.prealloc_print.load(Ordering::Relaxed) == print {
        return (Vec::new(), print);
    }
    let order = torrent.download_order();
    let plan = torrent
        .meta
        .files
        .iter()
        .enumerate()
        .filter(|(i, f)| f.length > 0 && order.file_priority(*i) != 0)
        .map(|(i, f)| (torrent.meta.disk_rel(i), f.length))
        .collect();
    (plan, print)
}

/// Reserve `len` bytes of `file` with `fallocate(2)` mode 0: it extends, never
/// truncates and never rewrites a byte that is there. NOT `posix_fallocate`,
/// which glibc answers with a write of zeros when the file system cannot.
#[cfg(target_os = "linux")]
fn reserve(file: &File, len: u64) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;
    if file.metadata()?.len() >= len {
        return Ok(());
    }
    loop {
        // SAFETY: a valid open descriptor, and plain integers.
        let r = unsafe { libc::fallocate(file.as_raw_fd(), 0, 0, len as libc::off_t) };
        if r == 0 {
            return Ok(());
        }
        let e = std::io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::EINTR) {
            return Err(e);
        }
    }
}

/// Reserve `len` bytes of `file` by growing it to `len` (`set_len`, which is
/// `SetEndOfFile`): NTFS allocates the clusters, and the allocation lasts. A
/// bare allocation size (`FileAllocationInfo`) does not: NTFS hands back what
/// lies past the end of file when the last handle closes, and the descriptor
/// cache closes handles on its own. Never shorter than the file is already,
/// no `SetFileValidData` (it needs an administrator privilege): a write past
/// the old end of file is zero-filled by Windows, with or without this call.
#[cfg(windows)]
fn reserve(file: &File, len: u64) -> std::io::Result<()> {
    if file.metadata()?.len() >= len {
        return Ok(());
    }
    file.set_len(len)
}

/// The bytes the file system has set aside for `file` (its allocation size).
/// Only the tests ask.
#[cfg(all(windows, test))]
fn win_allocated(file: &File) -> std::io::Result<u64> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileStandardInfo, GetFileInformationByHandleEx, FILE_STANDARD_INFO,
    };
    // SAFETY: zeroed plain integers, filled by the call below.
    let mut info: FILE_STANDARD_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: a valid open handle and a buffer of the size announced.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle() as _,
            FileStandardInfo,
            &mut info as *mut FILE_STANDARD_INFO as *mut core::ffi::c_void,
            std::mem::size_of::<FILE_STANDARD_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(info.AllocationSize.max(0) as u64)
}

#[cfg(not(any(target_os = "linux", windows)))]
fn reserve(_file: &File, _len: u64) -> std::io::Result<()> {
    Ok(())
}

/// Whether `[daemon] preallocate` does anything on this system: Linux
/// (`fallocate`) and Windows (the file grown to its size). Elsewhere the switch is a
/// no-op, and the Settings tab says so.
pub const PREALLOCATE_SUPPORTED: bool = cfg!(any(target_os = "linux", windows));

/// Free bytes where `path` would land: the nearest folder above it that is
/// there is asked, so a save path not made yet still gets an answer. None when
/// the system cannot say (then nothing is refused on that account).
#[cfg(unix)]
fn free_bytes_near(path: &std::path::Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let near = path.ancestors().find(|a| a.exists())?;
    let c = std::ffi::CString::new(near.as_os_str().as_bytes()).ok()?;
    // SAFETY: zeroed plain integers, filled by the call below.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: a NUL-terminated path and a buffer of the size announced.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
}

#[cfg(windows)]
fn free_bytes_near(path: &std::path::Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let near = path.ancestors().find(|a| a.exists())?;
    let mut wide: Vec<u16> = near.as_os_str().encode_wide().collect();
    wide.push(0);
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    // SAFETY: a NUL-terminated wide path and three valid out pointers.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free) };
    (ok != 0).then_some(avail)
}

#[cfg(not(any(unix, windows)))]
fn free_bytes_near(_path: &std::path::Path) -> Option<u64> {
    None
}

/// What reserving `len` bytes of the file at `full` still takes from the
/// volume: the declared size less what the file already holds (on Unix its
/// allocated blocks, since `fallocate` fills a hole too; elsewhere its length).
/// A file already as long as `len` takes nothing.
fn still_to_reserve(full: &std::path::Path, len: u64) -> u64 {
    let Ok(m) = std::fs::metadata(full) else {
        return len;
    };
    if m.len() >= len {
        return 0;
    }
    #[cfg(unix)]
    let held = {
        use std::os::unix::fs::MetadataExt;
        m.len().min(m.blocks().saturating_mul(512))
    };
    #[cfg(not(unix))]
    let held = m.len();
    len.saturating_sub(held)
}

/// Reserve every file of `plan`. `skip` names the ones that must not be
/// touched before they are compared (another torrent or hardlink names them).
/// ENOSPC fails with a message that says so; a file system with no fallocate
/// is said once and the write goes on.
fn preallocate(
    save_path: &std::path::Path,
    plan: &[(PathBuf, u64)],
    skip: impl Fn(&std::path::Path) -> bool,
) -> Result<(), String> {
    // What is left to reserve against what is free, BEFORE anything is
    // reserved: a set that cannot fit gives the same "not enough space" error
    // the first ENOSPC would, without pinning the files that would have fit.
    // `skip` is asked once per file, here.
    let todo: Vec<&(PathBuf, u64)> = plan.iter().filter(|(rel, _)| !skip(rel)).collect();
    let needed = todo.iter().fold(0u64, |n, (rel, len)| {
        n.saturating_add(still_to_reserve(&save_path.join(rel), *len))
    });
    if needed > 0 {
        if let Some(free) = free_bytes_near(save_path) {
            if needed > free {
                return Err(format!(
                    "not enough space to reserve {:?} ({} bytes): {} bytes free",
                    save_path, needed, free
                ));
            }
        }
    }
    for (rel, len) in todo {
        let full = save_path.join(rel);
        create_parent(&full)?;
        let file = get_or_open_rw(&full).map_err(|e| format!("open write {:?}: {}", full, e))?;
        match reserve(&file, *len) {
            Ok(()) => {}
            Err(e) => {
                #[cfg(unix)]
                let code = e.raw_os_error();
                #[cfg(not(unix))]
                let code: Option<i32> = e.raw_os_error();
                #[cfg(target_os = "linux")]
                {
                    if matches!(code, Some(libc::EOPNOTSUPP) | Some(libc::ENOSYS)) {
                        if !PREALLOC_UNSUPPORTED_WARNED.swap(true, Ordering::Relaxed) {
                            tracing::warn!(
                                path = %full.display(),
                                "preallocate: this file system does not support reserving space \
                                 (fallocate); files are written as they come, nothing is reserved"
                            );
                        }
                        // The same file system answers the same for the rest.
                        return Ok(());
                    }
                    if code == Some(libc::ENOSPC) {
                        return Err(format!(
                            "not enough space to reserve {:?} ({} bytes): {}",
                            full, len, e
                        ));
                    }
                }
                #[cfg(windows)]
                {
                    use windows_sys::Win32::Foundation::{
                        ERROR_DISK_FULL, ERROR_HANDLE_DISK_FULL, ERROR_INVALID_FUNCTION,
                        ERROR_NOT_SUPPORTED,
                    };
                    if matches!(
                        code,
                        Some(c) if c == ERROR_INVALID_FUNCTION as i32 || c == ERROR_NOT_SUPPORTED as i32
                    ) {
                        if !PREALLOC_UNSUPPORTED_WARNED.swap(true, Ordering::Relaxed) {
                            tracing::warn!(
                                path = %full.display(),
                                "preallocate: this file system does not support reserving space \
                                 (growing the file); files are written as they come, nothing is reserved"
                            );
                        }
                        return Ok(());
                    }
                    if matches!(
                        code,
                        Some(c) if c == ERROR_DISK_FULL as i32 || c == ERROR_HANDLE_DISK_FULL as i32
                    ) {
                        return Err(format!(
                            "not enough space to reserve {:?} ({} bytes): {}",
                            full, len, e
                        ));
                    }
                }
                let _ = code;
                return Err(format!("reserve {:?} ({} bytes): {}", full, len, e));
            }
        }
    }
    Ok(())
}

use bytes::Bytes;
use lru::LruCache;
use std::num::NonZeroUsize;

use crate::torrent::meta::TorrentState;
use crate::torrent::piece_bytes::PieceBytes;

pub mod readcache;
pub use readcache::ReadCache;
use readcache::{Part, SLICE};

/// Evict cached File handles for these paths so the underlying `Arc<File>` is
/// dropped and the kernel reclaims the blocks of a just-unlinked file.
/// `remove_torrent` unlinks files but, without this, the cached fd pins the
/// inode (and its disk blocks) alive until LRU eviction — a space leak that
/// fills /race under drain churn (10 000 entries: a drain unlinks far fewer
/// before the LRU gets round to them).
pub fn evict_fds(paths: &[PathBuf]) {
    let _ = evict_fds_timed(paths);
}

/// `evict_fds`, returning (time waiting for the fd cache lock, time holding
/// it). The cache is process-wide and every piece read goes through it, so a
/// slow removal can be queued here behind the serve path.
pub fn evict_fds_timed(paths: &[PathBuf]) -> (std::time::Duration, std::time::Duration) {
    let asked = std::time::Instant::now();
    let mut cache = fd_cache().lock();
    let got = std::time::Instant::now();
    for p in paths {
        cache.pop(p);
    }
    drop(cache);
    (got - asked, got.elapsed())
}

/// `File::sync_data`, with a seam for tests: a disk that refuses to flush
/// cannot be had from a unit test, so a path can be told to fail here.
#[cfg(not(test))]
fn sync_data(file: &File, _path: &std::path::Path) -> std::io::Result<()> {
    file.sync_data()
}

#[cfg(test)]
fn sync_data(file: &File, path: &std::path::Path) -> std::io::Result<()> {
    if sync_failures().lock().contains(path) {
        return Err(std::io::Error::from_raw_os_error(5));
    }
    file.sync_data()
}

#[cfg(test)]
fn sync_failures() -> &'static Mutex<std::collections::HashSet<PathBuf>> {
    static F: OnceLock<Mutex<std::collections::HashSet<PathBuf>>> = OnceLock::new();
    F.get_or_init(|| Mutex::new(std::collections::HashSet::new()))
}

/// Make every later sync of `path` fail with EIO.
#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn fail_sync_of(path: PathBuf) {
    sync_failures().lock().insert(path);
}

// A one-off shape; naming it would add an alias that nothing else uses.
#[allow(clippy::type_complexity)]
pub struct DiskManager {
    /// What `read_block` answers from: the process's own in production,
    /// shared by every engine (`with_cache`), a private one otherwise.
    cache: Arc<ReadCache>,
    /// Files written and not yet synced, per torrent, with the pieces that
    /// went to each: a file that then fails to sync says which pieces it
    /// takes down with it.
    written: Arc<Mutex<HashMap<[u8; 20], HashMap<PathBuf, Vec<u32>>>>>,
    /// Asked, once per torrent, which of its files other torrents name (paths
    /// below its save path). Set by the host that knows the other torrents;
    /// without it only a hardlink protects a file.
    claim_probe: OnceLock<ClaimProbe>,
    /// `false` while writes wait for the claim probe (`hold_writes_until_probe`);
    /// open (`true`) by default, so a manager nobody holds never waits.
    probe_gate: tokio::sync::watch::Sender<bool>,
    /// When (unix seconds) a held write last said so: one line per
    /// `PROBE_WAIT_LOG` for the whole manager, however many writes wait.
    probe_wait_said: AtomicU64,
    /// Read-aheads under way for this engine (`prefetch_next`), at most
    /// `readcache::PREFETCH_MAX`.
    prefetches: Arc<AtomicUsize>,
}

/// How often a held write says it is still waiting for the claim probe.
const PROBE_WAIT_LOG: std::time::Duration = std::time::Duration::from_secs(30);

/// Whether a line last written at `last` (unix seconds) may be written again
/// at `now`: once per `every`, and only by one of the callers racing for it.
fn once_per(last: &AtomicU64, now: u64, every: u64) -> bool {
    let prev = last.load(Ordering::Relaxed);
    now >= prev.saturating_add(every)
        && last
            .compare_exchange(prev, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
}

/// The files other torrents name, for the torrent with this info hash.
pub type ClaimProbe = Arc<dyn Fn(&[u8; 20]) -> std::collections::HashSet<PathBuf> + Send + Sync>;

/// What a sync pass did: how many files it made durable, and the files that
/// refused, with the pieces written to them since the last good sync.
#[derive(Debug, Default)]
pub struct SyncReport {
    pub synced: usize,
    pub failed: Vec<SyncFailure>,
}

/// A file that would not sync. Its `pieces` are in the page cache at best:
/// nothing vouches for them on disk, and trying again vouches for nothing
/// either (after a failed flush the kernel may drop the dirty pages and
/// report the next one clean).
#[derive(Debug)]
pub struct SyncFailure {
    pub info_hash: [u8; 20],
    pub path: PathBuf,
    pub error: String,
    pub pieces: Vec<u32>,
}

impl DiskManager {
    /// `max_open_files` is not used: descriptors live in the process-wide
    /// cache (`fd_cache`), fixed at 10 000. The per-manager pool this sized
    /// was never read, and a setting that looks like it acts is worse than
    /// none.
    pub fn new(max_open_files: usize) -> Self {
        Self::with_cache(
            max_open_files,
            Arc::new(ReadCache::new(
                readcache::DEFAULT_MB << 20,
                readcache::DEFAULT_SHARDS,
            )),
        )
    }

    /// Serving through `cache`, which other managers may share.
    pub fn with_cache(_max_open_files: usize, cache: Arc<ReadCache>) -> Self {
        Self {
            cache,
            written: Arc::new(Mutex::new(HashMap::new())),
            claim_probe: OnceLock::new(),
            probe_gate: tokio::sync::watch::channel(true).0,
            probe_wait_said: AtomicU64::new(0),
            prefetches: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// The cache `read_block` answers from.
    pub fn read_cache(&self) -> &Arc<ReadCache> {
        &self.cache
    }

    /// Say how to find the files another torrent names. Once; later calls are
    /// ignored.
    pub fn set_claim_probe(&self, probe: ClaimProbe) {
        let _ = self.claim_probe.set(probe);
        self.probe_gate.send_replace(true);
    }

    /// From now on a piece is not written (nor refused: `write_piece` waits)
    /// until `set_claim_probe` has been called. The host that will install a
    /// probe calls this when it builds the engine, so no piece lands in an
    /// existing file in the window before the probe can say who else names it.
    pub fn hold_writes_until_probe(&self) {
        if self.claim_probe.get().is_none() {
            self.probe_gate.send_replace(false);
        }
    }

    /// Returns once writes are allowed. Says so, every `PROBE_WAIT_LOG`, if
    /// the probe is slow to come: a daemon that never installs it is waiting
    /// on purpose, not hung.
    async fn writes_allowed(&self) {
        let mut gate = self.probe_gate.subscribe();
        let mut waited = std::time::Duration::ZERO;
        while !*gate.borrow_and_update() {
            match tokio::time::timeout(PROBE_WAIT_LOG, gate.changed()).await {
                Ok(_) => {}
                Err(_) => {
                    waited += PROBE_WAIT_LOG;
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs());
                    if once_per(&self.probe_wait_said, now, PROBE_WAIT_LOG.as_secs()) {
                        tracing::warn!(
                            "[disk] still holding writes ({}s): the claim probe is not installed yet",
                            waited.as_secs()
                        );
                    }
                }
            }
        }
    }

    /// Make every file written since the last sync durable, and say how many
    /// did, and which did not.
    ///
    /// Called by the resume sweep before it saves the bitfields. SQLite syncs
    /// its own file, not ours: without this, after a power cut the record
    /// could be on disk while the bytes it vouches for were still in the page
    /// cache, and we would serve zeros as verified pieces. Each file is synced
    /// once however many pieces went to it, and the set holds only what was
    /// written since the last sweep; most of it has reached the disk on its own
    /// by then. Blocking: callers run it off the async workers.
    pub fn sync_written(&self) -> SyncReport {
        let all = std::mem::take(&mut *self.written.lock());
        let mut report = SyncReport::default();
        for (ih, files) in all {
            let one = self.sync_files(ih, files);
            report.synced += one.synced;
            report.failed.extend(one.failed);
        }
        report
    }

    /// The torrents that wrote a piece since their last sync: the quick resume
    /// pass reads this instead of walking the catalogue. Takes nothing out.
    pub fn written_torrents(&self) -> Vec<[u8; 20]> {
        self.written.lock().keys().copied().collect()
    }

    /// `sync_written` for one torrent: what its completion record needs.
    pub fn sync_torrent(&self, info_hash: &[u8; 20]) -> SyncReport {
        let files = self.written.lock().remove(info_hash);
        files.map_or_else(SyncReport::default, |f| self.sync_files(*info_hash, f))
    }

    /// A file that fails to sync is NOT put back to be tried again: a second
    /// attempt can succeed with the data gone. It is reported with its pieces
    /// instead, and the caller stops counting them as held before any state
    /// vouching for them is saved.
    fn sync_files(&self, info_hash: [u8; 20], files: HashMap<PathBuf, Vec<u32>>) -> SyncReport {
        let mut report = SyncReport::default();
        for (path, mut pieces) in files {
            let cached = fd_cache().lock().peek(&path).cloned();
            // Never created here: a file deleted since was meant to go.
            let done = match cached {
                Some(f) => sync_data(&f, &path),
                None => match std::fs::OpenOptions::new().write(true).open(&path) {
                    // Judged like any other open: syncing a file the name was
                    // pointed at since would vouch for bytes it does not hold.
                    Ok(f) => match vet_opened(&path, &f) {
                        Ok(()) => sync_data(&f, &path),
                        // Deleted just now, not replaced.
                        Err(_)
                            if std::fs::symlink_metadata(&path)
                                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
                        {
                            continue
                        }
                        Err(e) => Err(e),
                    },
                    Err(_) => continue,
                },
            };
            match done {
                Ok(()) => report.synced += 1,
                Err(e) => {
                    tracing::warn!("[disk] sync {:?}: {}", path, e);
                    pieces.sort_unstable();
                    pieces.dedup();
                    report.failed.push(SyncFailure {
                        info_hash,
                        path,
                        error: e.to_string(),
                        pieces,
                    });
                }
            }
        }
        report
    }

    /// Read a block for a peer's request, through the read cache: the 128 KiB
    /// slice around it is read once and kept a minute (`readcache`), so the
    /// next seven 16 KiB requests of that slice come out of memory. Requests
    /// for a slice that is being read wait on that read rather than start
    /// their own. The answer shares the slice's memory: no copy.
    ///
    /// Of the slice, only the held pieces around the request are read
    /// (`held_span`), and nothing outside the request is ever blamed on the
    /// torrent: when the slice cannot be read, or does not cover the request,
    /// the request is read alone and that read alone is judged.
    pub async fn read_block(
        &self,
        torrent: &TorrentState,
        piece: u32,
        offset: u32,
        length: u32,
    ) -> Result<Bytes, String> {
        let piece_size = torrent.meta.piece_length as u64;
        let abs_start = piece as u64 * piece_size + offset as u64;
        let slice_start = (abs_start / SLICE) * SLICE;
        let at = (abs_start - slice_start) as usize;
        let end = at + length as usize;

        // A request across two slices, or larger than one: read alone.
        if (length as u64) > SLICE || end > SLICE as usize {
            readcache::BYPASS.fetch_add(1, Ordering::Relaxed);
            return read_block_direct(torrent, piece, offset, length).await;
        }

        let key = readcache::Key {
            info_hash: torrent.info_hash,
            copy: torrent.read_copy(),
            start: slice_start,
        };
        let want = abs_start..abs_start + length as u64;
        if want.end > torrent.meta.total_size {
            return Err(format!(
                "request {}..{} past the end {}",
                want.start, want.end, torrent.meta.total_size
            ));
        }
        if let Some(part) = self.cache.get(&key) {
            if let Some(block) = part.cut(at, end) {
                readcache::HIT.fetch_add(1, Ordering::Relaxed);
                return Ok(block);
            }
            // Read around other held pieces, a gap away. Not read over: two
            // runs of one slice would push each other out at every request.
            readcache::BYPASS.fetch_add(1, Ordering::Relaxed);
            return read_block_direct(torrent, piece, offset, length).await;
        }

        let guard = self.cache.flight(key);
        let mut ran = false;
        let read = guard
            .flight
            .get_or_init(|| {
                ran = true;
                readcache::MISS.fetch_add(1, Ordering::Relaxed);
                read_slice(&self.cache, torrent, key, want.clone(), false)
            })
            .await
            .clone();
        drop(guard);
        if !ran {
            readcache::JOINED.fetch_add(1, Ordering::Relaxed);
            self.cache.used(&key);
        }
        match read.ok().and_then(|part| part.cut(at, end)) {
            Some(block) => Ok(block),
            // The slice reaches into sectors, or files, this request may not
            // need (or, joined, was read around another run of pieces): ask
            // for the request alone before blaming anything, and blame only
            // what it spans. Every request waiting on the slice does this for
            // its own part -- there is no slice to share them out of.
            None => read_block_direct(torrent, piece, offset, length).await,
        }
    }

    /// Read the next slice of this piece into the cache, in the background,
    /// for a peer whose request here followed its last one (`Walk::step`):
    /// its next requests then find the slice in memory, or join the read
    /// already under way, rather than each new slice waiting a seek. Called
    /// after `read_block` answered the request, and only then: a block served
    /// by sendfile was in the page cache, where the kernel's own readahead
    /// already works.
    ///
    /// The read is the buffered one `read_block` does, into the read cache,
    /// so on ZFS the bytes still come through the ARC, which is why that
    /// path is taken there (see `path_is_zfs`).
    ///
    /// Skipped when the next slice is past this piece (the peer may want
    /// another piece next), held, already being read, asked for this peer
    /// already, or when the engine has `PREFETCH_MAX` read-aheads under way.
    /// A read-ahead that fails is dropped: the request that wants the slice
    /// reads it, and only then is anything blamed. The handle is for tests.
    pub fn prefetch_next(
        &self,
        walk: &mut readcache::Walk,
        torrent: &Arc<TorrentState>,
        piece: u32,
        offset: u32,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let plen = torrent.meta.piece_length as u64;
        let piece_start = piece as u64 * plen;
        let piece_end = piece_start + torrent.meta.piece_size(piece) as u64;
        let start = ((piece_start + offset as u64) / SLICE + 1) * SLICE;
        if start >= piece_end || walk.asked == Some(start) {
            return None;
        }
        let slot = PrefetchSlot::take(&self.prefetches)?;
        walk.asked = Some(start);
        let key = readcache::Key {
            info_hash: torrent.info_hash,
            copy: torrent.read_copy(),
            start,
        };
        let flight = self.cache.begin_prefetch(key)?;
        let cache = self.cache.clone();
        let torrent = torrent.clone();
        Some(tokio::spawn(async move {
            let _slot = slot;
            let guard = cache.adopt(key, flight);
            let _ = guard
                .flight
                .get_or_init(|| {
                    readcache::PREFETCH_ISSUED.fetch_add(1, Ordering::Relaxed);
                    read_slice(&cache, &torrent, key, start..start + 1, true)
                })
                .await;
        }))
    }

    /// Write a complete piece to disk and verify SHA1.
    pub async fn write_piece(
        &self,
        torrent: &Arc<TorrentState>,
        piece: u32,
        data: impl Into<PieceBytes>,
    ) -> Result<bool, String> {
        let data: PieceBytes = data.into();
        // Before anything below can touch the disk: while the host has not said
        // how to find the files other torrents name, an existing file cannot
        // be told from the torrent's own.
        self.writes_allowed().await;
        // A seed-only torrent never writes its data: no file, no directory, no
        // preallocation, before anything below can touch the disk.
        if torrent.is_seed_only() {
            return Err(format!(
                "{} is seed-only; refusing to write piece {}",
                torrent.info_hash_hex(),
                piece
            ));
        }
        // Invalidate cached read blocks overlapping this piece
        let piece_size = torrent.meta.piece_length as u64;
        let piece_start = piece as u64 * piece_size;
        let piece_end = piece_start + data.len() as u64;
        let first_block = (piece_start / SLICE) * SLICE;
        let copy = torrent.read_copy();
        self.cache
            .invalidate(torrent.info_hash, copy, first_block, piece_end);

        let ops = torrent.meta.map_block(piece, 0, data.len() as u32);
        let save_path = torrent.save_path.read().clone();
        let (prealloc, prealloc_print) = prealloc_plan(torrent, &save_path);
        let prealloc_planned = !prealloc.is_empty();
        let written = self.written.clone();
        let info_hash = torrent.info_hash;

        // A piece we cannot check is a piece we refuse, not one we accept.
        let check = match torrent.piece_check(piece) {
            Some(c) => c,
            None => {
                return Err(format!(
                    "no piece hashes for {}; refusing to accept piece {}",
                    torrent.info_hash_hex(),
                    piece
                ))
            }
        };

        // The first write into a file whose date is known: hashed before the
        // date is given up, since a false piece writes nothing. Only this one
        // is hashed twice.
        let (check, data) = if torrent.proofs.dated(&torrent.meta, piece).is_empty() {
            (check, data)
        } else {
            let (check, data, good) = tokio::task::spawn_blocking(move || {
                let good = check.matches_bytes(&data);
                (check, data, good)
            })
            .await
            .map_err(|e| format!("spawn_blocking: {}", e))?;
            if !good {
                return Ok(false);
            }
            crate::torrent::proof::before_write(torrent, piece).await;
            (check, data)
        };

        let guard = torrent.guarded();
        let verdicts = torrent.write_verdicts();
        let probe = self.claim_probe.get().cloned();
        // The free links this piece touches (see `FreeLinks`), with the
        // pieces of each: nearly always none, and then nothing below changes.
        let free = torrent.free_links();
        let plen = torrent.meta.piece_length as u64;
        let free_spans: Vec<(PathBuf, u64, u64)> = match &free {
            None => Vec::new(),
            Some(free) => {
                let f = free.lock();
                if f.linked.is_empty() && f.undone.is_empty() {
                    Vec::new()
                } else {
                    ops.iter()
                        .filter(|op| {
                            !op.pad && (f.linked.contains(&op.path) || f.undone.contains(&op.path))
                        })
                        .filter_map(|op| {
                            file_span(&torrent.meta, &op.path).map(|(o, l)| (op.path.clone(), o, l))
                        })
                        .collect()
                }
            }
        };
        let picker = torrent.picker.get().cloned();
        let (free_task, spans_task) = (free.clone(), free_spans.clone());
        let lane_path = save_path.clone();
        let owner = torrent.clone();
        let outcome = write_on_volume(&lane_path, move || {
            if !check.matches_bytes(&data) {
                return Ok(false);
            }
            // Asked here, once the turn has come: the wait for it can be long,
            // and a write that starts after the torrent was removed creates
            // again the files just deleted.
            let left =
                || owner.is_removed.load(Ordering::Relaxed) || *owner.save_path.read() != save_path;
            if left() {
                return Err(LEFT.to_string());
            }
            // A piece over a free link is written by one task at a time, from
            // the comparison to the last byte: two edge pieces of the same
            // file must not both decide on the linked file, nor one compare
            // with it while the other replaces it.
            let mut free_now = free_task
                .as_ref()
                .filter(|_| !spans_task.is_empty())
                .map(|f| f.lock());
            let mut give_up: Vec<PathBuf> = Vec::new();
            // Before a byte goes down: the ranges that fall in a file this
            // torrent must not write into (another torrent names it, or it has
            // another hardlink) are read back. Identical bytes need no write
            // and get none; one that differs refuses the whole piece, so a
            // piece never lands half in a guarded file and half beside it.
            let mut same = vec![false; ops.len()];
            {
                let mut at = 0usize;
                for (i, op) in ops.iter().enumerate() {
                    let len = op.length as usize;
                    // A free link given up already: the file under that name
                    // is the torrent's own download, guarded only as any file
                    // it created (another name appearing, another torrent).
                    let undone = free_now
                        .as_ref()
                        .is_some_and(|f| f.undone.contains(&op.path));
                    // Whatever the process remembers: a torrent resumed after
                    // a restart has no guard, and a file that was already
                    // shared with a library when the torrent started writing
                    // is shared all the same.
                    if !op.pad
                        && ((!undone && guard.contains(&op.path))
                            || must_compare(&verdicts, &probe, &info_hash, &save_path, &op.path))
                    {
                        let full_path = save_path.join(&op.path);
                        match holds_bytes(&full_path, op.file_offset, &data, at..at + len) {
                            Ok(Some(true)) => same[i] = true,
                            // Not there: creating it overwrites nothing.
                            Ok(None) => {}
                            // A free file the proof linked in: the piece is
                            // right (hashed above), so the file is not this
                            // torrent's after all. Given up below, once the
                            // rest of the piece is known to be writable.
                            Ok(Some(false))
                                if !undone
                                    && free_now.as_ref().is_some_and(|f| {
                                        f.at == save_path && f.linked.contains(&op.path)
                                    }) =>
                            {
                                give_up.push(op.path.clone());
                            }
                            Ok(Some(false)) => {
                                return Err(format!(
                                    "{REFUSED} {}: piece {piece} carries other bytes than the file \
                                     holds, and another torrent or another hardlink names that \
                                     file. It was left untouched",
                                    op.path.display()
                                ))
                            }
                            Err(e) => {
                                let name = op.path.display();
                                return Err(format!("{REFUSED} {name}: cannot read it: {e}"));
                            }
                        }
                    }
                    at += len;
                }
            }
            if let Some(f) = free_now.as_mut() {
                for rel in &give_up {
                    let pieces = spans_task
                        .iter()
                        .find(|(p, _, _)| p == rel)
                        .filter(|(_, _, l)| *l > 0 && plen > 0)
                        .map(|(_, o, l)| {
                            ((o / plen) as u32..=((o + l - 1) / plen) as u32).collect()
                        })
                        .unwrap_or_default();
                    give_up_free_link(
                        f,
                        &verdicts,
                        picker.as_deref(),
                        &save_path,
                        rel,
                        pieces,
                        piece,
                    )?;
                }
            }
            // The first piece of a torrent in this process reserves ALL its
            // wanted files, so a disk too small fails here, not half way. The
            // torrent is marked (in its state, once the piece is down) only
            // after every file is done: after an ENOSPC the next piece tries again. A file wanted later is reserved at
            // the next write (the set's fingerprint moved).
            if !prealloc.is_empty() {
                preallocate(&save_path, &prealloc, |rel| {
                    guard.contains(rel)
                        || must_compare(&verdicts, &probe, &info_hash, &save_path, rel)
                })?;
            }
            let mut data_offset = 0usize;
            for (i, op) in ops.into_iter().enumerate() {
                // Alignment padding: zeros no file holds.
                if op.pad {
                    data_offset += op.length as usize;
                    continue;
                }
                // Already there, byte for byte: the piece counts, the file is
                // not opened for writing.
                if same[i] {
                    data_offset += op.length as usize;
                    continue;
                }
                // `op.path` is below the save path, wherever the file was put.
                let full_path = save_path.join(&op.path);

                // Said as what it is: swallowed, a folder that could not be
                // made (permissions, quota, a file in the way) came back as
                // an open error that no longer named the cause.
                create_parent(&full_path)?;

                // A free link given up: never through a cached handle, which
                // a read may have opened on the linked file before its name
                // went, and which would write into the original.
                let given_up = free_now
                    .as_ref()
                    .is_some_and(|f| f.undone.contains(&op.path));
                let file = if given_up {
                    open_rw_fresh(&full_path)
                } else {
                    get_or_open_rw(&full_path)
                }
                .map_err(|e| format!("open write {:?}: {}", full_path, e))?;

                {
                    let bytes = data_offset..data_offset + op.length as usize;
                    #[cfg(test)]
                    write_stall::wait(&full_path);
                    write_bytes(&file, &data, bytes, op.file_offset)
                        .map_err(|e| format!("pwrite {:?}: {}", full_path, e))?;
                }
                {
                    let mut w = written.lock();
                    let pieces = w
                        .entry(info_hash)
                        .or_default()
                        .entry(full_path)
                        .or_default();
                    if pieces.last() != Some(&piece) {
                        pieces.push(piece);
                    }
                }

                data_offset += op.length as usize;
            }

            // Moved while it was being written: the piece is not where the
            // torrent now looks for it.
            if left() {
                return Err(LEFT.to_string());
            }
            Ok(true)
        })
        .await
        .map_err(|e| format!("spawn_blocking: {}", e))?;
        // Asked again: what was cached since the write began is under this.
        let copy = torrent.read_copy();
        // Hashed above, before it went down: not read again to be sent.
        if matches!(outcome, Ok(true)) {
            torrent.proofs.wrote(&torrent.meta, piece);
        }
        // A piece that went down passed the reservation: remember it, in the
        // state, so only a new state (or a new set of wanted files) redoes it.
        if prealloc_planned && matches!(outcome, Ok(true)) {
            torrent
                .prealloc_print
                .store(prealloc_print, Ordering::Relaxed);
        }
        // A free link given up (or found given up by another piece): its
        // name is no longer under the guard the proof set, and nothing cached
        // of the linked file's bytes may be served for the new one.
        if let Some(free) = free.as_ref().filter(|_| !free_spans.is_empty()) {
            // Once per file, not at every piece: lifting the guard and
            // dropping the whole file from the read cache costs in proportion
            // to the file, and doing it at every piece grew with the square of
            // its size. The file stays in `undone`, so every write into it
            // still opens it fresh (see above): only this cleanup is settled.
            let undone: Vec<(PathBuf, u64, u64)> = {
                let f = free.lock();
                free_spans
                    .iter()
                    .filter(|(p, _, _)| f.undone.contains(p) && !f.settled.contains(p))
                    .cloned()
                    .collect()
            };
            if !undone.is_empty() {
                // The other pieces of the file are gone with its link.
                torrent.wake_sessions();
            }
            for (rel, offset, len) in &undone {
                torrent.unguard_file(rel);
                let from = (offset / SLICE) * SLICE;
                self.cache
                    .invalidate(torrent.info_hash, copy, from, offset + len);
            }
            // Settled only once a piece went down into the new file; a write
            // that failed leaves it to the next piece.
            if matches!(outcome, Ok(true)) && !undone.is_empty() {
                let mut f = free.lock();
                for (rel, _, _) in &undone {
                    if f.settled.insert(rel.clone()) {
                        f.settlements += 1;
                    }
                }
            }
        }
        if let Err(why) = &outcome {
            if why.starts_with(REFUSED) {
                // Not a disk fault to retry three times: the file is not ours
                // to write, and no other peer's copy of the piece changes that.
                torrent.mark_write_error(why);
            }
        }
        // Again once the bytes are down: a read that went to disk while the
        // write was under way may have read the old bytes, and must not leave
        // them cached over the piece just written.
        self.cache
            .bump(torrent.info_hash, copy, first_block, piece_end);
        self.cache
            .invalidate(torrent.info_hash, copy, first_block, piece_end);
        outcome
    }

    /// Resolve a piece block to a single backing file handle + byte offset for
    /// the sendfile serve path. None when the block spans more than one file
    /// (caller falls back to the buffered read+send path).
    pub fn block_file(
        &self,
        torrent: &TorrentState,
        piece: u32,
        offset: u32,
        length: u32,
    ) -> Option<(Arc<File>, u64)> {
        let ops = torrent.meta.map_block(piece, offset, length);
        if ops.len() != 1 {
            return None;
        }
        let op = &ops[0];
        if op.length != length || op.pad {
            return None;
        }
        let save_path = torrent.save_path.read().clone();
        let full_path = save_path.join(&op.path);
        get_or_open(&full_path).ok().map(|f| (f, op.file_offset))
    }
}

/// Whether a piece written into `rel` must be compared with the disk, found out
/// once per file and kept in `verdicts`. A file that is not there is the
/// torrent's own to create: no. A stat that fails for a reason other than
/// "nothing there" says nothing of the kind: compare, and keep no verdict. One
/// that is there is protected when another name points at it (a link count
/// above one) or another torrent names it.
/// A normal download costs one `stat` per file, the first time it is written.
///
/// A link that appears WHILE the torrent downloads (an import hardlinking the
/// incomplete file) is not seen: the verdict was taken at the first piece. That
/// is acceptable, because what the torrent writes into its own file is bytes
/// that matched the piece hash. The hole is for a file that was ALREADY shared
/// when the torrent started writing, and that is what this decides.
///
/// The `stat` follows a link wherever it leads and is not judged: it opens
/// nothing, and its answer only picks which open comes next, the comparison's
/// (`holds_bytes`) or the write's, and both judge the link.
fn must_compare(
    verdicts: &parking_lot::Mutex<crate::torrent::meta::WriteVerdicts>,
    probe: &Option<ClaimProbe>,
    info_hash: &[u8; 20],
    save_path: &std::path::Path,
    rel: &std::path::Path,
) -> bool {
    if let Some(known) = verdicts.lock().files.get(rel).copied() {
        return known;
    }
    // (verdict, whether it may be kept). Nothing here holds the lock: the probe
    // can take a while and every other piece of the torrent asks the same cache.
    let (verdict, keep) = match std::fs::metadata(save_path.join(rel)) {
        // Nothing can be there: the file does not exist, or a folder on its
        // way is a file (the create-folder step says so, with the right words).
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            (false, true)
        }
        // Any other answer (no right to look, a link loop, a failing disk)
        // does not say the file is not there. Compare, as for a file that is:
        // `holds_bytes` reads it, or says it cannot, and the piece is then
        // refused. And keep nothing, so the next piece asks again once the
        // error is gone.
        Err(_) => (true, false),
        Ok(m) if linked_elsewhere(&m) => (true, true),
        Ok(_) => match probe {
            // No way to ask yet (the host installs it after the engines
            // start): "nobody names it" would be a guess, so it is neither
            // believed nor kept -- the next piece asks again.
            None => (false, false),
            Some(probe) => {
                let known = verdicts.lock().claimed.clone();
                let claimed = match known {
                    Some(c) => c,
                    None => {
                        let c = Arc::new(probe(info_hash));
                        verdicts.lock().claimed.get_or_insert(c).clone()
                    }
                };
                (claimed.contains(rel), true)
            }
        },
    };
    if keep {
        verdicts.lock().files.insert(rel.to_path_buf(), verdict);
    }
    verdict
}

#[cfg(unix)]
fn linked_elsewhere(m: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    m.nlink() > 1
}

#[cfg(not(unix))]
fn linked_elsewhere(_m: &std::fs::Metadata) -> bool {
    false
}

/// How a refusal to write into a guarded file starts.
const REFUSED: &str = "refused to overwrite";

/// Where the file `rel` (below the save path) lies in the torrent: (offset,
/// length).
fn file_span(
    meta: &crate::torrent::meta::TorrentMeta,
    rel: &std::path::Path,
) -> Option<(u64, u64)> {
    meta.files
        .iter()
        .enumerate()
        .find(|(i, _)| meta.disk_rel(*i) == rel)
        .map(|(_, f)| (f.offset, f.length))
}

/// Give up the free link `rel` (see `FreeLinks`): a verified piece carries
/// other bytes than it holds, so it is not the torrent's file.
///
/// In this order: every other piece that touches the file stops counting as
/// held (the serve path asks the picker before it reads, so none of them is
/// offered from the file about to go); the cached handle is closed; the
/// torrent's own name for it, below its save path, is removed -- the original
/// name, elsewhere, keeps the inode and its bytes, back to one link; the
/// verdict kept for the file is forgotten, so the file the piece now creates
/// under that name is judged as any file the torrent creates. The piece being
/// written is not cleared: it is about to land in the new file. A name that
/// cannot be removed puts the pieces back and refuses the piece as before.
fn give_up_free_link(
    free: &mut crate::torrent::meta::FreeLinks,
    verdicts: &parking_lot::Mutex<crate::torrent::meta::WriteVerdicts>,
    picker: Option<&std::sync::Mutex<crate::torrent::piece_picker::PiecePicker>>,
    save_path: &std::path::Path,
    rel: &std::path::Path,
    pieces: Vec<u32>,
    piece: u32,
) -> Result<(), String> {
    let pieces: Vec<u32> = pieces.into_iter().filter(|p| *p != piece).collect();
    let mut cleared: Vec<u32> = Vec::new();
    if let Some(picker) = picker {
        let mut p = picker.lock().unwrap_or_else(|e| e.into_inner());
        for x in &pieces {
            if p.has_piece(*x) {
                p.clear_have(*x);
                cleared.push(*x);
            }
        }
    }
    let full_path = save_path.join(rel);
    evict_fds(std::slice::from_ref(&full_path));
    match std::fs::remove_file(&full_path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            if let Some(picker) = picker {
                let mut p = picker.lock().unwrap_or_else(|e| e.into_inner());
                for x in &cleared {
                    p.set_have(*x);
                }
            }
            return Err(format!(
                "{REFUSED} {}: it holds other bytes than the torrent and its link could not be \
                 removed: {e}",
                rel.display()
            ));
        }
    }
    if let Some(picker) = picker {
        // The caller wakes the sessions once the write is over.
        picker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .note_lost(&cleared);
    }
    verdicts.lock().files.remove(rel);
    free.linked.remove(rel);
    free.undone.insert(rel.to_path_buf());
    tracing::warn!(
        file = %full_path.display(),
        piece,
        pieces_missing_again = cleared.len(),
        "path claim: a file reused from the disk holds other bytes than piece {piece}; its link \
         is removed (the original is left as it was) and it is downloaded on its own"
    );
    Ok(())
}

/// Whether the file at `path` holds exactly `range` of `piece` from `offset`: `None` when
/// there is no such file, `Some(false)` when it is shorter than that or any
/// byte differs. Reads through a handle of its own, read-only: never the cached
/// one, which may be on a file replaced since.
fn holds_bytes(
    path: &std::path::Path,
    offset: u64,
    piece: &PieceBytes,
    range: Range<usize>,
) -> std::io::Result<Option<bool>> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    // Judged as any data file opened: the answer tells what the file holds, so
    // it must not be given about one the torrent may not reach.
    vet_opened(path, &file)?;
    let len = range.len();
    let mut buf = vec![0u8; len.min(1 << 20)];
    let mut done = 0usize;
    while done < len {
        let n = (len - done).min(buf.len());
        match pread_exact(&file, &mut buf[..n], offset + done as u64) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(Some(false)),
            Err(e) => return Err(e),
        }
        let mut read = &buf[..n];
        for want in piece.parts(range.start + done..range.start + done + n) {
            let (head, tail) = read.split_at(want.len());
            if head != want {
                return Ok(Some(false));
            }
            read = tail;
        }
        done += n;
    }
    Ok(Some(true))
}

/// Stream a piece block straight from the page cache to a plaintext TCP peer
/// via `sendfile(2)`, skipping the userspace copies (read cache -> Bytes ->
/// codec buffer -> kernel) the buffered path pays. Writes the 13-byte piece
/// header first, then splices the body.
///
/// `Ok(true)` = whole block served; `Ok(false)` = declined without touching
/// the wire (non-unix); `Err` = failed after the header went out, so the
/// stream is mid-message and the caller MUST drop the peer.
/// True if `path` lives on a ZFS filesystem (statfs magic). Serving from ZFS
/// goes through the buffered read()+cache path so blocks flow through the ARC:
/// sendfile/splice bypass the ARC on ZoL, so a zero-copy serve would dump the
/// served hot-set into dumb page-cache LRU and starve the ARC. Non-ZFS backends
/// (e.g. NVMe/XFS) keep the zero-copy fast path (CPU-bound, ARC irrelevant).
#[cfg(unix)]
pub fn path_is_zfs(path: &std::path::Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let c = match std::ffi::CString::new(path.as_os_str().as_bytes()) {
        Ok(c) => c,
        Err(_) => return false,
    };
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return false;
    }
    st.f_type as u64 == ZFS_SUPER_MAGIC
}
#[cfg(not(unix))]
pub fn path_is_zfs(_path: &std::path::Path) -> bool {
    false
}

/// Whether a block is in the page cache, asked without blocking: preadv2 with
/// RWF_NOWAIT of one byte, on the block's first page and on its last. True ->
/// safe to sendfile from the reactor. Cold -> the caller takes the buffered
/// path, whose read runs on the blocking pool.
///
/// The first page alone was asked before. A block whose tail was not cached
/// passed, and sendfile then waited on the disk inside an async worker,
/// stalling every peer on that worker. The middle pages are not asked: a
/// 16 KiB block is four pages, readahead brings them in order, and a block
/// with both ends cached and a hole between them is not worth a syscall per
/// page on every request.
#[cfg(unix)]
pub fn is_block_resident(file: &File, offset: u64, len: u64) -> bool {
    let last = offset.saturating_add(len.max(1) - 1);
    page_resident(file, offset) && (last / PAGE == offset / PAGE || page_resident(file, last))
}

/// The smallest page size Linux runs with. On a kernel with larger pages two
/// offsets this calls apart may share a page: the probe is then asked twice,
/// never skipped.
#[cfg(unix)]
const PAGE: u64 = 4096;

#[cfg(unix)]
fn page_resident(file: &File, offset: u64) -> bool {
    use std::os::unix::io::AsRawFd;
    let mut b = [0u8; 1];
    let iov = libc::iovec {
        iov_base: b.as_mut_ptr() as *mut libc::c_void,
        iov_len: 1,
    };
    let Ok(at) = libc::off_t::try_from(offset) else {
        return false;
    };
    // RWF_NOWAIT (0x8): returns EAGAIN instead of blocking if not in page cache.
    // SAFETY: a valid open descriptor, and one iovec over `b`, a live 1-byte
    // buffer the call may write into.
    let n = unsafe { libc::preadv2(file.as_raw_fd(), &iov, 1, at, 0x8) };
    n == 1
}

#[cfg(not(unix))]
pub fn is_block_resident(_file: &File, _offset: u64, _len: u64) -> bool {
    false
}

#[cfg(unix)]
pub async fn serve_block_sendfile(
    sock: &tokio::net::TcpStream,
    file: &File,
    offset: u64,
    index: u32,
    begin: u32,
    len: usize,
) -> std::io::Result<bool> {
    use std::os::unix::io::AsRawFd;
    use tokio::io::Interest;

    let mut header = [0u8; 13];
    header[0..4].copy_from_slice(&((9 + len) as u32).to_be_bytes());
    header[4] = 7; // MSG_PIECE
    header[5..9].copy_from_slice(&index.to_be_bytes());
    header[9..13].copy_from_slice(&begin.to_be_bytes());

    let mut hoff = 0usize;
    while hoff < header.len() {
        sock.writable().await?;
        match sock.try_io(Interest::WRITABLE, || {
            let n = unsafe {
                libc::send(
                    sock.as_raw_fd(),
                    header[hoff..].as_ptr() as *const libc::c_void,
                    header.len() - hoff,
                    // The body follows at once: without MSG_MORE, TCP_NODELAY
                    // sends these 13 bytes as a packet of their own.
                    libc::MSG_NOSIGNAL | libc::MSG_MORE,
                )
            };
            if n < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(n as usize)
            }
        }) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "send header 0",
                ))
            }
            Ok(n) => hoff += n,
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(e) => return Err(e),
        }
    }

    let file_fd = file.as_raw_fd();
    let mut off = offset as libc::off_t;
    let mut remaining = len;
    while remaining > 0 {
        sock.writable().await?;
        match sock.try_io(Interest::WRITABLE, || {
            let n = unsafe { libc::sendfile(sock.as_raw_fd(), file_fd, &mut off, remaining) };
            if n < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(n as usize)
            }
        }) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "sendfile 0",
                ))
            }
            Ok(n) => remaining -= n,
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

#[cfg(not(unix))]
pub async fn serve_block_sendfile(
    _sock: &tokio::net::TcpStream,
    _file: &File,
    _offset: u64,
    _index: u32,
    _begin: u32,
    _len: usize,
) -> std::io::Result<bool> {
    Ok(false)
}

/// One of an engine's `PREFETCH_MAX` read-ahead places, given back when
/// the read-ahead ends, however it ends.
struct PrefetchSlot(Arc<AtomicUsize>);

impl PrefetchSlot {
    fn take(count: &Arc<AtomicUsize>) -> Option<Self> {
        // A bound, not a hand-off: nothing is published through it. Taken,
        // then given back when it went over.
        let slot = PrefetchSlot(count.clone());
        (count.fetch_add(1, Ordering::Relaxed) < readcache::PREFETCH_MAX).then_some(slot)
    }
}

impl Drop for PrefetchSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The part of `slice` to read for a request of the bytes `want`: the pieces
/// `want` touches, and the held ones on either side up to the first piece not
/// held. What the disk has where a piece is not held is nobody's data yet: its
/// file may not exist, and its bytes must not wait in the read cache for the
/// piece to become held. No picker is a torrent held whole.
fn held_span(torrent: &TorrentState, slice: Range<u64>, want: Range<u64>) -> Range<u64> {
    let Some(picker) = torrent.picker.get() else {
        return slice;
    };
    let plen = torrent.meta.piece_length as u64;
    let mut first = want.start / plen;
    let mut last = want.end.saturating_sub(1).max(want.start) / plen;
    let p = picker.lock().unwrap();
    // Lossless casts: pieces inside the torrent, numbered by a u32.
    while first * plen > slice.start && p.has_piece((first - 1) as u32) {
        first -= 1;
    }
    while (last + 1) * plen < slice.end && p.has_piece((last + 1) as u32) {
        last += 1;
    }
    (first * plen).max(slice.start)..((last + 1) * plen).min(slice.end)
}

/// One slice from disk, or the part of it held around `want` (`held_span`),
/// kept unless a write went by while it was read.
/// `prefetched`: read ahead, not asked for (see `prefetch_next`).
async fn read_slice(
    cache: &ReadCache,
    torrent: &TorrentState,
    key: readcache::Key,
    want: Range<u64>,
    prefetched: bool,
) -> Result<Part, ReadFailure> {
    // Before the look at what is held: a piece becomes held after its write
    // is over, so a slice read here with it holds what was written.
    let seen = cache.generation(&key);
    let piece_size = torrent.meta.piece_length as u64;
    let slice_end = (key.start + SLICE).min(torrent.meta.total_size);
    let span = held_span(torrent, key.start..slice_end, want);
    // A slice past the end must not wrap the subtraction into a huge read.
    let Some(len) = span.end.checked_sub(span.start) else {
        return Err(ReadFailure {
            missing: false,
            unreadable: false,
            msg: format!("slice start {} past end {}", key.start, slice_end),
        });
    };
    // Lossless: the span is inside the torrent, so its piece is one of the
    // torrent's (a u32 on the wire), its offset is below a piece length
    // (a u32 in the metainfo) and `len` is at most SLICE.
    let piece = (span.start / piece_size) as u32;
    let in_piece = (span.start % piece_size) as u32;
    let part = Part {
        from: (span.start - key.start) as usize,
        data: read_range(torrent, piece, in_piece, len as u32).await?,
    };
    if !cache.keep(key, part.clone(), seen, prefetched) && prefetched {
        readcache::PREFETCH_WASTED.fetch_add(1, Ordering::Relaxed);
    }
    Ok(part)
}

async fn read_block_direct(
    torrent: &TorrentState,
    piece: u32,
    offset: u32,
    length: u32,
) -> Result<Bytes, String> {
    read_range(torrent, piece, offset, length)
        .await
        .map_err(|e| give_up_on(torrent, piece, offset, length, e))
}

/// Why a read for a peer failed.
#[derive(Clone, Debug)]
struct ReadFailure {
    /// A backing file is gone (ENOENT): the data is gone for good.
    missing: bool,
    /// The file is there and the read itself failed (EIO, a short file): what
    /// it holds there cannot be trusted or served.
    unreadable: bool,
    msg: String,
}

/// What a failed read does to the torrent. ENOENT parks it once (the serve
/// path then rejects upstream and stops getting here at all). An unreadable
/// range takes the pieces it spans out of what we hold -- they are not offered
/// or served again, and a recheck brings them back -- and the torrent's error
/// says so. EMFILE and the like are transient and must NOT drag a healthy
/// torrent down with them.
fn give_up_on(
    torrent: &TorrentState,
    piece: u32,
    offset: u32,
    length: u32,
    e: ReadFailure,
) -> String {
    if e.missing {
        torrent.mark_error(&e.msg);
    } else if e.unreadable {
        let plen = torrent.meta.piece_length as u64;
        let start = piece as u64 * plen + offset as u64;
        let last = (start + (length as u64).max(1) - 1) / plen;
        let pieces: Vec<u32> = (start / plen..=last).map(|p| p as u32).collect();
        torrent.retract_pieces(
            &pieces,
            &format!(
                "unreadable on disk, piece {} no longer counted as held: {}. Check the disk, \
                 then recheck this torrent",
                pieces
                    .iter()
                    .map(|p| p.to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
                e.msg
            ),
        );
    }
    e.msg
}

async fn read_range(
    torrent: &TorrentState,
    piece: u32,
    offset: u32,
    length: u32,
) -> Result<Bytes, ReadFailure> {
    let ops = torrent.meta.map_block(piece, offset, length);
    let save_path = torrent.save_path.read().clone();
    // `op.path` is below the save path: save_path/<name>/<file-path> for a
    // multi-file torrent (`files` key, even with one entry), save_path/<name>
    // for a single-file one, or wherever the file was renamed to.
    let lane_path = save_path.clone();
    on_volume(&lane_path, move || {
        let mut result = Vec::with_capacity(length as usize);

        for op in ops {
            if op.pad {
                result.resize(result.len() + op.length as usize, 0);
                continue;
            }
            let full_path = save_path.join(&op.path);

            // Keep the ErrorKind. ENOENT means the data is gone for good and
            // the torrent has to be parked; EMFILE or EIO are transient and
            // must NOT drag a healthy torrent down with them.
            let file = get_or_open(&full_path).map_err(|e| ReadFailure {
                missing: e.kind() == std::io::ErrorKind::NotFound,
                unreadable: false,
                msg: format!("open {:?}: {}", full_path, e),
            })?;

            // Read straight into `result`. A `vec![0; n]` per read was copied
            // here afterwards, and jemalloc zeroes a recycled block that size
            // with madvise: page faults and a TLB flush for every slice.
            let at = result.len();
            result.resize(at + op.length as usize, 0);

            serve_read(&file, &full_path, &mut result[at..], op.file_offset).map_err(|e| {
                ReadFailure {
                    missing: false,
                    unreadable: true,
                    msg: match classify_io(e) {
                        PieceRead::Unreadable(why) => format!("pread {:?}: {}", full_path, why),
                        _ => format!("pread {:?}: the file ends early", full_path),
                    },
                }
            })?;
        }

        Ok::<Bytes, ReadFailure>(Bytes::from(result))
    })
    .await
    .map_err(|e| ReadFailure {
        missing: false,
        unreadable: false,
        msg: format!("spawn_blocking: {}", e),
    })?
}

/// `pread_exact` for the serve path, with a seam for tests: unreadable sectors
/// cannot be had from a unit test, so a path can be told to fail here.
#[cfg(not(test))]
fn serve_read(
    file: &File,
    _path: &std::path::Path,
    buf: &mut [u8],
    offset: u64,
) -> std::io::Result<()> {
    pread_exact(file, buf, offset)
}

#[cfg(test)]
fn serve_read(
    file: &File,
    path: &std::path::Path,
    buf: &mut [u8],
    offset: u64,
) -> std::io::Result<()> {
    *served_reads().lock().entry(path.to_path_buf()).or_default() += 1;
    if read_failures().lock().contains(path) {
        return Err(std::io::Error::from_raw_os_error(5));
    }
    pread_exact(file, buf, offset)
}

/// How many served reads went to each path's disk.
#[cfg(test)]
fn served_reads() -> &'static Mutex<HashMap<PathBuf, usize>> {
    static R: OnceLock<Mutex<HashMap<PathBuf, usize>>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(test)]
fn read_failures() -> &'static Mutex<std::collections::HashSet<PathBuf>> {
    static F: OnceLock<Mutex<std::collections::HashSet<PathBuf>>> = OnceLock::new();
    F.get_or_init(|| Mutex::new(std::collections::HashSet::new()))
}

/// Make every later served read of `path` fail with EIO.
#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn fail_read_of(path: PathBuf) {
    read_failures().lock().insert(path);
}

// Cross-platform positional file I/O. Unix uses pread/pwrite (FileExt);
// Windows uses seek_read/seek_write (looped to match all/exact semantics).
#[cfg(unix)]
fn write_bytes(
    file: &std::fs::File,
    piece: &PieceBytes,
    range: Range<usize>,
    offset: u64,
) -> std::io::Result<()> {
    let step = if range.len() as u64 > WRITE_STEP && file_is_zfs(file) {
        ZFS_WRITE_STEP
    } else {
        WRITE_STEP
    };
    in_write_steps(range, offset, step, |part, at| {
        let mut slices: Vec<_> = piece.parts(part).map(std::io::IoSlice::new).collect();
        write_slices(file, &mut slices, at)
    })
}

/// Write all of `slices`, one after the other, from `offset`.
#[cfg(unix)]
fn write_slices(
    file: &std::fs::File,
    mut slices: &mut [std::io::IoSlice<'_>],
    mut offset: u64,
) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;
    while !slices.is_empty() {
        // The most one call takes, on every system.
        let count = slices.len().min(1024) as libc::c_int;
        // SAFETY: `IoSlice` has the layout of `iovec`, `count` of them are
        // there, and what they point to is borrowed for the call.
        let n = unsafe {
            libc::pwritev(
                file.as_raw_fd(),
                slices.as_ptr().cast(),
                count,
                offset as libc::off_t,
            )
        };
        match n {
            0 => return Err(std::io::ErrorKind::WriteZero.into()),
            1.. => {
                std::io::IoSlice::advance_slices(&mut slices, n as usize);
                offset += n as u64;
            }
            _ => {
                let e = std::io::Error::last_os_error();
                if e.kind() != std::io::ErrorKind::Interrupted {
                    return Err(e);
                }
            }
        }
    }
    Ok(())
}

/// Most bytes handed to the kernel in one write.
///
/// A page cache with large folios (XFS, ext4) looks for one contiguous run of
/// memory as long as the write. On a host whose free memory is in small
/// pieces, a whole piece per write made it compact memory for each one: most
/// of the CPU of a download, and over half its speed. Runs of 128 KiB are
/// still found there.
#[cfg(unix)]
const WRITE_STEP: u64 = 128 << 10;

/// The same for ZFS, which has no folios to find: a record rewritten in parts
/// is first read back from the disk when it is not cached, so no part ends
/// inside one of up to 8 MiB.
#[cfg(unix)]
const ZFS_WRITE_STEP: u64 = 8 << 20;

/// Hand `range` to `write` in parts that end on multiples of `step` in the
/// file, so that no part straddles two folios.
fn in_write_steps(
    mut range: Range<usize>,
    mut offset: u64,
    step: u64,
    mut write: impl FnMut(Range<usize>, u64) -> std::io::Result<()>,
) -> std::io::Result<()> {
    while !range.is_empty() {
        let n = (step - offset % step).min(range.len() as u64);
        let next = range.start + n as usize;
        write(range.start..next, offset)?;
        range.start = next;
        offset += n;
    }
    Ok(())
}

#[cfg(unix)]
fn file_is_zfs(file: &std::fs::File) -> bool {
    use std::os::unix::io::AsRawFd;
    // SAFETY: a zeroed `statfs` is a valid out-parameter and the fd is open.
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::fstatfs(file.as_raw_fd(), &mut st) }) == 0
        && st.f_type as u64 == ZFS_SUPER_MAGIC
}
#[cfg(unix)]
const ZFS_SUPER_MAGIC: u64 = 0x2fc12fc1;

#[cfg(all(test, unix))]
mod write_step_tests {
    use super::*;

    /// A piece goes down in parts of 128 KiB at most, cut on the file's own
    /// boundaries wherever the piece starts, and none of it is lost.
    #[test]
    fn a_large_write_is_cut_on_the_files_boundaries() {
        let data: Vec<u8> = (0..(1usize << 20) + 777).map(|i| (i % 251) as u8).collect();
        for start in [0u64, 5, WRITE_STEP - 1, 3 * WRITE_STEP + 4096] {
            let (mut next, mut got) = (start, Vec::new());
            in_write_steps(0..data.len(), start, WRITE_STEP, |part, at| {
                let part = &data[part];
                assert_eq!(at, next, "no gap, no overlap");
                assert!(part.len() as u64 <= WRITE_STEP);
                assert_eq!(at / WRITE_STEP, (at + part.len() as u64 - 1) / WRITE_STEP);
                next = at + part.len() as u64;
                got.extend_from_slice(part);
                Ok(())
            })
            .unwrap();
            assert!(got == data, "every byte, in order");
        }
    }

    /// The first part refused ends the write with its error.
    #[test]
    fn a_refused_part_ends_the_write() {
        let mut asked = 0;
        let r = in_write_steps(0..1 << 20, 0, WRITE_STEP, |_, _| {
            asked += 1;
            Err(std::io::Error::from_raw_os_error(libc::ENOSPC))
        });
        assert_eq!(r.unwrap_err().raw_os_error(), Some(libc::ENOSPC));
        assert_eq!(asked, 1);
    }

    /// A part of a piece, whatever its blocks and wherever it goes in the
    /// file, is written byte for byte, and nothing around it.
    #[test]
    fn a_piece_in_blocks_is_written_as_it_is() {
        let path = std::env::temp_dir().join(format!("write-bytes-{}", std::process::id()));
        let data: Vec<u8> = (0..(3usize << 20) + 777).map(|i| (i % 251) as u8).collect();
        // Blocks of 512 bytes: more slices than one call takes.
        for (block, step) in [
            (512, 8 << 20),
            (16384, WRITE_STEP),
            (data.len(), WRITE_STEP),
        ] {
            let piece = PieceBytes::new(data.chunks(block).map(Box::from).collect());
            for (range, at) in [(0..data.len(), 0), (5..data.len() - 9, 70_001), (7..7, 3)] {
                std::fs::write(&path, vec![0xFFu8; data.len() + 80_000]).unwrap();
                let file = File::options().write(true).open(&path).unwrap();
                write_bytes(&file, &piece, range.clone(), at as u64).unwrap();
                in_write_steps(range.clone(), at as u64, step, |part, at| {
                    let mut s: Vec<_> = piece.parts(part).map(std::io::IoSlice::new).collect();
                    write_slices(&file, &mut s, at)
                })
                .unwrap();
                let mut want = vec![0xFFu8; data.len() + 80_000];
                want[at..at + range.len()].copy_from_slice(&data[range]);
                assert!(std::fs::read(&path).unwrap() == want, "{block} at {at}");
            }
        }
        std::fs::remove_file(&path).unwrap();
    }

    /// A write the system refuses is an error, not a short piece.
    #[test]
    fn a_write_into_a_file_open_for_reading_fails() {
        let file = File::open(std::env::current_exe().unwrap()).unwrap();
        let e = write_bytes(&file, &vec![1; 100].into(), 0..100, 0).unwrap_err();
        assert_eq!(e.raw_os_error(), Some(libc::EBADF));
    }
}
#[cfg(windows)]
fn write_bytes(
    file: &std::fs::File,
    piece: &PieceBytes,
    range: Range<usize>,
    offset: u64,
) -> std::io::Result<()> {
    // No call here writes several slices at a place: joined 1 MiB at a time.
    let mut buf = Vec::with_capacity(range.len().min(1 << 20));
    in_write_steps(range, offset, 1 << 20, |part, at| {
        buf.clear();
        piece.parts(part).for_each(|p| buf.extend_from_slice(p));
        pwrite_all(file, &buf, at)
    })
}
#[cfg(windows)]
fn pwrite_all(file: &std::fs::File, buf: &[u8], offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    let mut written = 0usize;
    while written < buf.len() {
        let n = file.seek_write(&buf[written..], offset + written as u64)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "seek_write returned 0",
            ));
        }
        written += n;
    }
    Ok(())
}
#[cfg(unix)]
fn pread_exact(file: &std::fs::File, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.read_exact_at(buf, offset)
}
#[cfg(windows)]
fn pread_exact(file: &std::fs::File, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    let mut read = 0usize;
    while read < buf.len() {
        let n = file.seek_read(&mut buf[read..], offset + read as u64)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "seek_read returned 0",
            ));
        }
        read += n;
    }
    Ok(())
}

/// What reading a piece back for a hash check came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PieceRead {
    /// Read whole; whether it matches its hash.
    Checked(bool),
    /// Not there to be read: a backing file is missing or too short, or there
    /// is no hash to check against. The piece is simply not had.
    Absent,
    /// The disk refused the read (an I/O error, a file that cannot be opened).
    /// Says nothing about the piece itself.
    Unreadable(String),
}

/// A file that is not there, or ends early, is a piece not had; any other
/// failure is the disk's. One rule for the recheck and for the serve path.
fn classify_io(e: std::io::Error) -> PieceRead {
    match e.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::UnexpectedEof => PieceRead::Absent,
        _ => PieceRead::Unreadable(e.to_string()),
    }
}

/// Read a full piece from disk and check it against its hash, both on the
/// blocking pool: hashing a piece of several MiB on an async worker held that
/// worker for the whole digest. Bypasses the read cache: a one-shot cold
/// recheck scan should not evict the hot blocks we are actively serving.
pub async fn read_piece_on_disk(torrent: &TorrentState, piece: u32) -> PieceRead {
    match read_piece_bytes(torrent, piece).await {
        Ok((_, ok)) => PieceRead::Checked(ok),
        Err(why) => why,
    }
}

/// A piece read from disk and checked against its hash: the bytes when they
/// match, and why not otherwise (`Checked(false)` for a mismatch). The same
/// path as `read_piece_on_disk`, read cache bypassed, so the bytes are the
/// disk's own.
pub async fn read_verified_piece(torrent: &TorrentState, piece: u32) -> Result<Vec<u8>, PieceRead> {
    match read_piece_bytes(torrent, piece).await? {
        (data, true) => Ok(data),
        (_, false) => Err(PieceRead::Checked(false)),
    }
}

async fn read_piece_bytes(
    torrent: &TorrentState,
    piece: u32,
) -> Result<(Vec<u8>, bool), PieceRead> {
    let plen = torrent.meta.piece_size(piece);
    if plen == 0 {
        return Err(PieceRead::Absent);
    }
    let Some(check) = torrent.piece_check(piece) else {
        return Err(PieceRead::Absent);
    };
    let ops = torrent.meta.map_block(piece, 0, plen);
    let save_path = torrent.save_path.read().clone();

    let lane_path = save_path.clone();
    let out = on_volume(&lane_path, move || {
        let classify = classify_io;
        // Read straight into the piece: one buffer, no copy per file.
        let mut data = vec![0u8; plen as usize];
        let mut at = 0usize;
        for op in ops {
            let len = op.length as usize;
            if !op.pad {
                let full_path = save_path.join(&op.path);
                let file = match get_or_open(&full_path) {
                    Ok(f) => f,
                    Err(e) => return Err(classify(e)),
                };
                let Some(buf) = data.get_mut(at..at + len) else {
                    return Err(PieceRead::Absent);
                };
                if let Err(e) = pread_exact(&file, buf, op.file_offset) {
                    return Err(classify(e));
                }
            }
            at += len;
        }
        let ok = check.matches(&data);
        Ok((data, ok))
    })
    .await;
    out.unwrap_or(Err(PieceRead::Absent))
}

/// `read_piece_on_disk` as the callers that only ask "do we have it" see it:
/// `None` when the piece cannot be said to be had, for whatever reason.
pub async fn check_piece_on_disk(torrent: &TorrentState, piece: u32) -> Option<bool> {
    match read_piece_on_disk(torrent, piece).await {
        PieceRead::Checked(ok) => Some(ok),
        PieceRead::Absent | PieceRead::Unreadable(_) => None,
    }
}

#[cfg(test)]
pub(crate) mod disk_tests {
    use super::*;
    use crate::torrent::TorrentManager;
    use std::sync::Arc;

    fn sha1_of(data: &[u8]) -> [u8; 20] {
        use sha1::{Digest, Sha1};
        let mut h = Sha1::new();
        h.update(data);
        h.finalize().into()
    }

    /// A single-file torrent whose piece hash is the REAL hash of `content`.
    /// A fixture with a made-up hash can only ever exercise the refusal path.
    // No caller today. Kept, not deleted: clearing lints is not the moment to drop code.
    #[allow(dead_code)]
    fn torrent_bytes(name: &str, content: &[u8]) -> Vec<u8> {
        // One piece, sized to the content, so the whole file is piece 0.
        torrent_bytes_in_pieces(name, content, content.len())
    }

    fn torrent_bytes_in_pieces(name: &str, content: &[u8], piece_len: usize) -> Vec<u8> {
        let mut info = Vec::new();
        info.extend_from_slice(
            format!("d6:lengthi{}e4:name{}:{name}", content.len(), name.len()).as_bytes(),
        );
        let hashes: Vec<u8> = content.chunks(piece_len).flat_map(sha1_of).collect();
        info.extend_from_slice(
            format!("12:piece lengthi{piece_len}e6:pieces{}:", hashes.len()).as_bytes(),
        );
        info.extend_from_slice(&hashes);
        info.push(b'e');
        let mut out = Vec::new();
        out.extend_from_slice(b"d4:info");
        out.extend_from_slice(&info);
        out.push(b'e');
        out
    }

    pub(crate) struct Fixture {
        _mgr: Arc<TorrentManager>,
        pub(crate) torrent: Arc<crate::torrent::meta::TorrentState>,
        pub(crate) disk: Arc<DiskManager>,
        root: std::path::PathBuf,
        /// Reads of the metainfo, and whether the store has lost it.
        loads: Arc<std::sync::atomic::AtomicUsize>,
        lost: Arc<std::sync::atomic::AtomicBool>,
    }

    impl Fixture {
        /// A path below the folder the torrent saves to.
        pub(crate) fn file(&self, rel: &str) -> std::path::PathBuf {
            self.root.join("data").join(rel)
        }

        /// Count the reads of the metainfo from now on: one per load of the
        /// hash table.
        pub(crate) fn count_metainfo_loads(&self) -> Arc<std::sync::atomic::AtomicUsize> {
            self.loads.store(0, std::sync::atomic::Ordering::SeqCst);
            self.loads.clone()
        }

        /// The store has no metainfo for this torrent from now on.
        pub(crate) fn lose_metainfo(&self) -> Arc<std::sync::atomic::AtomicUsize> {
            self.lost.store(true, std::sync::atomic::Ordering::SeqCst);
            self.torrent.release_piece_hashes();
            self.count_metainfo_loads()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    pub(super) fn fixture(tag: &str, content: &[u8]) -> Fixture {
        fixture_in_pieces(tag, content, content.len())
    }

    pub(crate) fn fixture_in_pieces(tag: &str, content: &[u8], piece_len: usize) -> Fixture {
        fixture_from(
            tag,
            torrent_bytes_in_pieces("payload.bin", content, piece_len),
        )
    }

    /// A torrent of several files (`multi/<name>`), pieces over their
    /// concatenation, with the real hashes.
    fn multi_torrent_bytes(files: &[(&str, &[u8])], piece_len: usize) -> Vec<u8> {
        let all: Vec<u8> = files.iter().flat_map(|(_, c)| c.iter().copied()).collect();
        let mut info = Vec::new();
        info.extend_from_slice(b"d5:filesl");
        for (name, c) in files {
            info.extend_from_slice(
                format!("d6:lengthi{}e4:pathl{}:{name}ee", c.len(), name.len()).as_bytes(),
            );
        }
        info.extend_from_slice(b"e4:name5:multi");
        let hashes: Vec<u8> = all.chunks(piece_len).flat_map(sha1_of).collect();
        info.extend_from_slice(
            format!("12:piece lengthi{piece_len}e6:pieces{}:", hashes.len()).as_bytes(),
        );
        info.extend_from_slice(&hashes);
        info.push(b'e');
        let mut out = b"d4:info".to_vec();
        out.extend_from_slice(&info);
        out.push(b'e');
        out
    }

    pub(crate) fn multi_fixture(tag: &str, files: &[(&str, &[u8])], piece_len: usize) -> Fixture {
        fixture_from(tag, multi_torrent_bytes(files, piece_len))
    }

    fn fixture_from(tag: &str, torrent_file: Vec<u8>) -> Fixture {
        let root = std::env::temp_dir().join(format!(
            "typhon-disk-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let data = root.join("data");
        let resume = root.join("resume");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&resume).unwrap();

        let disk = Arc::new(DiskManager::new(16));
        let mgr = Arc::new(TorrentManager::new(
            data.to_string_lossy().into_owned(),
            resume.to_string_lossy().into_owned(),
            disk.clone(),
        ));

        // ⭐ The piece hash table is NOT kept in RAM -- 20 bytes per piece over
        // a 300k library is the whole point of releasing it -- so `piece_hash`
        // reloads the metainfo through `blob_source` on demand. A manager with
        // none refuses to verify, which is the right call and makes every
        // write look like a hash mismatch. Set before the add: the state
        // copies the source when it is built.
        let blob = torrent_file.clone();
        let loads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let lost = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (counted, gone) = (loads.clone(), lost.clone());
        mgr.set_blob_source(Arc::new(move |_hash: &str| {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            (!gone.load(std::sync::atomic::Ordering::SeqCst)).then(|| blob.clone())
        }));

        let (ih, _) = mgr
            .add_torrent_bytes(&torrent_file, data.to_string_lossy().as_ref(), true, false)
            .expect("the fixture torrent parses");
        let torrent = mgr.get(&ih).expect("just added");
        Fixture {
            _mgr: mgr,
            torrent,
            disk,
            root,
            loads,
            lost,
        }
    }

    /// `set_preallocate` is a process-wide setting: the tests that flip it run
    /// one at a time and put it back.
    async fn prealloc_lock() -> tokio::sync::MutexGuard<'static, ()> {
        static L: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        L.lock().await
    }

    struct PreallocOn;
    impl PreallocOn {
        fn new() -> Self {
            set_preallocate(true);
            PreallocOn
        }
    }
    impl Drop for PreallocOn {
        fn drop(&mut self) {
            set_preallocate(false);
        }
    }

    fn pattern(seed: u8, n: usize) -> Vec<u8> {
        (0..n)
            .map(|i| (i as u8).wrapping_mul(7).wrapping_add(seed))
            .collect()
    }

    /// The length of the file and the bytes the file system holds for it:
    /// `blocks() * 512` on Unix, the allocation size on Windows.
    fn len_and_reserved(path: &std::path::Path) -> (u64, u64) {
        let m = std::fs::metadata(path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            (m.len(), m.blocks() * 512)
        }
        #[cfg(windows)]
        {
            let f = File::open(path).unwrap();
            (m.len(), win_allocated(&f).unwrap())
        }
    }

    /// ⭐ With `preallocate`, the first piece written of a torrent reserves
    /// every wanted file at its declared size -- the one it lands in and the
    /// ones it does not touch -- without a byte of zeros being written.
    #[tokio::test]
    async fn preallocate_reserves_every_wanted_file_at_the_first_piece() {
        let _l = prealloc_lock().await;
        let _on = PreallocOn::new();
        let a = pattern(11, 12288);
        let b = pattern(23, 8192);
        let f = fixture_from(
            "prealloc-on",
            multi_torrent_bytes(&[("a.bin", &a), ("b.bin", &b)], 4096),
        );
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, a[..4096].to_vec())
            .await
            .unwrap());
        for (name, want) in [("a.bin", 12288u64), ("b.bin", 8192)] {
            let (len, reserved) = len_and_reserved(&f.root.join("data/multi").join(name));
            assert_eq!(len, want, "{name} must have its declared size");
            assert!(
                reserved >= want,
                "{name}: {reserved} bytes allocated, {want} declared"
            );
        }
        // The piece itself is intact.
        let back = f.disk.read_block(&f.torrent, 0, 0, 4096).await.unwrap();
        assert_eq!(&back[..], &a[..4096]);
    }

    /// ⭐ A set that cannot fit in the free space fails with the "not enough
    /// space" error BEFORE anything is reserved: the file that would have fit
    /// is left alone, not pinned while the next one fails.
    #[test]
    fn n6_preallocate_refuses_before_reserving_when_it_cannot_fit() {
        let root = std::env::temp_dir().join(format!("typhon-n6-nofit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        // A first file that fits anywhere, then one no volume has room for.
        let plan = vec![
            (PathBuf::from("t/small.bin"), 1u64 << 20),
            (PathBuf::from("t/huge.bin"), 1u64 << 50),
        ];
        let e = preallocate(&root, &plan, |_| false).expect_err("a petabyte cannot fit");
        assert!(e.contains("not enough space"), "{e}");
        let small = root.join("t/small.bin");
        let reserved = std::fs::metadata(&small).map(|m| m.len()).unwrap_or(0);
        assert_eq!(
            reserved, 0,
            "the small file was reserved before the refusal"
        );
        // What does fit is reserved as before.
        let fits = vec![(PathBuf::from("t/small.bin"), 1u64 << 20)];
        preallocate(&root, &fits, |_| false).unwrap();
        assert_eq!(std::fs::metadata(&small).unwrap().len(), 1 << 20);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// ⭐ A data file made without preallocation is marked sparse (the call
    /// itself is Windows-only; here the request for it is what is seen); one
    /// that was already there is not touched, and with preallocation the file
    /// is not made sparse.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn n6_a_new_file_is_marked_sparse_only_without_preallocate() {
        let _l = prealloc_lock().await;
        set_preallocate(false);
        let root = std::env::temp_dir().join(format!("typhon-n6-sparse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let marked = |p: &PathBuf| sparse_marked_for_test().lock().contains(p);

        let fresh = root.join("fresh.bin");
        open_rw_fresh(&fresh).unwrap();
        assert!(marked(&fresh), "a new file was not marked sparse");

        // Opened again, it is not new: no second mark.
        sparse_marked_for_test().lock().retain(|p| p != &fresh);
        open_rw_fresh(&fresh).unwrap();
        assert!(!marked(&fresh), "an existing file was marked again");

        // Preallocation wants the clusters: not sparse.
        let _on = PreallocOn::new();
        let reserved = root.join("reserved.bin");
        open_rw_fresh(&reserved).unwrap();
        assert!(!marked(&reserved), "a preallocated file was marked sparse");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// ⭐ Windows, for real: a data file made without preallocation carries
    /// the sparse attribute and a piece far into it leaves a hole instead of
    /// zero-filling the gap; one that was already there, or made with
    /// preallocation, is not marked.
    #[cfg(windows)]
    #[tokio::test]
    async fn win_a_new_file_is_really_sparse_without_preallocate() {
        use std::os::windows::ffi::OsStrExt;
        use std::os::windows::fs::{FileExt, MetadataExt};
        use windows_sys::Win32::Storage::FileSystem::GetCompressedFileSizeW;
        const SPARSE: u32 = 0x200; // FILE_ATTRIBUTE_SPARSE_FILE
        let _l = prealloc_lock().await;
        set_preallocate(false);
        let root = std::env::temp_dir().join(format!("typhon-win-sparse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let sparse = |p: &PathBuf| std::fs::metadata(p).unwrap().file_attributes() & SPARSE != 0;

        let fresh = root.join("fresh.bin");
        let f = open_rw_fresh(&fresh).unwrap();
        assert!(sparse(&fresh), "a new file was not marked sparse");
        // A piece 256 MiB in: the clusters before it are not allocated.
        f.seek_write(b"x", 256 << 20).unwrap();
        let wide: Vec<u16> = fresh.as_os_str().encode_wide().chain([0]).collect();
        let mut high = 0u32;
        // SAFETY: a NUL-terminated wide path and a valid out pointer.
        let low = unsafe { GetCompressedFileSizeW(wide.as_ptr(), &mut high) };
        let on_disk = (u64::from(high) << 32) | u64::from(low);
        assert!(
            on_disk < (16 << 20),
            "the gap before the piece was allocated: {on_disk} bytes on disk"
        );

        // Already there: not touched.
        let old = root.join("old.bin");
        std::fs::write(&old, b"abc").unwrap();
        open_rw_fresh(&old).unwrap();
        assert!(!sparse(&old), "an existing file was marked");

        // Preallocation wants the clusters: not sparse.
        let _on = PreallocOn::new();
        let reserved = root.join("reserved.bin");
        open_rw_fresh(&reserved).unwrap();
        assert!(!sparse(&reserved), "a preallocated file was marked sparse");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Off (the default): the file is as long as what was written.
    #[tokio::test]
    async fn without_preallocate_a_file_is_as_long_as_what_was_written() {
        let _l = prealloc_lock().await;
        set_preallocate(false);
        let a = pattern(31, 12288);
        let b = pattern(41, 8192);
        let f = fixture_from(
            "prealloc-off",
            multi_torrent_bytes(&[("a.bin", &a), ("b.bin", &b)], 4096),
        );
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, a[..4096].to_vec())
            .await
            .unwrap());
        assert_eq!(len_and_reserved(&f.root.join("data/multi/a.bin")).0, 4096);
        assert!(!f.root.join("data/multi/b.bin").exists());
    }

    /// A file at priority 0 is never reserved whole, even when a piece that
    /// straddles it writes a few bytes into it; given a priority again, the
    /// next write reserves it.
    #[tokio::test]
    async fn preallocate_skips_a_file_at_priority_zero_until_it_is_wanted() {
        use crate::torrent::piece_picker::DownloadOrder;
        let _l = prealloc_lock().await;
        let _on = PreallocOn::new();
        let a = pattern(51, 6000);
        let b = pattern(61, 6000);
        let f = fixture_from(
            "prealloc-prio",
            multi_torrent_bytes(&[("a.bin", &a), ("b.bin", &b)], 4096),
        );
        f.torrent.set_download_order(DownloadOrder {
            file_prio: vec![1, 0],
            ..Default::default()
        });
        let all: Vec<u8> = a.iter().chain(b.iter()).copied().collect();
        // Piece 1 = a[4096..] + b[..2192]: straddles the two files.
        assert!(f
            .disk
            .write_piece(&f.torrent, 1, all[4096..8192].to_vec())
            .await
            .unwrap());
        let (la, ra) = len_and_reserved(&f.root.join("data/multi/a.bin"));
        assert_eq!(la, 6000);
        assert!(ra >= 6000);
        assert_eq!(
            len_and_reserved(&f.root.join("data/multi/b.bin")).0,
            2192,
            "the unwanted file holds only what was written, not its declared size"
        );
        // Wanted after all: the next piece written reserves it.
        f.torrent.set_download_order(DownloadOrder::default());
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, all[..4096].to_vec())
            .await
            .unwrap());
        let (lb, rb) = len_and_reserved(&f.root.join("data/multi/b.bin"));
        assert_eq!(lb, 6000, "b.bin is reserved once it is wanted");
        assert!(rb >= 6000);
    }

    /// A torrent that is removed with its files and added again at the same
    /// path (same process) is a new state: it is reserved again, whatever was
    /// remembered of the old one.
    #[tokio::test]
    async fn preallocate_reserves_again_a_torrent_added_anew() {
        let _l = prealloc_lock().await;
        let _on = PreallocOn::new();
        let a = pattern(71, 12288);
        let b = pattern(83, 8192);
        let torrent_file = multi_torrent_bytes(&[("a.bin", &a), ("b.bin", &b)], 4096);
        let f = fixture_from("prealloc-again", torrent_file.clone());
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, a[..4096].to_vec())
            .await
            .unwrap());
        let a_path = f.root.join("data/multi/a.bin");
        let b_path = f.root.join("data/multi/b.bin");
        assert_eq!(len_and_reserved(&b_path).0, 8192);

        // Removed with its files: the handles go, the folder goes.
        evict_fds(&[a_path.clone(), b_path.clone()]);
        std::fs::remove_dir_all(f.root.join("data/multi")).unwrap();

        // Added again, same info-hash, same save path: a new state.
        let resume = f.root.join("resume2");
        std::fs::create_dir_all(&resume).unwrap();
        let mgr = Arc::new(crate::torrent::TorrentManager::new(
            f.root.join("data").to_string_lossy().into_owned(),
            resume.to_string_lossy().into_owned(),
            f.disk.clone(),
        ));
        let blob = torrent_file.clone();
        mgr.set_blob_source(Arc::new(move |_hash: &str| Some(blob.clone())));
        let (ih, _) = mgr
            .add_torrent_bytes(
                &torrent_file,
                f.root.join("data").to_string_lossy().as_ref(),
                true,
                false,
            )
            .expect("the torrent is added again");
        let again = mgr.get(&ih).expect("just added");
        assert!(!Arc::ptr_eq(&again, &f.torrent), "a new state");
        assert!(f
            .disk
            .write_piece(&again, 0, a[..4096].to_vec())
            .await
            .unwrap());
        for (path, want) in [(&a_path, 12288u64), (&b_path, 8192)] {
            let (len, reserved) = len_and_reserved(path);
            assert_eq!(len, want, "{path:?} is reserved again");
            assert!(reserved >= want);
        }
    }

    /// ⭐ The reservation outlives the handle. The descriptors are closed
    /// (evicted, as the cache does on its own) and the files read again from
    /// the disk: each still has its declared size and the space is still
    /// taken. A reservation that lives only while a handle is open (Windows
    /// gives back an allocation past the end of file when the last handle
    /// closes) fails here, and is lost without a sound in the daemon, which
    /// reserves once per torrent and per process.
    #[tokio::test]
    async fn preallocate_survives_closing_every_handle() {
        let _l = prealloc_lock().await;
        let _on = PreallocOn::new();
        let a = pattern(91, 12288);
        let b = pattern(97, 8192);
        let f = fixture_from(
            "prealloc-closed",
            multi_torrent_bytes(&[("a.bin", &a), ("b.bin", &b)], 4096),
        );
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, a[..4096].to_vec())
            .await
            .unwrap());
        let a_path = f.root.join("data/multi/a.bin");
        let b_path = f.root.join("data/multi/b.bin");
        // Closed, and not added again: nothing reserves a second time.
        evict_fds(&[a_path.clone(), b_path.clone()]);
        for (path, want) in [(&a_path, 12288u64), (&b_path, 8192)] {
            let (len, reserved) = len_and_reserved(path);
            assert_eq!(len, want, "{path:?} keeps its declared size once closed");
            assert!(
                reserved >= want,
                "{path:?}: {reserved} bytes allocated once closed, {want} declared"
            );
        }
    }

    /// ⭐ A seed-only torrent writes nothing: the piece is refused with an
    /// error before anything touches the disk -- no file, no directory, no
    /// preallocation.
    #[tokio::test]
    async fn a_seed_only_torrent_refuses_every_write() {
        let _l = prealloc_lock().await;
        let _on = PreallocOn::new();
        let content = vec![7u8; 4096];
        let f = fixture("seedonly-write", &content);
        f.torrent
            .seed_only
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let r = f.disk.write_piece(&f.torrent, 0, content.clone()).await;
        assert!(r.is_err(), "refused with an error, not a verdict: {r:?}");
        assert!(
            !f.root.join("data/payload.bin").exists(),
            "no file was created"
        );
        assert_eq!(f.root.join("data").read_dir().unwrap().count(), 0);

        f.torrent
            .seed_only
            .store(false, std::sync::atomic::Ordering::Relaxed);
        assert!(f.disk.write_piece(&f.torrent, 0, content).await.unwrap());
        assert!(f.root.join("data/payload.bin").exists());
    }

    /// ⭐ A piece is checked against its hash BEFORE it lands. Accepting one
    /// that does not match is how a library ends up serving bytes it cannot
    /// prove, and every later read of it fails somewhere else.
    #[tokio::test]
    async fn a_piece_that_does_not_match_its_hash_is_refused() {
        let content = vec![7u8; 4096];
        let f = fixture("badhash", &content);
        let ok = f
            .disk
            .write_piece(&f.torrent, 0, vec![9u8; 4096])
            .await
            .expect("a mismatch is a verdict, not a failure");
        assert!(!ok, "the piece must be refused");
    }

    #[tokio::test]
    async fn a_piece_that_matches_its_hash_is_accepted_and_readable() {
        let content = vec![7u8; 4096];
        let f = fixture("goodhash", &content);
        let ok = f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap();
        assert!(ok, "the piece hashes correctly and must be kept");

        let back = f
            .disk
            .read_block(&f.torrent, 0, 0, content.len() as u32)
            .await
            .unwrap();
        assert_eq!(
            &back[..],
            &content[..],
            "what was written is what comes back"
        );
    }

    /// ⭐ A read that starts past the end of the torrent is an error, not a
    /// subtraction that wraps into a read of gigabytes.
    #[tokio::test]
    async fn a_read_starting_past_the_end_is_an_error() {
        let content = vec![7u8; 4096];
        let f = fixture("pastend", &content);
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap());
        // 4096-byte torrent: offset 3 MiB is far beyond its only cache block.
        let r = f.disk.read_block(&f.torrent, 0, 3 << 20, 16).await;
        assert!(
            r.is_err(),
            "read past the end returned {:?}",
            r.map(|b| b.len())
        );
        // A read inside it still works.
        let back = f.disk.read_block(&f.torrent, 0, 100, 16).await.unwrap();
        assert_eq!(&back[..], &content[100..116]);
    }

    /// A folder that cannot be made is the error reported, not the open that
    /// fails after it for a reason it no longer says.
    #[tokio::test]
    async fn a_folder_that_cannot_be_made_is_the_error() {
        let content = vec![7u8; 4096];
        let f = fixture("nofolder", &content);
        let blocker = f.root.join("not-a-folder");
        std::fs::write(&blocker, b"x").unwrap();
        *f.torrent.save_path.write() = blocker.join("sub");
        let e = f
            .disk
            .write_piece(&f.torrent, 0, content)
            .await
            .unwrap_err();
        assert!(e.contains("create folder"), "{e}");
    }

    /// ⭐ The files a piece went to are synced before the state saying we
    /// hold it is written, so a power cut cannot leave a piece marked held
    /// whose bytes never reached the disk. Each file once per sweep.
    #[tokio::test]
    async fn written_files_are_synced_before_the_state_is_saved() {
        let content = vec![7u8; 4096];
        let f = fixture("sync", &content);
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap());
        assert_eq!(f.disk.sync_written().synced, 1, "the one file written");
        assert_eq!(f.disk.sync_written().synced, 0, "nothing new since");
        assert!(f.disk.write_piece(&f.torrent, 0, content).await.unwrap());
        f._mgr.save_all_resume();
        assert_eq!(f.disk.sync_written().synced, 0, "the sweep synced it first");
    }

    /// An immediate edit (rate cap, order, seed-only, trackers, save path)
    /// writes the record from the live bitfield, so the bytes of the pieces
    /// it claims reach the disk first, as in a sweep or a completion.
    #[tokio::test]
    async fn an_immediate_edit_syncs_the_written_pieces_before_it_saves_the_record() {
        let content = vec![7u8; 4096];
        let f = fixture("editsync", &content);
        let ih = f.torrent.info_hash;
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap());
        assert!(
            f.disk.written_torrents().contains(&ih),
            "the piece is written and not yet synced"
        );

        f._mgr.set_seed_only(&ih, true).expect("the edit is kept");
        assert!(
            !f.disk.written_torrents().contains(&ih),
            "the record claiming the piece was saved before its bytes were synced"
        );

        f._mgr.set_seed_only(&ih, false).unwrap();
        assert!(f.disk.write_piece(&f.torrent, 0, content).await.unwrap());
        f._mgr
            .set_torrent_rate_limits(&ih, Some(1 << 20), None)
            .expect("the cap is kept");
        assert!(!f.disk.written_torrents().contains(&ih));
    }

    /// A completion syncs its own torrent's files, not every file every
    /// torrent wrote since the last sweep.
    #[tokio::test]
    async fn a_completion_syncs_only_its_own_torrent() {
        let content = vec![7u8; 4096];
        let f = fixture("synconly", &content);
        assert!(f.disk.write_piece(&f.torrent, 0, content).await.unwrap());
        assert_eq!(
            f.disk.sync_torrent(&[0u8; 20]).synced,
            0,
            "another torrent wrote nothing"
        );
        assert_eq!(
            f.disk.sync_torrent(&f.torrent.info_hash).synced,
            1,
            "its one file"
        );
        assert_eq!(f.disk.sync_written().synced, 0, "and it left the set");
    }

    /// A block is a window into a piece, not the whole of it.
    #[tokio::test]
    async fn a_block_reads_the_window_it_asked_for() {
        let mut content = vec![0u8; 4096];
        for (i, b) in content.iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }
        let f = fixture("window", &content);
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap());

        let back = f.disk.read_block(&f.torrent, 0, 1000, 256).await.unwrap();
        assert_eq!(&back[..], &content[1000..1256]);
    }

    /// Reading the same block twice must answer the same bytes: the second
    /// read comes out of the cache, and a cache that answers differently from
    /// the disk is worse than no cache.
    #[tokio::test]
    async fn a_cached_read_answers_what_the_disk_holds() {
        let content = vec![3u8; 4096];
        let f = fixture("cache", &content);
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap());

        let first = f.disk.read_block(&f.torrent, 0, 0, 512).await.unwrap();
        let second = f.disk.read_block(&f.torrent, 0, 0, 512).await.unwrap();
        assert_eq!(first, second);
        assert_eq!(&first[..], &content[..512]);
    }

    /// ⭐ The trade-off of answering without a copy: the 16 KiB answer is a
    /// view into the 128 KiB slice, so while the answer is alive the whole
    /// slice is, even if the cache has let it go. How long is "alive"? Until
    /// the codec writes the message into the socket buffer, which copies it:
    /// `framed.send` encodes at once. This pins both ends.
    #[tokio::test]
    async fn an_answer_shares_its_slice_until_the_codec_copies_it_out() {
        use tokio_util::codec::Encoder;
        let content: Vec<u8> = (0..256 * 1024).map(|i| (i % 251) as u8).collect();
        let f = fixture("share", &content);
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap());
        let key = readcache::Key {
            info_hash: f.torrent.info_hash,
            copy: f.torrent.read_copy(),
            start: 0,
        };

        let answer = f
            .disk
            .read_block(&f.torrent, 0, 16384, 16384)
            .await
            .unwrap();
        assert_eq!(&answer[..], &content[16384..32768]);
        let slice = f.disk.read_cache().holds(&key).expect("the slice is kept");
        assert_eq!(
            answer.as_ptr(),
            slice[16384..].as_ptr(),
            "no copy: the answer points into the slice"
        );
        drop(slice);
        assert!(
            !f.disk.read_cache().holds_alone(&key),
            "the answer holds it too"
        );

        // The cache lets it go; the answer still reads right, and is now the
        // only thing keeping 128 KiB alive for its 16. This is the cost.
        let kept = answer.clone();
        f.disk.read_cache().set_budget(0);
        assert_eq!(f.disk.read_cache().bytes(), 0);
        assert_eq!(&kept[..], &content[16384..32768]);
        drop(kept);
        f.disk.read_cache().set_budget(readcache::DEFAULT_MB << 20);

        // And the codec ends it: the message is copied into the write
        // buffer and the answer dropped with it.
        let again = f.disk.read_block(&f.torrent, 0, 0, 16384).await.unwrap();
        drop(answer);
        let mut out = bytes::BytesMut::new();
        crate::wire::codec::BtCodec::new()
            .encode(
                crate::peer::message::Message::Piece {
                    index: 0,
                    begin: 0,
                    data: again,
                },
                &mut out,
            )
            .unwrap();
        assert_eq!(&out[13..], &content[..16384]);
        assert!(
            f.disk.read_cache().holds_alone(&key),
            "once encoded, nothing but the cache refers to the slice"
        );
    }

    /// ⭐ Eight requests for the eight 16 KiB parts of one cold slice, all at once:
    /// one disk read, and each gets its own part. Holding the descriptor
    /// cache parks the first read until the others are waiting on it.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn requests_for_one_cold_slice_share_one_disk_read() {
        let content: Vec<u8> = (0..256 * 1024).map(|i| (i % 251) as u8).collect();
        let f = fixture("oneread", &content);
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap());
        let path = f.root.join("data").join("payload.bin");
        served_reads().lock().remove(&path);

        let held = fd_cache().lock();
        let tasks: Vec<_> = (0..8u32)
            .map(|i| {
                let (disk, t) = (f.disk.clone(), f.torrent.clone());
                tokio::spawn(async move { (i, disk.read_block(&t, 0, i * 16384, 16384).await) })
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(held);
        for t in tasks {
            let (i, got) = t.await.unwrap();
            let at = (i * 16384) as usize;
            assert_eq!(&got.unwrap()[..], &content[at..at + 16384], "part {i}");
        }
        assert_eq!(
            served_reads().lock().get(&path),
            Some(&1),
            "one read for the slice"
        );

        // The next slice is another read; the first is answered from memory.
        f.disk
            .read_block(&f.torrent, 0, 131072, 16384)
            .await
            .unwrap();
        f.disk.read_block(&f.torrent, 0, 0, 16384).await.unwrap();
        assert_eq!(served_reads().lock().get(&path), Some(&2));
    }

    /// What `serve_block` does for one buffered request: note it on the
    /// walk, read it, and read ahead if it followed the last one.
    async fn serve(
        f: &Fixture,
        walk: &mut readcache::Walk,
        piece: u32,
        offset: u32,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let in_order = walk.step(piece, offset, 16384);
        f.disk
            .read_block(&f.torrent, piece, offset, 16384)
            .await
            .unwrap();
        if in_order {
            f.disk.prefetch_next(walk, &f.torrent, piece, offset)
        } else {
            None
        }
    }

    fn slice_key(f: &Fixture, start: u64) -> readcache::Key {
        readcache::Key {
            info_hash: f.torrent.info_hash,
            copy: f.torrent.read_copy(),
            start,
        }
    }

    /// Two engines holding one info hash share the cache but not the files:
    /// each is served from its own, and a copy that was moved, or whose files
    /// are checked again, is read again.
    #[tokio::test]
    async fn one_copys_slice_is_never_served_for_another() {
        let content: Vec<u8> = (0..256 * 1024).map(|i| (i % 251) as u8).collect();
        let full = fixture("copy-full", &content);
        let part = fixture("copy-part", &content);
        assert_eq!(full.torrent.info_hash, part.torrent.info_hash);
        let file = |f: &Fixture| f.root.join("data").join("payload.bin");
        std::fs::write(file(&full), &content).unwrap();
        std::fs::write(file(&part), vec![0u8; content.len()]).unwrap();
        // One cache, as two engines of one process have.
        let disk = &full.disk;

        let holes = disk.read_block(&part.torrent, 0, 0, 16384).await.unwrap();
        assert_eq!(&holes[..], &[0u8; 16384][..]);
        let own = disk.read_block(&full.torrent, 0, 0, 16384).await.unwrap();
        assert_eq!(&own[..], &content[..16384], "served the other copy's bytes");

        // Moved: the slice read at the old place is not served for the new one.
        let moved = full.root.join("moved");
        std::fs::create_dir_all(&moved).unwrap();
        std::fs::write(moved.join("payload.bin"), vec![7u8; content.len()]).unwrap();
        full._mgr
            .set_save_path(&full.torrent.info_hash, moved.to_str().unwrap())
            .unwrap();
        let after = disk.read_block(&full.torrent, 0, 0, 16384).await.unwrap();
        assert_eq!(&after[..], &[7u8; 16384][..], "served from the old place");
    }

    /// ⭐ Issue #123. A peer walking a piece in order: by the time it asks
    /// for the next slice, that slice was read ahead and is answered from
    /// memory, so the walk costs one disk read per slice and none of them
    /// waits for the request. Without the read-ahead the third read below
    /// is the request's own, on its path.
    #[tokio::test]
    async fn a_peer_walking_a_piece_in_order_finds_the_next_slice_read_ahead() {
        let content: Vec<u8> = (0..512 * 1024).map(|i| (i % 251) as u8).collect();
        let f = fixture("readahead", &content);
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap());
        let path = f.root.join("data").join("payload.bin");
        served_reads().lock().remove(&path);
        let issued = readcache::PREFETCH_ISSUED.load(Ordering::Relaxed);

        let mut walk = readcache::Walk::default();
        assert!(
            serve(&f, &mut walk, 0, 0).await.is_none(),
            "one request is no walk"
        );
        serve(&f, &mut walk, 0, 16384)
            .await
            .expect("the second in order reads ahead")
            .await
            .unwrap();
        assert_eq!(served_reads().lock().get(&path), Some(&2));
        assert!(f
            .disk
            .read_cache()
            .holds_unused_prefetch(&slice_key(&f, SLICE)));
        assert!(readcache::PREFETCH_ISSUED.load(Ordering::Relaxed) > issued);

        // The rest of the slice asks for nothing more.
        for i in 2..8 {
            assert!(
                serve(&f, &mut walk, 0, i * 16384).await.is_none(),
                "block {i}"
            );
        }
        // Into the next slice: from memory, and the one after is read ahead.
        let ahead = serve(&f, &mut walk, 0, 8 * 16384).await;
        assert!(!f
            .disk
            .read_cache()
            .holds_unused_prefetch(&slice_key(&f, SLICE)));
        ahead.expect("the slice after").await.unwrap();
        assert_eq!(
            served_reads().lock().get(&path),
            Some(&3),
            "slice 1 came out of memory; slice 2 was read ahead"
        );
        assert_eq!(
            f.disk.prefetches.load(Ordering::Relaxed),
            0,
            "its place is given back"
        );
    }

    /// Nothing is read ahead for requests out of order, nor past the end of
    /// the piece being walked: the peer may want any piece next.
    #[tokio::test]
    async fn nothing_is_read_ahead_out_of_order_or_past_the_piece() {
        let content: Vec<u8> = (0..512 * 1024).map(|i| (i % 251) as u8).collect();
        let f = fixture_in_pieces("readahead-edge", &content, 128 * 1024);
        for (i, piece) in content.chunks(128 * 1024).enumerate() {
            assert!(f
                .disk
                .write_piece(&f.torrent, i as u32, piece.to_vec())
                .await
                .unwrap());
        }
        let mut walk = readcache::Walk::default();
        assert!(!walk.step(0, 32768, 16384));
        assert!(!walk.step(0, 0, 16384), "backwards");
        assert!(!walk.step(1, 16384, 16384), "another piece");
        assert!(walk.step(1, 32768, 16384));

        // A piece of one slice: walking piece 0 never reads past it.
        let mut walk = readcache::Walk::default();
        for i in 0..8 {
            assert!(
                serve(&f, &mut walk, 0, i * 16384).await.is_none(),
                "block {i}"
            );
        }
        assert!(f.disk.read_cache().holds(&slice_key(&f, SLICE)).is_none());
    }

    /// A slice already held is not read again ahead of time.
    #[tokio::test]
    async fn a_held_slice_is_not_read_ahead() {
        let content: Vec<u8> = (0..512 * 1024).map(|i| (i % 251) as u8).collect();
        let f = fixture("readahead-held", &content);
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap());
        let path = f.root.join("data").join("payload.bin");
        f.disk
            .read_block(&f.torrent, 0, 131072, 16384)
            .await
            .unwrap();
        served_reads().lock().remove(&path);

        let mut walk = readcache::Walk::default();
        serve(&f, &mut walk, 0, 0).await;
        assert!(serve(&f, &mut walk, 0, 16384).await.is_none());
        assert_eq!(served_reads().lock().get(&path), Some(&1), "slice 0 only");
    }

    /// The engine has at most `PREFETCH_MAX` read-aheads under way. One
    /// refused for that is asked again by the peer's next request.
    #[tokio::test]
    async fn read_ahead_waits_for_a_place_under_the_engine_bound() {
        let content: Vec<u8> = (0..512 * 1024).map(|i| (i % 251) as u8).collect();
        let f = fixture("readahead-bound", &content);
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap());
        f.disk
            .prefetches
            .store(readcache::PREFETCH_MAX, Ordering::Relaxed);
        let mut walk = readcache::Walk::default();
        serve(&f, &mut walk, 0, 0).await;
        assert!(serve(&f, &mut walk, 0, 16384).await.is_none(), "no place");
        assert!(f.disk.read_cache().holds(&slice_key(&f, SLICE)).is_none());

        f.disk
            .prefetches
            .store(readcache::PREFETCH_MAX - 1, Ordering::Relaxed);
        serve(&f, &mut walk, 0, 32768)
            .await
            .expect("a place freed")
            .await
            .unwrap();
        assert!(f.disk.read_cache().holds(&slice_key(&f, SLICE)).is_some());
        assert_eq!(
            f.disk.prefetches.load(Ordering::Relaxed),
            readcache::PREFETCH_MAX - 1
        );
    }

    /// A request for a slice still being read ahead waits on that read: one
    /// disk read, and the read-ahead counts as used.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_request_joins_the_read_ahead_of_its_slice() {
        let content: Vec<u8> = (0..512 * 1024).map(|i| (i % 251) as u8).collect();
        let f = fixture("readahead-join", &content);
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap());
        let path = f.root.join("data").join("payload.bin");
        let mut walk = readcache::Walk::default();
        serve(&f, &mut walk, 0, 0).await;
        served_reads().lock().remove(&path);

        // The read-ahead starts and blocks on the descriptor cache.
        let held = fd_cache().lock();
        let ahead = serve(&f, &mut walk, 0, 16384).await.expect("read ahead");
        tokio::time::sleep(Duration::from_millis(50)).await;
        let (disk, t) = (f.disk.clone(), f.torrent.clone());
        let request = tokio::spawn(async move { disk.read_block(&t, 0, 131072, 16384).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(held);
        ahead.await.unwrap();
        assert_eq!(
            &request.await.unwrap().unwrap()[..],
            &content[131072..147456]
        );
        assert_eq!(served_reads().lock().get(&path), Some(&1), "one read");
        assert!(!f
            .disk
            .read_cache()
            .holds_unused_prefetch(&slice_key(&f, SLICE)));
    }

    /// The request running a slice's read can be dropped (its peer went
    /// away): one waiting on it then reads the slice itself, never hangs.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_waiter_takes_over_the_read_of_a_dropped_request() {
        let content: Vec<u8> = (0..128 * 1024).map(|i| (i % 251) as u8).collect();
        let f = fixture("takeover", &content);
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap());
        // Cold: what the write left cached is dropped.
        f.disk.read_cache().set_budget(0);
        f.disk.read_cache().set_budget(readcache::DEFAULT_MB << 20);

        let held = fd_cache().lock();
        let (disk, t) = (f.disk.clone(), f.torrent.clone());
        let first = tokio::spawn(async move { disk.read_block(&t, 0, 0, 16384).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let (disk, t) = (f.disk.clone(), f.torrent.clone());
        let second = tokio::spawn(async move { disk.read_block(&t, 0, 16384, 16384).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        first.abort();
        drop(held);
        let got = tokio::time::timeout(Duration::from_secs(5), second)
            .await
            .expect("the waiter must not hang")
            .unwrap()
            .unwrap();
        assert_eq!(&got[..], &content[16384..32768]);
    }

    /// `read_cache_mb = 0`: no cache, every request read alone, all correct.
    #[tokio::test]
    async fn with_no_budget_every_request_still_reads_right() {
        let content: Vec<u8> = (0..128 * 1024).map(|i| (i % 251) as u8).collect();
        let f = fixture("nobudget", &content);
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap());
        f.disk.read_cache().set_budget(0);
        for i in 0..8u32 {
            let at = (i * 16384) as usize;
            let got = f
                .disk
                .read_block(&f.torrent, 0, i * 16384, 16384)
                .await
                .unwrap();
            assert_eq!(&got[..], &content[at..at + 16384]);
        }
        assert_eq!(f.disk.read_cache().slices(), 0);
    }

    /// ⭐ A block whose first page is cached and whose last is not is cold:
    /// sendfile on it would wait on the disk inside an async worker. The old
    /// probe asked the first page only and let it through. Linux only (the
    /// probe is preadv2); the tail is dropped from the page cache with
    /// posix_fadvise, which a filesystem may ignore (tmpfs): then this says
    /// so and checks nothing.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_block_with_a_cold_tail_is_not_resident() {
        use std::io::Write;
        use std::os::unix::io::AsRawFd;
        let dir = std::env::temp_dir().join(format!("typhon-resident-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("f.bin");
        let mut f = File::create(&path).unwrap();
        f.write_all(&vec![7u8; 1 << 20]).unwrap();
        f.sync_all().unwrap();
        drop(f);
        let f = File::open(&path).unwrap();
        // Drop the whole file from the page cache (a range of pages written
        // a moment ago can refuse to go; the whole file does not), then read
        // the first half back: head cached, tail cold.
        // SAFETY: a valid open descriptor, and plain integers.
        let rc = unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
        assert_eq!(rc, 0);
        // No readahead on this descriptor, or reading the head brings the
        // tail in behind it.
        // SAFETY: as above.
        let rc = unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_RANDOM) };
        assert_eq!(rc, 0);
        let mut b = vec![0u8; 32 << 10];
        pread_exact(&f, &mut b, 0).unwrap();
        let skip = |why: &str| {
            eprintln!("{why}: nothing checked");
            let _ = std::fs::remove_dir_all(&dir);
        };
        if !page_resident(&f, 0) {
            // overlayfs, for one, answers RWF_NOWAIT with EOPNOTSUPP: every
            // block is then cold and served by the buffered path.
            return skip("this filesystem does not answer RWF_NOWAIT");
        }
        // Readahead may have brought the tail in with the head.
        if page_resident(&f, 36 << 10) || page_resident(&f, 900 << 10) {
            return skip("the file stayed cached past what was read");
        }
        assert!(
            is_block_resident(&f, 0, 16 << 10),
            "a block all in the head"
        );
        // 24..40 KiB: head page cached, last page cold. The old probe, first
        // page only, said yes.
        let first_page_only = page_resident(&f, 24 << 10);
        let both_ends = is_block_resident(&f, 24 << 10, 16 << 10);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(first_page_only, "the head page is cached");
        assert!(!both_ends, "the tail is cold: not resident");
    }

    /// ⭐ Writing a piece must INVALIDATE the blocks cached over it, or a
    /// re-checked torrent keeps serving the bytes it has just replaced.
    #[tokio::test]
    async fn rewriting_a_piece_invalidates_what_was_cached_over_it() {
        let content = vec![1u8; 4096];
        let f = fixture("invalidate", &content);
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap());
        let before = f.disk.read_block(&f.torrent, 0, 0, 16).await.unwrap();
        assert_eq!(&before[..], &[1u8; 16][..]);

        // The same bytes again: the write must still drop the cached block
        // rather than leave a stale one behind.
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap());
        let after = f.disk.read_block(&f.torrent, 0, 0, 16).await.unwrap();
        assert_eq!(&after[..], &before[..]);
    }

    /// A read past the end of the torrent is an error, never a short buffer a
    /// peer would take for real data.
    #[tokio::test]
    async fn a_read_past_the_end_is_an_error_not_a_short_read() {
        let content = vec![5u8; 1024];
        let f = fixture("past", &content);
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap());
        assert!(f.disk.read_block(&f.torrent, 0, 1000, 4096).await.is_err());
        assert!(f.disk.read_block(&f.torrent, 99, 0, 16).await.is_err());
    }

    /// Reading a torrent whose data was never written is an error, not zeroes.
    /// Zeroes would be served to a peer as if they were the file.
    #[tokio::test]
    async fn reading_data_that_was_never_written_is_an_error() {
        let content = vec![5u8; 1024];
        let f = fixture("absent", &content);
        assert!(f.disk.read_block(&f.torrent, 0, 0, 16).await.is_err());
    }

    /// The zero-copy path hands back a descriptor and an offset for a request
    /// that sits inside ONE file; a request spanning two files has no single
    /// descriptor and must decline rather than serve the wrong one.
    #[tokio::test]
    async fn the_zero_copy_path_answers_for_a_request_inside_one_file() {
        let content = vec![2u8; 4096];
        let f = fixture("sendfile", &content);
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap());
        let got = f.disk.block_file(&f.torrent, 0, 0, 512);
        assert!(got.is_some(), "a single-file torrent has one descriptor");
        let (_, offset) = got.unwrap();
        assert_eq!(offset, 0);
    }

    /// ⭐ A read that goes to disk while a neighbouring piece is being written
    /// may read that piece's old bytes. It can serve its own piece from them,
    /// but it must not cache them over the piece the write has just landed,
    /// or that piece is served wrong until the block expires.
    ///
    /// Holding the descriptor cache parks the reader after its cache miss and
    /// the writer after its invalidation; on release the reader usually reads
    /// first. A few rounds make that ordering all but certain.
    // The descriptor-cache lock is held across the awaits on purpose: that is how the
    // test parks the read and the write.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_read_racing_a_write_never_caches_what_the_write_replaced() {
        const PIECE: usize = 16 * 1024;
        let mut content = vec![1u8; PIECE];
        content.extend_from_slice(&[2u8; PIECE]);
        for round in 0..20 {
            let f = fixture_in_pieces(&format!("race{round}"), &content, PIECE);
            assert!(f
                .disk
                .write_piece(&f.torrent, 0, content[..PIECE].to_vec())
                .await
                .unwrap());
            // Counted held already: a slice only reaches into held pieces, and
            // the race below is about one that does reach into piece 1.
            f.torrent.picker.get().unwrap().lock().unwrap().set_have(1);
            // Full length on disk, so piece 1 reads back as zeros until written.
            std::fs::OpenOptions::new()
                .write(true)
                .open(f.root.join("data").join("payload.bin"))
                .unwrap()
                .set_len(content.len() as u64)
                .unwrap();

            let held = fd_cache().lock();
            let (disk, t) = (f.disk.clone(), f.torrent.clone());
            let reader = tokio::spawn(async move { disk.read_block(&t, 0, 0, 16).await });
            tokio::time::sleep(Duration::from_millis(30)).await;
            let (disk, t, piece) = (f.disk.clone(), f.torrent.clone(), content[PIECE..].to_vec());
            let writer = tokio::spawn(async move { disk.write_piece(&t, 1, piece).await });
            tokio::time::sleep(Duration::from_millis(30)).await;
            drop(held);
            assert_eq!(&reader.await.unwrap().unwrap()[..], &[1u8; 16][..]);
            assert!(writer.await.unwrap().unwrap());

            let got = f.disk.read_block(&f.torrent, 1, 0, 16).await.unwrap();
            assert_eq!(
                &got[..],
                &[2u8; 16][..],
                "round {round}: piece 1 as written"
            );
        }
    }

    fn holds_descriptor_for(path: &std::path::Path) -> bool {
        fd_cache().lock().contains(&path.to_path_buf())
    }

    /// ⭐ A torrent that leaves the engine with its data kept (a move, a
    /// graduation) gives back its descriptors: the move unlinks the old file
    /// next, and a cached descriptor would keep its blocks allocated.
    #[tokio::test]
    async fn a_torrent_removed_with_its_data_kept_lets_go_of_its_files() {
        let content = vec![4u8; 4096];
        let f = fixture("keepdata", &content);
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap());
        let path = f.root.join("data").join("payload.bin");
        assert!(
            holds_descriptor_for(&path),
            "the write cached its descriptor"
        );

        f._mgr.remove_torrent(&f.torrent.info_hash, true).unwrap();
        assert!(path.exists(), "the data stays");
        assert!(
            !holds_descriptor_for(&path),
            "but no descriptor holds it any more"
        );
    }

    /// Changing where a torrent lives drops the descriptors of where it was.
    #[tokio::test]
    async fn a_new_save_path_lets_go_of_the_old_files() {
        let content = vec![6u8; 4096];
        let f = fixture("relocate", &content);
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap());
        let old = f.root.join("data").join("payload.bin");
        assert!(holds_descriptor_for(&old));

        let moved = f.root.join("moved");
        std::fs::create_dir_all(&moved).unwrap();
        f._mgr
            .set_save_path(&f.torrent.info_hash, moved.to_string_lossy().as_ref())
            .unwrap();
        assert!(
            !holds_descriptor_for(&old),
            "the old path is no longer this torrent's"
        );
    }

    /// A guarded file is compared, never written: gone, a piece creates it (it
    /// overwrites nothing); cut short, the piece is refused (writing would
    /// extend a file that is not this torrent's); whole and identical, the
    /// piece counts and the file is not touched.
    #[tokio::test]
    async fn a_guarded_file_is_compared_not_written() {
        let content: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
        let f = fixture_in_pieces("guarded", &content, 4096);
        let path = f.root.join("data").join("payload.bin");
        f.torrent
            .guard_files([std::path::PathBuf::from("payload.bin")].into());

        // Gone: written.
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), content);

        // Cut short: refused, the file as it was.
        std::fs::write(&path, &content[..100]).unwrap();
        let why = f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap_err();
        assert!(why.starts_with("refused to overwrite"), "{why}");
        assert_eq!(std::fs::read(&path).unwrap(), &content[..100]);

        // Whole and identical: accepted, and the file is not written (its
        // back-dated modification time stays).
        std::fs::write(&path, &content).unwrap();
        let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap());
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), old);
    }

    /// A torrent that never went through the proof job -- what a restart
    /// leaves: no guard set -- whose file is hardlinked elsewhere (a library).
    /// Bytes that differ: the piece is refused and both names are untouched.
    /// Bytes that are the same: nothing is written, the piece counts.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_hardlinked_file_is_compared_without_any_guard_set() {
        use std::os::unix::fs::MetadataExt;
        let content: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
        let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        let stamp = |p: &std::path::Path| {
            let m = std::fs::metadata(p).unwrap();
            (
                m.ino(),
                m.nlink(),
                m.modified().unwrap(),
                std::fs::read(p).unwrap(),
            )
        };

        for same in [false, true] {
            let f = fixture_in_pieces(if same { "link-same" } else { "link-diff" }, &content, 4096);
            assert!(f.torrent.guarded().is_empty(), "no proof job ran");
            let path = f.root.join("data").join("payload.bin");
            let lib = f.root.join("library.bin");
            let mut on_disk = content.clone();
            if !same {
                on_disk[4095] ^= 0xff;
            }
            std::fs::write(&path, &on_disk).unwrap();
            std::fs::hard_link(&path, &lib).unwrap();
            std::fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(old)
                .unwrap();
            let before = (stamp(&path), stamp(&lib));
            assert_eq!(before.0 .1, 2);

            let got = f.disk.write_piece(&f.torrent, 0, content.clone()).await;
            if same {
                assert!(got.unwrap(), "identical bytes: the piece counts");
            } else {
                let why = got.unwrap_err();
                assert!(why.starts_with("refused to overwrite"), "{why}");
            }
            assert_eq!((stamp(&path), stamp(&lib)), before, "a link was written");
        }
    }

    /// A normal download -- files that are new, or its own with one link and
    /// named by nobody -- compares and reads back nothing: the file is stat'ed
    /// once, whatever the number of pieces, and the claim probe is asked only
    /// for a file that was already there.
    #[tokio::test]
    async fn a_normal_download_compares_nothing() {
        let mut content = Vec::new();
        for i in 0..4u8 {
            content.extend(std::iter::repeat_n(i + 1, 4096));
        }
        let f = fixture_in_pieces("normal", &content, 4096);
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let a = asked.clone();
        f.disk.set_claim_probe(Arc::new(move |_| {
            a.fetch_add(1, Ordering::Relaxed);
            std::collections::HashSet::new()
        }));
        for (p, c) in content.chunks(4096).enumerate() {
            assert!(f
                .disk
                .write_piece(&f.torrent, p as u32, c.to_vec())
                .await
                .unwrap());
        }
        assert_eq!(asked.load(Ordering::Relaxed), 0, "a new file is not probed");
        assert_eq!(
            std::fs::read(f.root.join("data").join("payload.bin")).unwrap(),
            content
        );
        // The verdict was taken once, at the first piece.
        assert_eq!(f.torrent.write_verdicts().lock().files.len(), 1);

        // A resumed download: the file is there with one link, nobody names it.
        let g = fixture_in_pieces("resumed", &content, 4096);
        let b = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let b2 = b.clone();
        g.disk.set_claim_probe(Arc::new(move |_| {
            b2.fetch_add(1, Ordering::Relaxed);
            std::collections::HashSet::new()
        }));
        std::fs::write(g.root.join("data").join("payload.bin"), &content[..4096]).unwrap();
        for (p, c) in content.chunks(4096).enumerate() {
            assert!(g
                .disk
                .write_piece(&g.torrent, p as u32, c.to_vec())
                .await
                .unwrap());
        }
        assert_eq!(b.load(Ordering::Relaxed), 1, "asked once for the torrent");
    }

    /// A verdict taken without the means to ask is no verdict: with no claim
    /// probe yet, an existing single-link file is written as before but nothing
    /// is kept, and once the probe exists the next piece asks it.
    #[tokio::test]
    async fn no_verdict_is_kept_while_nobody_can_be_asked() {
        let content: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
        let f = fixture_in_pieces("noprobe", &content, 4096);
        let path = f.root.join("data").join("payload.bin");
        std::fs::write(&path, &content).unwrap();
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap());
        assert!(
            f.torrent.write_verdicts().lock().files.is_empty(),
            "a guess was kept"
        );
        f.disk.set_claim_probe(Arc::new(|_| {
            [std::path::PathBuf::from("payload.bin")].into()
        }));
        let mut other = content.clone();
        other[7] ^= 1;
        std::fs::write(&path, &other).unwrap();
        let why = f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap_err();
        assert!(why.starts_with("refused to overwrite"), "{why}");
        assert_eq!(std::fs::read(&path).unwrap(), other);
    }

    /// The verdict belongs to a place: taken at one ("not compared": the file
    /// was the torrent's own), it is forgotten when the torrent moves, so a
    /// file of the same name that is already there, hardlinked, with a byte of
    /// difference, is not written over.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_move_forgets_what_was_found_at_the_old_place() {
        let content: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
        let f = fixture_in_pieces("moved", &content, 4096);
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap());
        assert_eq!(
            f.torrent
                .write_verdicts()
                .lock()
                .files
                .values()
                .collect::<Vec<_>>(),
            vec![&false]
        );

        let new = f.root.join("moved");
        std::fs::create_dir_all(&new).unwrap();
        let mut other = content.clone();
        other[100] ^= 0xff;
        std::fs::write(new.join("payload.bin"), &other).unwrap();
        std::fs::hard_link(new.join("payload.bin"), f.root.join("library.bin")).unwrap();
        f._mgr
            .set_save_path(&f.torrent.info_hash, &new.to_string_lossy())
            .unwrap();

        let why = f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap_err();
        assert!(why.starts_with("refused to overwrite"), "{why}");
        assert_eq!(std::fs::read(new.join("payload.bin")).unwrap(), other);
        assert_eq!(std::fs::read(f.root.join("library.bin")).unwrap(), other);
    }

    /// A file renamed onto one that is already there -- hardlinked, with a byte
    /// of difference -- is compared at its next piece, not written over: the
    /// rename drops what was found under the old name and is entered in the
    /// manager's placement log, which is what the claim index reads.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_renamed_file_is_compared_at_its_new_name() {
        let content: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
        let f = fixture_in_pieces("renamed", &content, 4096);
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap());
        assert_eq!(f.torrent.write_verdicts().lock().files.len(), 1);

        // The old name goes away, the new one is somebody else's file.
        std::fs::remove_file(f.root.join("data").join("payload.bin")).unwrap();
        let mut other = content.clone();
        other[100] ^= 0xff;
        std::fs::write(f.root.join("data").join("moved.bin"), &other).unwrap();
        std::fs::hard_link(
            f.root.join("data").join("moved.bin"),
            f.root.join("library.bin"),
        )
        .unwrap();
        let mark = f._mgr.placements();
        f._mgr
            .rename_file(&f.torrent.info_hash, "payload.bin", "moved.bin")
            .unwrap();
        assert_eq!(
            f._mgr.placed_since(mark),
            Some(vec![f.torrent.info_hash]),
            "the rename is not in the placement log"
        );

        let why = f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap_err();
        assert!(why.starts_with("refused to overwrite"), "{why}");
        assert_eq!(
            std::fs::read(f.root.join("data").join("moved.bin")).unwrap(),
            other
        );
        assert_eq!(std::fs::read(f.root.join("library.bin")).unwrap(), other);
    }

    fn four_piece_fixture(tag: &str) -> (Fixture, Vec<Vec<u8>>) {
        let mut content = Vec::new();
        for i in 0..4u8 {
            content.extend(std::iter::repeat_n(i + 1, 4096));
        }
        let chunks = content.chunks(4096).map(|c| c.to_vec()).collect();
        let f = fixture_in_pieces(tag, &content, 4096);
        // The fixture is added stopped; these are downloads under way.
        f.torrent.status.store(
            crate::torrent::meta::TorrentStatus::Downloading as u8,
            Ordering::Relaxed,
        );
        (f, chunks)
    }

    /// What `commit` does once a piece is down: written, then counted held.
    async fn download(f: &Fixture, piece: u32, data: &[u8]) {
        assert!(f
            .disk
            .write_piece(&f.torrent, piece, data.to_vec())
            .await
            .unwrap());
        f.torrent
            .picker
            .get()
            .unwrap()
            .lock()
            .unwrap()
            .set_have(piece);
    }

    fn held(f: &Fixture) -> Vec<u32> {
        let p = f.torrent.picker.get().unwrap().lock().unwrap();
        (0..4).filter(|i| p.has_piece(*i)).collect()
    }

    fn saved_bitfield(f: &Fixture) -> String {
        let db = crate::torrent::statedb::StateDb::open(&f.root.join("state.db")).unwrap();
        db.load_all()
            .into_iter()
            .next()
            .expect("a record was saved")
            .bitfield
    }

    /// ⭐ A file that will not sync takes its pieces out of what we hold, and
    /// out of the record, before the record is written. Retrying the sync
    /// proves nothing: after a failed flush the kernel may drop the dirty
    /// pages and report the next one clean.
    #[tokio::test]
    async fn pieces_written_to_a_file_that_failed_to_sync_are_not_held() {
        let (f, chunks) = four_piece_fixture("syncfail");
        for (i, c) in chunks.iter().enumerate() {
            download(&f, i as u32, c).await;
        }
        assert_eq!(held(&f), vec![0, 1, 2, 3]);
        fail_sync_of(f.root.join("data").join("payload.bin"));

        f._mgr.save_all_resume();

        assert_eq!(
            held(&f),
            Vec::<u32>::new(),
            "nothing durable is vouched for"
        );
        assert_eq!(saved_bitfield(&f), "00", "and the record says so");
        let msg = f.torrent.error_msg.lock().unwrap().clone();
        assert!(msg.contains("sync"), "the torrent says why: {msg:?}");
        assert_eq!(
            f.torrent.status.load(Ordering::Relaxed),
            crate::torrent::meta::TorrentStatus::Error as u8,
            "and shows as an error"
        );
    }

    /// Pieces that reached the disk in an earlier, good sweep stay held; the
    /// failure takes only what was written since.
    #[tokio::test]
    async fn a_failed_sync_leaves_pieces_synced_before_it_alone() {
        let (f, chunks) = four_piece_fixture("syncpart");
        download(&f, 0, &chunks[0]).await;
        download(&f, 1, &chunks[1]).await;
        f._mgr.save_all_resume();
        assert_eq!(held(&f), vec![0, 1]);

        download(&f, 2, &chunks[2]).await;
        fail_sync_of(f.root.join("data").join("payload.bin"));
        f._mgr.save_all_resume();

        assert_eq!(held(&f), vec![0, 1], "only the piece written since is lost");
        assert_eq!(saved_bitfield(&f), "c0");
    }

    /// The completion record is written after the same check: a download whose
    /// last flush failed is not recorded as whole.
    #[tokio::test]
    async fn a_completion_whose_sync_failed_is_not_recorded_whole() {
        let (f, chunks) = four_piece_fixture("synccomplete");
        for (i, c) in chunks.iter().enumerate() {
            download(&f, i as u32, c).await;
        }
        f.torrent.status.store(
            crate::torrent::meta::TorrentStatus::Seeding as u8,
            Ordering::Relaxed,
        );
        fail_sync_of(f.root.join("data").join("payload.bin"));

        f._mgr.on_completed(&f.torrent.info_hash);

        assert_eq!(held(&f), Vec::<u32>::new());
        assert_eq!(saved_bitfield(&f), "00");
        assert_ne!(
            f.torrent.status.load(Ordering::Relaxed),
            crate::torrent::meta::TorrentStatus::Seeding as u8,
            "no longer announced as a seed"
        );
    }

    /// ⭐ A read that fails on the disk for a peer takes the piece it was for
    /// out of what we hold -- it is not served again, nor offered -- and the
    /// torrent says why. The other pieces of the file stay.
    #[tokio::test]
    async fn a_piece_that_cannot_be_read_is_no_longer_held() {
        let (f, chunks) = four_piece_fixture("readfail");
        for (i, c) in chunks.iter().enumerate() {
            download(&f, i as u32, c).await;
        }
        f.torrent.status.store(
            crate::torrent::meta::TorrentStatus::Seeding as u8,
            Ordering::Relaxed,
        );
        f._mgr.save_all_resume();
        fail_read_of(f.root.join("data").join("payload.bin"));

        let r = f.disk.read_block(&f.torrent, 1, 0, 16).await;
        assert!(r.is_err(), "the read fails");

        assert_eq!(
            held(&f),
            vec![0, 2, 3],
            "only the unreadable piece is given up"
        );
        let msg = f.torrent.error_msg.lock().unwrap().clone();
        assert!(msg.contains("piece 1"), "the torrent says which: {msg:?}");
        assert_ne!(
            f.torrent.status.load(Ordering::Relaxed),
            crate::torrent::meta::TorrentStatus::Seeding as u8,
            "and is no longer presented as whole"
        );
        let advertised = f.torrent.have_bitfield();
        assert_eq!(advertised[0], 0b1011_0000, "nor is it offered to peers");

        f._mgr.save_all_resume();
        assert_eq!(saved_bitfield(&f), "b0", "nor saved as held");
    }

    /// Two files of one 16 KiB piece each, both in the first 128 KiB slice.
    fn two_file_fixture(tag: &str) -> (Fixture, Vec<u8>, Vec<u8>) {
        let (a, b) = (pattern(3, 16384), pattern(90, 16384));
        let f = fixture_from(
            tag,
            multi_torrent_bytes(&[("a.bin", &a), ("b.bin", &b)], 16384),
        );
        f.torrent.status.store(
            crate::torrent::meta::TorrentStatus::Downloading as u8,
            Ordering::Relaxed,
        );
        (f, a, b)
    }

    /// Delete a file under the torrent, and what is cached of it.
    fn lose_file(f: &Fixture, name: &str) {
        let path = f.root.join("data").join("multi").join(name);
        std::fs::remove_file(&path).unwrap();
        evict_fds(&[path]);
        f.torrent.forget_cached_reads();
    }

    fn status_of(f: &Fixture) -> u8 {
        f.torrent.status.load(Ordering::Relaxed)
    }

    /// ⭐ A download holds piece 0, and the file of piece 1 is not created
    /// yet. A request for piece 0 is answered and the torrent goes on: that
    /// its slice reaches into the other file is not the request's business.
    #[tokio::test]
    async fn a_held_piece_is_served_while_the_next_file_does_not_exist_yet() {
        // Preallocation, on in another test, would create the other file.
        let _l = prealloc_lock().await;
        let (f, a, _) = two_file_fixture("nextfile");
        download(&f, 0, &a).await;
        assert!(!f.root.join("data").join("multi").join("b.bin").exists());

        let got = f.disk.read_block(&f.torrent, 0, 0, 16384).await;

        assert_eq!(
            status_of(&f),
            crate::torrent::meta::TorrentStatus::Downloading as u8,
            "not in error for a file nobody asked for"
        );
        assert!(!f.torrent.serving_suspended.load(Ordering::Relaxed));
        assert_eq!(&got.expect("piece 0 is held")[..], &a[..]);
    }

    /// The same when the neighbour was held and its file has gone: the pieces
    /// still there are served, and the torrent is parked by the first request
    /// for the one that is not.
    #[tokio::test]
    async fn a_lost_file_parks_the_torrent_only_when_a_request_needs_it() {
        let (f, a, b) = two_file_fixture("lostnext");
        download(&f, 0, &a).await;
        download(&f, 1, &b).await;
        lose_file(&f, "b.bin");

        let got = f.disk.read_block(&f.torrent, 0, 0, 16384).await;
        assert_eq!(
            status_of(&f),
            crate::torrent::meta::TorrentStatus::Downloading as u8,
            "piece 0 does not need the lost file"
        );
        assert_eq!(&got.expect("piece 0 is there")[..], &a[..]);

        assert!(f.disk.read_block(&f.torrent, 1, 0, 16384).await.is_err());
        assert_eq!(
            status_of(&f),
            crate::torrent::meta::TorrentStatus::Error as u8,
            "piece 1 does"
        );
        assert!(f.torrent.serving_suspended.load(Ordering::Relaxed));
    }

    /// ⭐ What the disk holds where a piece is not held is not kept in the
    /// read cache: once the piece is held (a check found it good, nothing
    /// written by us), it is served from the disk, not from what was there
    /// before.
    #[tokio::test]
    async fn bytes_of_a_piece_not_held_are_never_served_from_the_cache() {
        let mut content = vec![1u8; 16384];
        content.extend_from_slice(&[2u8; 16384]);
        let f = fixture_in_pieces("unheld", &content, 16384);
        download(&f, 0, &content[..16384]).await;
        let path = f.root.join("data").join("payload.bin");
        // Full length: piece 1 reads as zeros.
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(content.len() as u64)
            .unwrap();
        f.disk.read_block(&f.torrent, 0, 0, 16384).await.unwrap();
        let kept = f.disk.read_cache().holds(&slice_key(&f, 0));
        assert_eq!(
            kept.expect("piece 0 is kept").len(),
            16384,
            "piece 0 alone: piece 1 is not held"
        );

        std::fs::write(&path, &content).unwrap();
        f.torrent.picker.get().unwrap().lock().unwrap().set_have(1);
        let got = f.disk.read_block(&f.torrent, 1, 0, 16384).await.unwrap();
        assert_eq!(&got[..], &content[16384..], "as the disk holds it now");
    }

    /// Small pieces still cost one disk read per slice: every held piece
    /// around the one asked for comes with it, up to the first gap.
    #[tokio::test]
    async fn held_small_pieces_of_one_slice_cost_one_disk_read() {
        const PIECE: usize = 16384;
        let content = pattern(5, 8 * PIECE);
        for gap in [None, Some(2u32)] {
            let f = fixture_in_pieces(&format!("small-{gap:?}"), &content, PIECE);
            for (i, c) in content.chunks(PIECE).enumerate() {
                if Some(i as u32) != gap {
                    download(&f, i as u32, c).await;
                }
            }
            let path = f.root.join("data").join("payload.bin");
            served_reads().lock().remove(&path);
            let first = gap.map_or(0, |g| g + 1);
            // From the middle: the run is read both ways.
            for i in (first..8).rev() {
                let at = i as usize * PIECE;
                let got = f.disk.read_block(&f.torrent, i, 0, 16384).await.unwrap();
                assert_eq!(&got[..], &content[at..at + PIECE], "piece {i}");
            }
            assert_eq!(served_reads().lock().get(&path), Some(&1), "gap {gap:?}");
            // Before the gap: right, whatever the slice kept.
            for i in 0..first.saturating_sub(1) {
                let at = i as usize * PIECE;
                let got = f.disk.read_block(&f.torrent, i, 0, 16384).await.unwrap();
                assert_eq!(&got[..], &content[at..at + PIECE], "piece {i}");
            }
        }
    }

    /// The saved bitfield, if a record has been written at all.
    fn saved_bitfield_opt(f: &Fixture) -> Option<String> {
        let db = crate::torrent::statedb::StateDb::open(&f.root.join("state.db")).unwrap();
        db.load_all().into_iter().next().map(|r| r.bitfield)
    }

    /// The real session start, as the engine binary and Hydra call it: it is
    /// what spawns the resume sweeps. Nothing is reached on the network
    /// (DHT, LSD and webseed off, a free local port).
    async fn start_session(f: &Fixture, extra: &str) {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let cfg: crate::config::EngineConfig = serde_json::from_str(&format!(
            r#"{{"listen_port":{port},"dht_enabled":false,"lsd_enabled":false,"enable_webseed":false{extra}}}"#
        ))
        .unwrap();
        crate::session::start(
            f._mgr.clone(),
            f.disk.clone(),
            &cfg,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
        .await;
    }

    /// Let `secs` of (paused) time go by, then give the blocking pool the real
    /// time to finish a pass that was started.
    async fn let_pass(secs: u64) {
        tokio::time::sleep(Duration::from_secs(secs)).await;
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(10));
            tokio::task::yield_now().await;
        }
    }

    /// ⭐ A download that moves is in the state database within a minute, not
    /// five: a kill -9 costs at most the last minute of pieces.
    #[tokio::test(start_paused = true)]
    async fn a_download_that_moved_is_saved_within_a_minute() {
        let (f, chunks) = four_piece_fixture("fastsave");
        start_session(&f, "").await;
        download(&f, 0, &chunks[0]).await;
        download(&f, 1, &chunks[1]).await;

        let_pass(61).await;

        assert_eq!(
            saved_bitfield_opt(&f).as_deref(),
            Some("c0"),
            "two pieces held, saved after 61 s"
        );
    }

    /// The quick pass writes a torrent only when its progress moved, and never
    /// a finished one: those wait for the full sweep.
    #[tokio::test(start_paused = true)]
    async fn the_quick_pass_skips_what_did_not_move_and_what_is_finished() {
        let (f, chunks) = four_piece_fixture("fastskip");
        start_session(&f, "").await;
        download(&f, 0, &chunks[0]).await;
        let_pass(61).await;
        assert_eq!(saved_bitfield_opt(&f).as_deref(), Some("80"));

        // Marked in the record: a rewrite would put the real value back.
        rusqlite::Connection::open(f.root.join("state.db"))
            .unwrap()
            .execute_batch("UPDATE torrent_state SET bitfield='zz'")
            .unwrap();
        let_pass(60).await;
        assert_eq!(
            saved_bitfield_opt(&f).as_deref(),
            Some("zz"),
            "no progress: not rewritten"
        );

        download(&f, 1, &chunks[1]).await;
        let_pass(60).await;
        assert_eq!(
            saved_bitfield_opt(&f).as_deref(),
            Some("c0"),
            "progress: rewritten"
        );

        // Whole now: the quick pass leaves it to the full sweep.
        rusqlite::Connection::open(f.root.join("state.db"))
            .unwrap()
            .execute_batch("UPDATE torrent_state SET bitfield='zz'")
            .unwrap();
        download(&f, 2, &chunks[2]).await;
        download(&f, 3, &chunks[3]).await;
        let_pass(60).await;
        assert_eq!(
            saved_bitfield_opt(&f).as_deref(),
            Some("zz"),
            "finished: left to the full sweep"
        );
    }

    /// A seeding torrent is never in the quick pass.
    #[tokio::test(start_paused = true)]
    async fn the_quick_pass_never_writes_a_seeding_torrent() {
        let (f, chunks) = four_piece_fixture("fastseed");
        for (i, c) in chunks.iter().enumerate() {
            download(&f, i as u32, c).await;
        }
        f.torrent.status.store(
            crate::torrent::meta::TorrentStatus::Seeding as u8,
            Ordering::Relaxed,
        );
        start_session(&f, "").await;
        let_pass(120).await;
        assert_eq!(
            saved_bitfield_opt(&f).as_deref(),
            Some(""),
            "only the record made at add, before the full sweep"
        );
    }

    /// 0 turns the quick pass off: back to one sweep every five minutes.
    #[tokio::test(start_paused = true)]
    async fn a_quick_pass_of_zero_seconds_is_off() {
        let (f, chunks) = four_piece_fixture("fastoff");
        start_session(&f, r#","resume_fast_secs":0"#).await;
        download(&f, 0, &chunks[0]).await;
        let_pass(250).await;
        assert_eq!(
            saved_bitfield_opt(&f).as_deref(),
            Some(""),
            "only the record made at add, before the five minutes"
        );
        let_pass(60).await;
        assert_eq!(
            saved_bitfield_opt(&f).as_deref(),
            Some("80"),
            "the full sweep still runs"
        );
    }

    /// A second engine over the first one's state, as after a restart, once
    /// `sql` has been run on the state database behind its back.
    fn restart_after(
        f: &Fixture,
        sql: &str,
    ) -> (
        Arc<crate::torrent::TorrentManager>,
        Arc<crate::torrent::meta::TorrentState>,
    ) {
        f._mgr.save_all_resume();
        rusqlite::Connection::open(f.root.join("state.db"))
            .unwrap()
            .execute_batch(sql)
            .unwrap();
        let mgr = Arc::new(crate::torrent::TorrentManager::new(
            f.root.join("data").to_string_lossy().into_owned(),
            f.root.join("resume").to_string_lossy().into_owned(),
            Arc::new(DiskManager::new(16)),
        ));
        let blob = f.torrent.metainfo_bytes().expect("the fixture's blob");
        mgr.set_blob_source(Arc::new(move |_: &str| Some(blob.clone())));
        assert_eq!(mgr.load_resume_data(), 1);
        let t = mgr.get(&f.torrent.info_hash).expect("restored");
        (mgr, t)
    }

    fn held_of(t: &crate::torrent::meta::TorrentState) -> Vec<u32> {
        match t.picker.get() {
            Some(p) => {
                let p = p.lock().unwrap();
                (0..4).filter(|i| p.has_piece(*i)).collect()
            }
            None => vec![0, 1, 2, 3],
        }
    }

    /// The torrent, once it holds exactly `want` or a second and a half have
    /// gone by (a recheck runs in the background).
    async fn held_after_settling(t: &crate::torrent::meta::TorrentState, want: &[u32]) -> Vec<u32> {
        for _ in 0..75 {
            if held_of(t) == want {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        held_of(t)
    }

    /// ⭐ A bitfield that cannot be read as hex is not a torrent at 0% that
    /// downloads again what is already on disk: the disk is asked, and the
    /// pieces it holds are recognised.
    #[tokio::test]
    async fn a_bitfield_that_is_not_hex_is_rechecked_against_the_disk() {
        let (f, chunks) = four_piece_fixture("nothex");
        download(&f, 0, &chunks[0]).await;
        download(&f, 1, &chunks[1]).await;
        let (mgr, t) = restart_after(&f, "UPDATE torrent_state SET bitfield='zz'");

        assert_eq!(
            held_after_settling(&t, &[0, 1]).await,
            vec![0, 1],
            "what is on disk is recognised"
        );
        let (_, issues) = mgr.startup_issues();
        assert!(
            issues
                .iter()
                .any(|i| i.info_hash == hex_of(&f) && i.kind == "bitfield_discarded"),
            "and the anomaly is listed: {issues:?}"
        );
    }

    /// The same for a bitfield that no longer matches the sum stored with it:
    /// the torrent is loaded, the claim set aside, the disk asked.
    #[tokio::test]
    async fn a_bitfield_that_fails_its_checksum_is_rechecked_against_the_disk() {
        let (f, chunks) = four_piece_fixture("badsum");
        download(&f, 0, &chunks[0]).await;
        download(&f, 1, &chunks[1]).await;
        let (mgr, t) = restart_after(
            &f,
            "DROP TRIGGER IF EXISTS bitfield_sum_reset; UPDATE torrent_state SET bitfield='f0'",
        );

        assert_eq!(
            held_after_settling(&t, &[0, 1]).await,
            vec![0, 1],
            "only what the disk holds"
        );
        let (_, issues) = mgr.startup_issues();
        assert!(
            issues.iter().any(|i| i.kind == "bitfield_discarded"),
            "{issues:?}"
        );
    }

    /// A torrent stopped before the restart, its bitfield set aside: the
    /// check is asked at load, and the stop put back just after it
    /// (`restore_stopped`, as at startup). That is no stop asked now: the
    /// check still runs, its verdict lands, and the torrent stays stopped.
    #[tokio::test]
    async fn a_stopped_torrent_with_an_unusable_bitfield_is_checked_and_stays_stopped() {
        use std::sync::atomic::Ordering;
        let (f, chunks) = four_piece_fixture("nothexstopped");
        download(&f, 0, &chunks[0]).await;
        download(&f, 1, &chunks[1]).await;
        let (mgr, t) = restart_after(&f, "UPDATE torrent_state SET bitfield='zz'");
        assert!(
            t.rechecking.load(Ordering::SeqCst),
            "the check is asked at load"
        );
        mgr.restore_stopped(&f.torrent.info_hash).expect("restored");

        assert_eq!(
            held_after_settling(&t, &[0, 1]).await,
            vec![0, 1],
            "the check ran to its verdict"
        );
        for _ in 0..150 {
            if !t.rechecking.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!t.rechecking.load(Ordering::SeqCst));
        assert!(t.is_paused.load(Ordering::Relaxed), "still stopped");
        assert_eq!(
            t.status.load(Ordering::Relaxed),
            crate::torrent::meta::TorrentStatus::Stopped as u8,
            "not started by the verdict"
        );
    }

    fn hex_of(f: &Fixture) -> String {
        crate::torrent::hex_encode(&f.torrent.info_hash)
    }

    #[tokio::test]
    async fn the_zero_copy_path_declines_a_request_it_cannot_satisfy_whole() {
        let content = vec![2u8; 1024];
        let f = fixture("sendfile-decline", &content);
        assert!(f
            .disk
            .write_piece(&f.torrent, 0, content.clone())
            .await
            .unwrap());
        assert!(
            f.disk.block_file(&f.torrent, 0, 0, 99_999).is_none(),
            "a length the file cannot satisfy is declined, not truncated"
        );
    }

    /// The lane of a save path comes from the mount table alone: the deepest
    /// mount above it, the one on top when two share a place, escaped names
    /// read back, a path that does not exist yet answered all the same, and
    /// nothing above it put with the root. Nothing here touches a disk.
    #[test]
    fn a_save_path_finds_its_volume_in_the_mount_table_without_the_disk() {
        let table = "\
22 1 0:21 / / rw,relatime - overlay overlay rw
30 22 0:44 / /data rw,noatime - zfs tank/data rw
31 22 0:45 / /scratch rw,noatime - ntfs3 /dev/sdx1 rw
32 22 0:46 / /scratch rw,noatime - ext4 /dev/sdy1 rw
33 30 0:47 / /data/usb\\040disk rw - ext4 /dev/sdz1 rw
garbage
";
        let m = parse_mountinfo(table);
        assert_eq!(m.len(), 5, "the line that does not parse is skipped");
        let key = |p: &str| lane_key_in(&m, std::path::Path::new(p));
        let dev = |d: &str| Some(format!("dev:{d}"));
        assert_eq!(key("/data/tv/Show/not-created-yet"), dev("0:44"));
        assert_eq!(key("/scratch/x"), dev("0:46"), "the mount on top");
        assert_eq!(key("/data/usb disk/a"), dev("0:47"));
        assert_eq!(
            key("/database"),
            dev("0:21"),
            "a prefix of a name is not a parent"
        );
        assert_eq!(key("/configs"), dev("0:21"));
        assert_eq!(key("relative/dir"), None);
    }

    /// No mount table (macOS, no /proc): no lane at all, the I/O runs as it
    /// did before lanes. One lane for every disk would let a slow disk hold
    /// up all the others again.
    #[test]
    fn without_a_mount_table_piece_io_gets_no_lane() {
        for p in ["/", "/Volumes/usb/torrents", "/Users/me/Downloads"] {
            assert_eq!(lane_key_in(&[], std::path::Path::new(p)), None, "{p}");
        }
    }

    /// Windows: each drive and each share is its own lane, read off the path.
    #[cfg(windows)]
    #[test]
    fn on_windows_each_drive_and_share_is_its_own_lane() {
        let key = |p: &str| lane_key_in(&[], std::path::Path::new(p));
        assert_eq!(key(r"C:\Downloads\torrents"), Some("root:c:".to_string()));
        assert_eq!(key(r"c:\other"), key(r"C:\Downloads"));
        assert_eq!(key(r"E:\torrents"), Some("root:e:".to_string()));
        assert_ne!(key(r"\\nas\media\tv"), key(r"\\nas\other"));
        assert_ne!(key(r"\\nas\media\tv"), key(r"C:\Downloads"));
    }

    /// A read or write whose caller is dropped while the disk hangs (a peer
    /// gone mid-read) keeps its turn of the lane until its thread is back:
    /// otherwise every dropped caller would let one more thread into the
    /// hanging disk, past the cap.
    #[test]
    fn a_caller_dropped_while_its_disk_hangs_keeps_its_turn() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let content = pattern(9, 4096);
            let f = fixture("lane-dropped", &content);
            let save = f.torrent.save_path.read().clone();
            let key = "test:dropped-caller-volume";
            lane_keys_for_test().lock().insert(save.clone(), key.into());
            write_stall::stall(&f.root);
            let _let_go = LetGo(f.root.clone());
            let (disk, t, c) = (f.disk.clone(), f.torrent.clone(), content.clone());
            let caller = tokio::spawn(async move { disk.write_piece(&t, 0, c).await });
            for _ in 0..500 {
                if write_stall::held(&f.root) == 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(write_stall::held(&f.root), 1, "the write reached the disk");
            caller.abort();
            let _ = caller.await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            let lane = lanes().lock().get(key).cloned().expect("the lane exists");
            assert_eq!(
                lane.available_permits(),
                VOLUME_LANE - 1,
                "the dropped caller's thread is still on the disk and keeps its turn"
            );
            write_stall::release(&f.root);
            for _ in 0..500 {
                if lane.available_permits() == VOLUME_LANE {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(
                lane.available_permits(),
                VOLUME_LANE,
                "given back once the disk answers"
            );
        });
        rt.shutdown_timeout(Duration::from_secs(5));
    }

    /// Two torrents on one volume whose writes, for the first, do not come
    /// back: as many are asked for as the whole lane, and more.
    async fn a_volume_full_of_writes(tag: &str) -> (Fixture, Fixture, Vec<u8>, LetGo) {
        let content = pattern(5, 4096);
        let (busy, other) = (
            fixture(&format!("{tag}-busy"), &content),
            fixture(&format!("{tag}-other"), &content),
        );
        for f in [&busy, &other] {
            let at = f.torrent.save_path.read().clone();
            lane_keys_for_test()
                .lock()
                .insert(at, format!("test:{tag}"));
        }
        write_stall::stall(&busy.root);
        let let_go = LetGo(busy.root.clone());
        for _ in 0..VOLUME_LANE + 16 {
            let (disk, t, c) = (busy.disk.clone(), busy.torrent.clone(), content.clone());
            tokio::spawn(async move { disk.write_piece(&t, 0, c).await });
        }
        for _ in 0..500 {
            if write_stall::held(&busy.root) == WRITE_LANE {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        (busy, other, content, let_go)
    }

    /// ⭐ However many pieces are being written on a volume, what is read
    /// from it still gets a turn.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn writes_leave_turns_to_the_reads_of_their_volume() {
        let (busy, other, content, _let_go) = a_volume_full_of_writes("lane-shared").await;
        std::fs::write(other.torrent.save_path.read().join("payload.bin"), &content).unwrap();
        let read = tokio::time::timeout(
            Duration::from_secs(5),
            read_range(&other.torrent, 0, 0, 4096),
        )
        .await;
        assert!(
            matches!(&read, Ok(Ok(b)) if b[..] == content[..]),
            "a read waits behind the writes"
        );
        assert_eq!(write_stall::most_held(&busy.root), WRITE_LANE);
    }

    /// A piece waiting for its turn when its torrent goes (removed, or given
    /// another folder) is not written: nothing comes back where it was, and
    /// it is not taken for a piece we hold.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_piece_whose_torrent_left_while_it_waited_is_not_written() {
        type Leave = fn(&TorrentState);
        let cases: [(&str, Leave); 2] = [
            ("removed", |t| t.is_removed.store(true, Ordering::Relaxed)),
            ("moved", |t| {
                let to = t.save_path.read().join("elsewhere");
                *t.save_path.write() = to;
            }),
        ];
        for (name, leave) in cases {
            let (_busy, other, content, let_go) = a_volume_full_of_writes(name).await;
            let was = other.torrent.save_path.read().join("payload.bin");
            let (disk, t) = (other.disk.clone(), other.torrent.clone());
            let waiting = tokio::spawn(async move { disk.write_piece(&t, 0, content).await });
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(!waiting.is_finished(), "{name}: it waits for its turn");
            leave(&other.torrent);
            drop(let_go);
            let r = tokio::time::timeout(Duration::from_secs(10), waiting)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(r, Err(LEFT.to_string()), "{name}");
            assert!(!was.exists(), "{name}: the file is back");
        }
    }

    /// Lets a stalled folder go however the test ends: a blocking task still
    /// held would keep the runtime from shutting down.
    struct LetGo(std::path::PathBuf);
    impl Drop for LetGo {
        fn drop(&mut self) {
            write_stall::release(&self.0);
        }
    }

    /// ⭐ A volume whose writes do not come back holds at most its lane of
    /// the blocking pool: the work everything else runs there (the store, the
    /// API) still gets a thread, a torrent on another volume still writes, and
    /// the held pieces all land once the disk answers again.
    #[test]
    fn a_volume_whose_writes_hang_leaves_the_blocking_pool_to_the_rest() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(VOLUME_LANE + 8)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let content = pattern(5, 4096);
            let slow = fixture("lane-slow", &content);
            let other = fixture("lane-other", &content);
            let slow_save = slow.torrent.save_path.read().clone();
            let other_save = other.torrent.save_path.read().clone();
            lane_keys_for_test()
                .lock()
                .insert(slow_save, "test:slow-volume".into());
            lane_keys_for_test()
                .lock()
                .insert(other_save, "test:other-volume".into());

            write_stall::stall(&slow.root);
            let _let_go = LetGo(slow.root.clone());
            let held: Vec<_> = (0..VOLUME_LANE + 16)
                .map(|_| {
                    let (disk, t, c) = (slow.disk.clone(), slow.torrent.clone(), content.clone());
                    tokio::spawn(async move { disk.write_piece(&t, 0, c).await })
                })
                .collect();
            tokio::time::sleep(Duration::from_millis(500)).await;

            let store =
                tokio::time::timeout(Duration::from_secs(5), tokio::task::spawn_blocking(|| 7))
                    .await;
            assert!(
                matches!(store, Ok(Ok(7))),
                "blocking work beside the stuck volume waits for a thread"
            );
            let elsewhere = tokio::time::timeout(
                Duration::from_secs(5),
                other.disk.write_piece(&other.torrent, 0, content.clone()),
            )
            .await;
            assert!(
                matches!(elsewhere, Ok(Ok(true))),
                "a torrent on another volume cannot write: {elsewhere:?}"
            );
            let most = write_stall::most_held(&slow.root);
            assert!(
                most <= VOLUME_LANE,
                "{most} writes held on one volume at once, lane is {VOLUME_LANE}"
            );

            write_stall::release(&slow.root);
            for h in held {
                let r = tokio::time::timeout(Duration::from_secs(10), h)
                    .await
                    .expect("a held write ends once the disk answers")
                    .unwrap();
                assert_eq!(r, Ok(true), "a held piece lands");
            }
        });
        rt.shutdown_timeout(Duration::from_secs(5));
    }
}

#[cfg(test)]
mod claim_probe_tests {
    use super::*;

    /// However many writes wait, the manager says so once per period.
    #[test]
    fn h8_the_wait_is_said_once_per_period_for_all_writes() {
        let said = AtomicU64::new(0);
        let at_once: usize = (0..200).filter(|_| once_per(&said, 1_000, 30)).count();
        assert_eq!(at_once, 1, "{at_once} lines for one period");
        assert!(!once_per(&said, 1_029, 30));
        assert!(once_per(&said, 1_030, 30));
    }

    /// A write asked for before the probe is installed waits: an existing file
    /// with one link and other bytes is left alone meanwhile, and once the
    /// probe is installed it is the probe that judges the piece.
    #[tokio::test]
    async fn h8_a_write_waits_for_the_claim_probe() {
        use crate::torrent::TorrentManager;
        let content: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
        let root = std::env::temp_dir().join(format!("typhon-probe-gate-{}", std::process::id()));
        let data = root.join("data");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(root.join("resume")).unwrap();
        let disk = Arc::new(DiskManager::new(16));
        disk.hold_writes_until_probe();
        let mgr = Arc::new(TorrentManager::new(
            data.to_string_lossy().into_owned(),
            root.join("resume").to_string_lossy().into_owned(),
            disk.clone(),
        ));
        let mut info =
            b"d6:lengthi4096e4:name11:payload.bin12:piece lengthi4096e6:pieces20:".to_vec();
        info.extend_from_slice(&sha1_of(&content));
        info.push(b'e');
        let mut bytes = b"d4:info".to_vec();
        bytes.extend_from_slice(&info);
        bytes.push(b'e');
        let blob = bytes.clone();
        mgr.set_blob_source(Arc::new(move |_: &str| Some(blob.clone())));
        let save = data.to_string_lossy().into_owned();
        let (ih, _) = mgr.add_torrent_bytes(&bytes, &save, true, false).unwrap();
        let t = mgr.get(&ih).unwrap();
        let mut other = content.clone();
        other[10] ^= 1;
        std::fs::write(data.join("payload.bin"), &other).unwrap();

        let (d, t2, c) = (disk.clone(), t.clone(), content.clone());
        let write = tokio::spawn(async move { d.write_piece(&t2, 0, c).await });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert_eq!(
            std::fs::read(data.join("payload.bin")).unwrap(),
            other,
            "the file was written before the probe was installed"
        );
        assert!(!write.is_finished(), "the write returned before the probe");

        disk.set_claim_probe(Arc::new(|_| {
            [PathBuf::from("payload.bin")].into_iter().collect()
        }));
        let why = tokio::time::timeout(std::time::Duration::from_secs(10), write)
            .await
            .expect("the write did not resume")
            .unwrap()
            .unwrap_err();
        assert!(why.starts_with("refused to overwrite"), "{why}");
        assert_eq!(std::fs::read(data.join("payload.bin")).unwrap(), other);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn sha1_of(data: &[u8]) -> [u8; 20] {
        use sha1::{Digest, Sha1};
        Sha1::digest(data).into()
    }

    /// A file named by another torrent -- one link, nothing else gives it away
    /// -- is compared too, once the host says which files those are.
    #[tokio::test]
    async fn a_file_another_torrent_names_is_compared() {
        use crate::torrent::TorrentManager;
        let content: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
        let root = std::env::temp_dir().join(format!("typhon-claim-probe-{}", std::process::id()));
        let data = root.join("data");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(root.join("resume")).unwrap();
        let disk = Arc::new(DiskManager::new(16));
        let mgr = Arc::new(TorrentManager::new(
            data.to_string_lossy().into_owned(),
            root.join("resume").to_string_lossy().into_owned(),
            disk.clone(),
        ));
        let mut info =
            b"d6:lengthi4096e4:name11:payload.bin12:piece lengthi4096e6:pieces20:".to_vec();
        info.extend_from_slice(&sha1_of(&content));
        info.push(b'e');
        let mut bytes = b"d4:info".to_vec();
        bytes.extend_from_slice(&info);
        bytes.push(b'e');
        let blob = bytes.clone();
        mgr.set_blob_source(Arc::new(move |_: &str| Some(blob.clone())));
        let save = data.to_string_lossy().into_owned();
        let (ih, _) = mgr.add_torrent_bytes(&bytes, &save, true, false).unwrap();
        let t = mgr.get(&ih).unwrap();
        disk.set_claim_probe(Arc::new(|_| {
            [PathBuf::from("payload.bin")].into_iter().collect()
        }));
        let mut other = content.clone();
        other[10] ^= 1;
        std::fs::write(data.join("payload.bin"), &other).unwrap();
        let why = disk.write_piece(&t, 0, content.clone()).await.unwrap_err();
        assert!(why.starts_with("refused to overwrite"), "{why}");
        assert_eq!(std::fs::read(data.join("payload.bin")).unwrap(), other);

        // The same bytes: the piece counts and the file is not written.
        let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        std::fs::write(data.join("payload.bin"), &content).unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(data.join("payload.bin"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert!(disk.write_piece(&t, 0, content.clone()).await.unwrap());
        assert_eq!(
            std::fs::metadata(data.join("payload.bin"))
                .unwrap()
                .modified()
                .unwrap(),
            old,
            "written although identical"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A stat that fails for any reason but "not there" says nothing about the
    /// file: the answer is to compare, and it is not kept as a verdict that
    /// the file is the torrent's own to write.
    #[cfg(unix)]
    #[test]
    fn g6_a_stat_error_is_neither_safe_to_write_nor_remembered() {
        let root = std::env::temp_dir().join(format!("typhon-stat-error-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        // A link that leads to itself: stat answers ELOOP, not ENOENT.
        std::os::unix::fs::symlink(root.join("loop"), root.join("loop")).unwrap();
        let verdicts = parking_lot::Mutex::new(crate::torrent::meta::WriteVerdicts::default());
        let looped = std::path::Path::new("loop");
        assert!(
            must_compare(&verdicts, &None, &[0u8; 20], &root, looped),
            "an unreadable path is compared, not written unguarded"
        );
        assert!(
            verdicts.lock().files.is_empty(),
            "an error was kept as a verdict"
        );
        // A file that is simply not there stays the torrent's own to create,
        // and that verdict is kept as before.
        let absent = std::path::Path::new("new.bin");
        assert!(!must_compare(&verdicts, &None, &[0u8; 20], &root, absent));
        assert_eq!(verdicts.lock().files.get(absent), Some(&false));
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// A link in a data path: a file that is there and reached through a link keeps
/// opening when its target is allowed; one that leads out of the allowed
/// places, or nowhere, is refused when its descriptor is opened.
#[cfg(all(test, unix))]
mod link_tests {
    use super::*;
    use std::os::unix::fs::{symlink, FileExt};

    /// The daemon's own folders, for these tests: a folder named `daemon_own`.
    fn install_policy() {
        set_link_policy(Some(Arc::new(|target: &std::path::Path| {
            if target.components().any(|c| c.as_os_str() == "daemon_own") {
                Err("it is in a folder of the daemon".to_string())
            } else {
                Ok(())
            }
        })));
    }

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("typhon_link_{}_{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        // The test temp folder may itself be a link: work in its real name.
        std::fs::canonicalize(&d).unwrap()
    }

    /// A link to an existing file of the daemon is not followed, to write or to read.
    #[test]
    fn a_link_to_a_file_of_the_daemon_is_refused() {
        install_policy();
        let root = scratch("daemon");
        let daemon = root.join("daemon_own");
        let dl = root.join("downloads");
        std::fs::create_dir_all(&daemon).unwrap();
        std::fs::create_dir_all(&dl).unwrap();
        std::fs::write(daemon.join("config.toml"), b"secret").unwrap();
        symlink(daemon.join("config.toml"), dl.join("piece.dat")).unwrap();
        symlink(daemon.join("config.toml"), dl.join("block.dat")).unwrap();
        // And through a folder that is a link.
        symlink(&daemon, dl.join("dir")).unwrap();

        let w = get_or_open_rw(&dl.join("piece.dat"))
            .map(|_| ())
            .unwrap_err();
        assert!(w.to_string().contains("refused"), "{w}");
        let r = get_or_open(&dl.join("block.dat")).map(|_| ()).unwrap_err();
        assert!(r.to_string().contains("refused"), "{r}");
        get_or_open_rw(&dl.join("dir").join("config.toml"))
            .map(|_| ())
            .unwrap_err();
        open_rw_fresh(&dl.join("piece.dat"))
            .map(|_| ())
            .unwrap_err();
        assert_eq!(
            std::fs::read(daemon.join("config.toml")).unwrap(),
            b"secret"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Cross-seeding in `symlink` mode: the data is elsewhere, under a place that
    /// is allowed, and reads and writes go through as they always did.
    #[test]
    fn a_link_to_data_in_an_allowed_place_still_opens() {
        install_policy();
        let root = scratch("seed");
        let (dl, lib) = (root.join("downloads"), root.join("library"));
        std::fs::create_dir_all(&dl).unwrap();
        std::fs::create_dir_all(lib.join("show")).unwrap();
        std::fs::write(lib.join("movie.mkv"), b"0123456789").unwrap();
        std::fs::write(lib.join("show").join("e1.mkv"), b"abcdefghij").unwrap();
        symlink(lib.join("movie.mkv"), dl.join("movie.mkv")).unwrap();
        symlink(lib.join("show"), dl.join("show")).unwrap();

        let r = get_or_open(&dl.join("movie.mkv")).unwrap();
        let mut b = [0u8; 4];
        r.read_exact_at(&mut b, 3).unwrap();
        assert_eq!(&b, b"3456");
        let w = get_or_open_rw(&dl.join("show").join("e1.mkv")).unwrap();
        w.write_at(b"XY", 1).unwrap();
        assert_eq!(
            std::fs::read(lib.join("show").join("e1.mkv")).unwrap(),
            b"aXYdefghij"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A link to a file that is not there yet would have a write create it
    /// wherever the link points.
    #[test]
    fn a_link_to_nothing_is_refused_and_creates_nothing() {
        install_policy();
        let root = scratch("dangling");
        let (dl, out) = (root.join("downloads"), root.join("outside"));
        std::fs::create_dir_all(&dl).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        symlink(out.join("made.dat"), dl.join("new.dat")).unwrap();
        get_or_open_rw(&dl.join("new.dat")).map(|_| ()).unwrap_err();
        open_rw_fresh(&dl.join("new.dat")).map(|_| ()).unwrap_err();
        assert!(!out.join("made.dat").exists(), "created through the link");
        // A file that is simply not there yet is still made.
        let f = get_or_open_rw(&dl.join("plain.dat")).unwrap();
        f.write_at(b"ok", 0).unwrap();
        assert_eq!(std::fs::read(dl.join("plain.dat")).unwrap(), b"ok");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The identity check, pure: the descriptor must be the regular file the
    /// path names.
    #[test]
    fn a_descriptor_that_is_not_the_file_the_path_names_is_refused() {
        let p = std::path::Path::new("/x/piece.dat");
        check_open_identity(p, (1, 7), (1, 7), true).unwrap();
        let e = check_open_identity(p, (1, 7), (1, 8), true).unwrap_err();
        assert!(e.to_string().contains("changed while it was opened"), "{e}");
        let e = check_open_identity(p, (1, 7), (2, 7), true).unwrap_err();
        assert!(e.to_string().contains("changed while it was opened"), "{e}");
        let e = check_open_identity(p, (1, 7), (1, 7), false).unwrap_err();
        assert!(e.to_string().contains("not a regular file"), "{e}");
    }

    /// A path with no link when it was first looked at, which becomes one before
    /// the open is judged: the descriptor on the old file is refused, whether the
    /// link leads to a forbidden place or to some other file.
    #[test]
    fn a_link_put_in_place_after_the_open_is_refused() {
        install_policy();
        let root = scratch("race");
        let (dl, daemon) = (root.join("downloads"), root.join("daemon_own"));
        std::fs::create_dir_all(&dl).unwrap();
        std::fs::create_dir_all(&daemon).unwrap();
        std::fs::write(daemon.join("config.toml"), b"secret").unwrap();
        std::fs::write(root.join("other.dat"), b"other").unwrap();
        for (tag, target) in [
            ("daemon", daemon.join("config.toml")),
            ("other", root.join("other.dat")),
        ] {
            let path = dl.join(format!("{tag}.dat"));
            std::fs::write(&path, b"mine").unwrap();
            let f = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .unwrap();
            vet_opened(&path, &f).expect("a plain file passes");
            // The swap.
            std::fs::remove_file(&path).unwrap();
            symlink(&target, &path).unwrap();
            let e = vet_opened(&path, &f).unwrap_err();
            assert!(e.to_string().contains("refused"), "{tag}: {e}");
        }
        assert_eq!(
            std::fs::read(daemon.join("config.toml")).unwrap(),
            b"secret"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A file made through a folder that is a link to a forbidden place is not
    /// made there, even for a moment.
    #[test]
    fn a_new_file_is_not_created_through_a_link_to_a_forbidden_folder() {
        install_policy();
        let root = scratch("create");
        let (dl, daemon) = (root.join("downloads"), root.join("daemon_own"));
        std::fs::create_dir_all(&dl).unwrap();
        std::fs::create_dir_all(&daemon).unwrap();
        symlink(&daemon, dl.join("dir")).unwrap();
        let e = get_or_open_rw(&dl.join("dir").join("new.dat"))
            .map(|_| ())
            .unwrap_err();
        assert!(e.to_string().contains("refused"), "{e}");
        assert!(!daemon.join("new.dat").exists(), "created there");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The comparison made before a write into a shared file reads what is
    /// there: not through a link to a forbidden place, as before through one
    /// to an allowed place.
    #[test]
    fn a_comparison_does_not_read_through_a_link_to_a_forbidden_place() {
        install_policy();
        let root = scratch("compare");
        let (dl, daemon, lib) = (
            root.join("downloads"),
            root.join("daemon_own"),
            root.join("library"),
        );
        for d in [&dl, &daemon, &lib] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(daemon.join("config.toml"), b"secret").unwrap();
        std::fs::write(lib.join("movie.mkv"), b"0123456789").unwrap();
        symlink(daemon.join("config.toml"), dl.join("piece.dat")).unwrap();
        symlink(&daemon, dl.join("dir")).unwrap();
        symlink(lib.join("movie.mkv"), dl.join("movie.mkv")).unwrap();
        // In blocks of two bytes, inside a larger piece.
        let holds = |p: &std::path::Path, at, want: &[u8]| {
            let piece = [b"-", want, b"-"].concat();
            let piece = PieceBytes::new(piece.chunks(2).map(Box::from).collect());
            holds_bytes(p, at, &piece, 1..1 + want.len())
        };
        for p in [dl.join("piece.dat"), dl.join("dir").join("config.toml")] {
            for guess in [b"secret", b"public"] {
                let e = holds(&p, 0, guess).expect_err("the file was read");
                assert!(e.to_string().contains("refused"), "{e}");
            }
        }
        let movie = dl.join("movie.mkv");
        assert_eq!(holds(&movie, 2, b"234").unwrap(), Some(true));
        assert_eq!(holds(&movie, 2, b"235").unwrap(), Some(false));
        assert_eq!(holds(&dl.join("none"), 0, b"x").unwrap(), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The folders a file goes into are not made through a link to a
    /// forbidden place, by a piece or by the reservation of space; through one
    /// to an allowed place they are, as before.
    #[tokio::test]
    async fn folders_are_not_created_through_a_link_to_a_forbidden_place() {
        install_policy();
        let root = scratch("folders");
        let (dl, daemon, lib) = (
            root.join("downloads"),
            root.join("daemon_own"),
            root.join("library"),
        );
        for d in [&dl, &daemon, &lib] {
            std::fs::create_dir_all(d).unwrap();
        }
        symlink(&daemon, dl.join("bad")).unwrap();
        symlink(&lib, dl.join("good")).unwrap();
        let made = |d: &std::path::Path| std::fs::read_dir(d).unwrap().count();

        let content = vec![7u8; 4096];
        let f = super::disk_tests::fixture("linkfolders", &content);
        *f.torrent.save_path.write() = dl.join("bad").join("new").join("deep");
        let piece = f.disk.write_piece(&f.torrent, 0, content.clone()).await;
        assert_eq!(made(&daemon), 0, "a piece made a folder there");
        let e = piece.unwrap_err();
        assert!(e.contains("refused"), "{e}");

        let plan = [(PathBuf::from("reserved/deep/a.bin"), 4096)];
        let reserved = preallocate(&dl.join("bad"), &plan, |_| false);
        assert_eq!(made(&daemon), 0, "the reservation made a folder there");
        let e = reserved.unwrap_err();
        assert!(e.contains("refused"), "{e}");

        *f.torrent.save_path.write() = dl.join("good").join("new").join("deep");
        assert!(f.disk.write_piece(&f.torrent, 0, content).await.unwrap());
        assert!(lib.join("new/deep/payload.bin").is_file());
        preallocate(&dl.join("good"), &plan, |_| false).unwrap();
        assert!(lib.join("reserved/deep/a.bin").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A file written and no longer in the descriptor cache is opened again to
    /// be synced: if its name now leads to a forbidden place, that file is not
    /// the one written, and its pieces are not vouched for.
    #[test]
    fn a_sync_does_not_open_through_a_link_to_a_forbidden_place() {
        install_policy();
        let root = scratch("sync");
        let (dl, daemon, lib) = (
            root.join("downloads"),
            root.join("daemon_own"),
            root.join("library"),
        );
        for d in [&dl, &daemon, &lib] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(daemon.join("config.toml"), b"secret").unwrap();
        std::fs::write(lib.join("movie.mkv"), b"0123456789").unwrap();
        symlink(daemon.join("config.toml"), dl.join("piece.dat")).unwrap();
        symlink(lib.join("movie.mkv"), dl.join("movie.mkv")).unwrap();
        let disk = DiskManager::new(16);
        let sync = |name: &str| disk.sync_files([1; 20], [(dl.join(name), vec![3, 3])].into());

        let bad = sync("piece.dat");
        assert_eq!(bad.synced, 0, "another file was synced in its place");
        assert_eq!(bad.failed.len(), 1);
        assert_eq!(bad.failed[0].pieces, [3]);
        assert!(bad.failed[0].error.contains("refused"), "{:?}", bad.failed);

        let good = sync("movie.mkv");
        assert_eq!((good.synced, good.failed.len()), (1, 0));
        // Deleted since: meant to go, nothing to say.
        let gone = sync("none");
        assert_eq!((gone.synced, gone.failed.len()), (0, 0));
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// Whether a path goes through a link, compared by name where Windows writes
/// its canonical form with a prefix and the disk's case. Pure: it runs
/// everywhere, and the Windows CI selects it with the other `win_` tests.
#[cfg(test)]
mod win_names_tests {
    use super::windows_names_differ as differ;

    #[test]
    fn win_the_verbatim_form_of_the_same_place_is_not_a_link() {
        assert!(!differ(r"C:\dl\a.bin", r"\\?\C:\dl\a.bin"));
        assert!(!differ(r"C:/dl/a.bin", r"\\?\c:\DL\a.bin"));
        assert!(!differ(r"C:\dl\", r"\\?\C:\dl"));
        assert!(!differ(r"\\host\share\a.bin", r"\\?\UNC\host\share\a.bin"));
    }

    #[test]
    fn win_another_place_is_a_link() {
        assert!(differ(r"C:\dl\dir\a.bin", r"\\?\C:\daemon_own\a.bin"));
        assert!(differ(r"C:\dl\a.bin", r"\\?\D:\dl\a.bin"));
        assert!(differ(r"\\host\share\a.bin", r"\\?\C:\a.bin"));
    }
}

/// Windows: a junction or a link in a data path is judged as a symbolic link is
/// on Unix (`link_tests`). They run only on the Windows CI job.
#[cfg(all(test, windows))]
mod win_link_tests {
    use super::*;
    use std::os::windows::fs::FileExt;

    fn install_policy() {
        set_link_policy(Some(Arc::new(|target: &std::path::Path| {
            if target.components().any(|c| c.as_os_str() == "daemon_own") {
                Err("it is in a folder of the daemon".to_string())
            } else {
                Ok(())
            }
        })));
    }

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("typhon_winlink_{}_{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::canonicalize(&d).unwrap()
    }

    /// A directory junction `link` to `target` (no privilege needed).
    fn junction(link: &std::path::Path, target: &std::path::Path) {
        let plain =
            |p: &std::path::Path| p.to_string_lossy().trim_start_matches(r"\\?\").to_string();
        let out = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J", &plain(link), &plain(target)])
            .output()
            .unwrap();
        assert!(out.status.success(), "mklink /J: {out:?}");
    }

    #[test]
    fn win_a_junction_to_a_file_of_the_daemon_is_refused() {
        install_policy();
        let root = scratch("daemon");
        let (daemon, dl) = (root.join("daemon_own"), root.join("downloads"));
        std::fs::create_dir_all(&daemon).unwrap();
        std::fs::create_dir_all(&dl).unwrap();
        std::fs::write(daemon.join("config.toml"), b"secret").unwrap();
        junction(&dl.join("dir"), &daemon);

        let w = get_or_open_rw(&dl.join("dir").join("config.toml"))
            .map(|_| ())
            .unwrap_err();
        assert!(w.to_string().contains("refused"), "{w}");
        let r = get_or_open(&dl.join("dir").join("config.toml"))
            .map(|_| ())
            .unwrap_err();
        assert!(r.to_string().contains("refused"), "{r}");
        open_rw_fresh(&dl.join("dir").join("config.toml"))
            .map(|_| ())
            .unwrap_err();
        assert_eq!(
            std::fs::read(daemon.join("config.toml")).unwrap(),
            b"secret"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Cross-seeding through a junction to an allowed place still works, and a
    /// plain file is not taken for a link.
    #[test]
    fn win_a_junction_to_an_allowed_place_and_a_plain_file_still_open() {
        install_policy();
        let root = scratch("seed");
        let (dl, lib) = (root.join("downloads"), root.join("library"));
        std::fs::create_dir_all(&dl).unwrap();
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::write(lib.join("e1.mkv"), b"abcdefghij").unwrap();
        junction(&dl.join("show"), &lib);

        let w = get_or_open_rw(&dl.join("show").join("e1.mkv")).unwrap();
        w.seek_write(b"XY", 1).unwrap();
        assert_eq!(std::fs::read(lib.join("e1.mkv")).unwrap(), b"aXYdefghij");
        let p = get_or_open_rw(&dl.join("plain.dat")).unwrap();
        p.seek_write(b"ok", 0).unwrap();
        assert_eq!(std::fs::read(dl.join("plain.dat")).unwrap(), b"ok");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Nothing is created behind a junction or a file link the policy forbids.
    #[test]
    fn win_nothing_is_created_through_a_link_to_the_daemon() {
        install_policy();
        let root = scratch("create");
        let (daemon, dl) = (root.join("daemon_own"), root.join("downloads"));
        std::fs::create_dir_all(&daemon).unwrap();
        std::fs::create_dir_all(&dl).unwrap();
        junction(&dl.join("dir"), &daemon);
        get_or_open_rw(&dl.join("dir").join("made.dat"))
            .map(|_| ())
            .unwrap_err();
        assert!(
            !daemon.join("made.dat").exists(),
            "created through the junction"
        );

        // A file link needs a privilege some accounts lack: judged when it can
        // be made.
        if std::os::windows::fs::symlink_file(daemon.join("later.dat"), dl.join("s.dat")).is_ok() {
            get_or_open_rw(&dl.join("s.dat")).map(|_| ()).unwrap_err();
            assert!(
                !daemon.join("later.dat").exists(),
                "created through the link"
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
