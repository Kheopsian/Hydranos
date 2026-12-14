//! The seven system primitives that differ between Unix and Windows.
//!
//! Each one keeps its Unix implementation byte for byte: the Linux daemon is
//! what runs in production, and a port is not a reason to change what it does.
//! The Windows side is written to the same *meaning*, not to the same call --
//! `dev_t` and an NTFS volume serial are not the same number, they are the same
//! question ("are these two paths on one filesystem?").

use std::path::Path;

// ---------------------------------------------------------------------------
// Volume identity
// ---------------------------------------------------------------------------

/// An opaque id shared by every path on one filesystem.
///
/// Only ever compared for equality -- never stored, never shown. On Unix that
/// is `st_dev`; on Windows, the volume serial number of the mount that holds
/// the path.
#[cfg(unix)]
pub fn volume_id(p: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(p).ok().map(|m| m.dev())
}

#[cfg(windows)]
pub fn volume_id(p: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{GetVolumeInformationW, GetVolumePathNameW};

    // ⚠ Existence first. GetVolumePathNameW is a LEXICAL operation: handed a
    // path that does not exist it still succeeds, walking up to the current
    // drive root and returning its serial. The Unix side goes through
    // metadata() and answers None for a path that is not there, and callers
    // lean on that -- volume_id_nearest walks up precisely because None means
    // "not here yet", and same_volume() answers false on None, which is what
    // makes a move fall back to copy instead of rename.
    std::fs::metadata(p).ok()?;
    let mut wide: Vec<u16> = p.as_os_str().encode_wide().collect();
    wide.push(0);
    // The mount root first: a serial can only be asked of a volume root, and
    // "C:\\Users\\x" is not one.
    let mut root = [0u16; 260];
    let ok = unsafe { GetVolumePathNameW(wide.as_ptr(), root.as_mut_ptr(), root.len() as u32) };
    if ok == 0 {
        return None;
    }
    let mut serial: u32 = 0;
    let ok = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            std::ptr::null_mut(),
            0,
            &mut serial,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
        )
    };
    if ok == 0 {
        return None;
    }
    Some(serial as u64)
}

/// Volume of the nearest existing ancestor.
///
/// A save path can point at a directory that has not been created yet; that is
/// not a reason to lose the torrent from its volume.
pub fn volume_id_nearest(p: &Path) -> Option<u64> {
    let mut cur = p;
    loop {
        if let Some(id) = volume_id(cur) {
            return Some(id);
        }
        cur = cur.parent()?;
    }
}

/// Are these two paths on the same filesystem?
// No caller today. Kept, not deleted: clearing lints is not the moment to drop code.
#[allow(dead_code)]
pub fn same_volume(a: &Path, b: &Path) -> bool {
    match (volume_id_nearest(a), volume_id_nearest(b)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Hard links
// ---------------------------------------------------------------------------

/// How many names this file has on disk.
///
/// ⚠ A wrong answer here is destructive, which is why Windows gets a real
/// implementation rather than a `1`. A file with more than one name is
/// hardlinked into the media library; copying and unlinking it would break
/// that link and double the space it takes. Answering "1" for a file that
/// actually has two would silently turn a safe rename into exactly that.
/// Unreadable metadata answers 1 on both platforms -- the historical Unix
/// behaviour, and the conservative one, since 1 forbids nothing.
#[cfg(unix)]
pub fn link_count(p: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(p).map(|m| m.nlink()).unwrap_or(1)
}

#[cfg(windows)]
pub fn link_count(p: &Path) -> u64 {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_NORMAL,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        OPEN_EXISTING,
    };

    let mut wide: Vec<u16> = p.as_os_str().encode_wide().collect();
    wide.push(0);
    // No access rights requested (0): the link count lives in metadata, and
    // asking for READ would fail on a file another process holds exclusively.
    // BACKUP_SEMANTICS so a directory can be opened too.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return 1;
    }
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(handle, &mut info) };
    unsafe { CloseHandle(handle) };
    if ok == 0 {
        return 1;
    }
    info.nNumberOfLinks.max(1) as u64
}

// ---------------------------------------------------------------------------
// File identity
// ---------------------------------------------------------------------------

/// What a file IS, as opposed to what it is called.
///
/// `volume` + `index` is the pair that says two names are the same bytes:
/// `(st_dev, st_ino)` on Unix, `dwVolumeSerialNumber` + `nFileIndex` on
/// Windows. Both platforms can answer; neither can be emulated by the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileId {
    pub volume: u64,
    pub index: u64,
    pub links: u64,
    pub size: u64,
    /// Whether another file shares this one's blocks (a clone). `file_id`
    /// leaves it `Unmeasured`; `file_id_measured` fills it in.
    pub sharing: BlockSharing,
}

/// Does the file share on-disk blocks with another file?
///
/// `nlink` only counts names. A file the media library obtained by cloning
/// blocks (`cp --reflink`, `FICLONE`: btrfs, XFS) keeps `nlink = 1` while its
/// bytes are held by somebody else, so it needs its own question.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BlockSharing {
    /// Nobody asked (a measurement stored before this existed, or `file_id`
    /// alone). Read exactly as before: no clone is claimed.
    #[default]
    Unmeasured,
    /// The filesystem answered and no extent is shared.
    NotShared,
    /// At least one extent is shared, or the answer failed on a filesystem
    /// that does support the question (the cautious side).
    Shared,
    /// The filesystem cannot say (ZFS, tmpfs, ...), or this is not Linux.
    Unsupported,
}

/// Identify the file a path names, WITHOUT following a symlink.
///
/// ⚠️ Deliberately different from `link_count` above, and the difference is
/// not an oversight. `link_count` asks "how many names do these bytes have",
/// so it resolves the path first -- a move has to know about the target. This
/// asks "what is the name WE hold", and a symlink we hold is a name of the
/// symlink, not of its target. Counting it as the target would credit us with
/// owning a library file we merely point at, and that arithmetic decides
/// whether a torrent is safe to delete.
#[cfg(unix)]
pub fn file_id(p: &Path) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::symlink_metadata(p).ok()?;
    if !m.is_file() {
        return None;
    }
    Some(FileId {
        volume: m.dev(),
        index: m.ino(),
        links: m.nlink(),
        size: m.size(),
        sharing: BlockSharing::Unmeasured,
    })
}

#[cfg(windows)]
pub fn file_id(p: &Path) -> Option<FileId> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        OPEN_EXISTING,
    };

    let mut wide: Vec<u16> = p.as_os_str().encode_wide().collect();
    wide.push(0);
    // Same zero-access open as `link_count` -- metadata needs no read right,
    // and asking for one fails on a file another process holds exclusively.
    // OPEN_REPARSE_POINT is what keeps a symlink from resolving, matching the
    // `symlink_metadata` on the Unix side.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(handle, &mut info) };
    unsafe { CloseHandle(handle) };
    if ok == 0 {
        return None;
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
        return None;
    }
    Some(FileId {
        volume: info.dwVolumeSerialNumber as u64,
        index: ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64,
        links: info.nNumberOfLinks.max(1) as u64,
        size: ((info.nFileSizeHigh as u64) << 32) | info.nFileSizeLow as u64,
        sharing: BlockSharing::Unmeasured,
    })
}

/// `file_id`, plus the clone question (see `block_sharing`). One stat, and at
/// most one open plus the FIEMAP calls for a file on a filesystem that answers.
pub fn file_id_measured(p: &Path, buf: &mut FiemapBuf) -> Option<FileId> {
    let mut id = file_id(p)?;
    id.sharing = block_sharing(p, id.volume, buf);
    Some(id)
}

/// Extents read per ioctl.
#[cfg(target_os = "linux")]
const FIEMAP_EXTENTS: usize = 64;

#[cfg(target_os = "linux")]
#[repr(C)]
#[derive(Clone, Copy)]
struct FiemapExtent {
    logical: u64,
    physical: u64,
    length: u64,
    reserved64: [u64; 2],
    flags: u32,
    reserved: [u32; 3],
}

#[cfg(target_os = "linux")]
#[repr(C)]
struct FiemapReq {
    start: u64,
    length: u64,
    flags: u32,
    mapped_extents: u32,
    extent_count: u32,
    reserved: u32,
    extents: [FiemapExtent; FIEMAP_EXTENTS],
}

/// The state one scanning thread keeps across files: the buffer a FIEMAP call
/// fills (allocated once, no allocation per file nor per extent) and what each
/// volume was found to support (one `statfs` per volume, not per file).
#[cfg(target_os = "linux")]
pub struct FiemapBuf {
    req: Box<FiemapReq>,
    /// `st_dev` -> does that filesystem get FIEMAP asked at all.
    volumes: std::collections::HashMap<u64, bool>,
    /// For tests: how many times the kernel was asked.
    pub ioctl_calls: u64,
    pub statfs_calls: u64,
}

#[cfg(target_os = "linux")]
impl FiemapBuf {
    pub fn new() -> Self {
        FiemapBuf {
            // SAFETY: plain integers; all-zero is a valid value.
            req: Box::new(unsafe { std::mem::zeroed() }),
            volumes: std::collections::HashMap::new(),
            ioctl_calls: 0,
            statfs_calls: 0,
        }
    }

    /// Test seam: declare what a volume supports without asking the kernel.
    #[cfg(test)]
    pub fn set_volume_supported(&mut self, volume: u64, supported: bool) {
        self.volumes.insert(volume, supported);
    }
}

#[cfg(not(target_os = "linux"))]
pub struct FiemapBuf;

#[cfg(not(target_os = "linux"))]
impl FiemapBuf {
    pub fn new() -> Self {
        FiemapBuf
    }
}

impl Default for FiemapBuf {
    fn default() -> Self {
        Self::new()
    }
}

/// The filesystems whose clones this module looks for: XFS and btrfs, the two
/// that reflink and report it. Everything else is `Unsupported` WITHOUT a
/// FIEMAP call (ZFS block cloning is not visible there, and a call on a
/// filesystem that does not know it is only cost).
#[cfg(target_os = "linux")]
fn fs_type_supports_fiemap_sharing(f_type: u32) -> bool {
    const XFS_SUPER_MAGIC: u32 = 0x5846_5342;
    const BTRFS_SUPER_MAGIC: u32 = 0x9123_683E;
    f_type == XFS_SUPER_MAGIC || f_type == BTRFS_SUPER_MAGIC
}

/// `Some(supported)`, `None` when the filesystem could not even be identified.
#[cfg(target_os = "linux")]
fn volume_supported(p: &Path, volume: u64, buf: &mut FiemapBuf) -> Option<bool> {
    if let Some(&s) = buf.volumes.get(&volume) {
        return Some(s);
    }
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
    buf.statfs_calls += 1;
    // SAFETY: zeroed `statfs` is a valid out-parameter; `c` is NUL-terminated.
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    // `f_type` is a signed 32-bit integer on 32-bit targets, where the btrfs
    // magic (high bit set) is negative: widening it to i64 would sign-extend
    // and never equal the constant. The magics are 32-bit patterns, so they
    // are compared as u32.
    let s = fs_type_supports_fiemap_sharing(st.f_type as u32);
    buf.volumes.insert(volume, s);
    Some(s)
}

/// Is any block of this file shared with another file?
///
/// Only asked on XFS and btrfs (decided by `statfs`, cached per `volume`);
/// elsewhere `Unsupported`, with no FIEMAP call. Then FIEMAP without
/// `FIEMAP_FLAG_SYNC` (no flush of somebody else's dirty data), reading the
/// whole extent list and stopping at the first shared one.
///
/// ⚠️ It says THAT an extent is shared, never with how many files nor with
/// whom. A clone of one of our own cross-seeds reads the same as a clone in
/// the media library, so the caller must take every `Shared` as held from
/// outside.
///
/// Failure goes the cautious way: an error on a filesystem that does answer
/// FIEMAP, or a file that cannot be opened, is `Shared`. Only the three
/// "no such call" errors on the first call are `Unsupported`.
#[cfg(target_os = "linux")]
pub fn block_sharing(p: &Path, volume: u64, buf: &mut FiemapBuf) -> BlockSharing {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;

    const FS_IOC_FIEMAP: u64 = 0xC020_660B;
    const FIEMAP_EXTENT_LAST: u32 = 0x1;
    const FIEMAP_EXTENT_SHARED: u32 = 0x2000;

    match volume_supported(p, volume, buf) {
        Some(true) => {}
        Some(false) => return BlockSharing::Unsupported,
        None => return BlockSharing::Shared,
    }
    let Ok(file) = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(p)
    else {
        return BlockSharing::Shared;
    };
    let fd = file.as_raw_fd();
    let mut calls = 0;
    let out = 'scan: {
        let req = &mut *buf.req;
        let mut start = 0u64;
        let mut first = true;
        loop {
            req.start = start;
            req.length = u64::MAX - start;
            req.flags = 0;
            req.mapped_extents = 0;
            req.extent_count = FIEMAP_EXTENTS as u32;
            calls += 1;
            // SAFETY: `req` is a live `struct fiemap` followed by room for
            // `extent_count` extents.
            let rc = unsafe { libc::ioctl(fd, FS_IOC_FIEMAP as _, req as *mut FiemapReq) };
            if rc < 0 {
                let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                if err == libc::EINTR {
                    continue;
                }
                break 'scan if first
                    && matches!(err, libc::EOPNOTSUPP | libc::ENOTTY | libc::EINVAL)
                {
                    BlockSharing::Unsupported
                } else {
                    BlockSharing::Shared
                };
            }
            first = false;
            let n = (req.mapped_extents as usize).min(FIEMAP_EXTENTS);
            if n == 0 {
                break 'scan BlockSharing::NotShared;
            }
            let got = &req.extents[..n];
            if got.iter().any(|e| e.flags & FIEMAP_EXTENT_SHARED != 0) {
                break 'scan BlockSharing::Shared;
            }
            if got.iter().any(|e| e.flags & FIEMAP_EXTENT_LAST != 0) {
                break 'scan BlockSharing::NotShared;
            }
            let last = &got[n - 1];
            let next = last.logical.saturating_add(last.length);
            if next <= start {
                // No progress: the rest cannot be proven unshared.
                break 'scan BlockSharing::Shared;
            }
            start = next;
        }
    };
    buf.ioctl_calls += calls;
    out
}

#[cfg(not(target_os = "linux"))]
pub fn block_sharing(_p: &Path, _volume: u64, _buf: &mut FiemapBuf) -> BlockSharing {
    BlockSharing::Unsupported
}

// ---------------------------------------------------------------------------
// Free space
// ---------------------------------------------------------------------------

/// Bytes used, total and available on the filesystem holding `path`.
///
/// Used is what the filesystem counts as taken, NOT total minus available: the
/// reserved blocks are neither available to us nor used by us, and counting
/// them as used would drain a disk that is not full.
#[cfg(unix)]
pub fn usage(path: &Path) -> Option<(u64, u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) } != 0 {
        return None;
    }
    let block = stat.f_frsize as u64;
    let total = stat.f_blocks as u64 * block;
    let used = (stat.f_blocks as u64 - stat.f_bfree as u64) * block;
    let free = stat.f_bavail as u64 * block;
    Some((used, total, free))
}

#[cfg(windows)]
pub fn usage(path: &Path) -> Option<(u64, u64, u64)> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    let mut avail: u64 = 0;
    let mut total: u64 = 0;
    let mut free: u64 = 0;
    // `avail` is what THIS user may write (quotas apply); `free` is the whole
    // volume's free space. The Unix pair is f_bavail / f_bfree and lines up:
    // available drives the decisions, free drives the "used" figure.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free) };
    if ok == 0 {
        return None;
    }
    let used = total.saturating_sub(free);
    Some((used, total, avail))
}

/// Available bytes on the filesystem holding `path`.
pub fn free_space(path: &Path) -> Option<u64> {
    usage(path).map(|(_, _, free)| free)
}

// ---------------------------------------------------------------------------
// Page size and resident set
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
fn page_size() -> u64 {
    unsafe { libc::sysconf(libc::_SC_PAGESIZE) as u64 }
}

/// Resident set size of this process, in bytes.
#[cfg(target_os = "linux")]
pub fn resident_bytes() -> Option<u64> {
    // From statm, whose second field is the resident page count. Not from
    // `VmRSS` in status: same number, more parsing.
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    Some(pages * page_size())
}

#[cfg(windows)]
pub fn resident_bytes() -> Option<u64> {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut pmc: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    pmc.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb) };
    if ok == 0 {
        return None;
    }
    // WorkingSetSize is the Windows name for the resident set.
    Some(pmc.WorkingSetSize as u64)
}

/// No /proc and no Win32: the caller treats None as "unknown", not as zero.
#[cfg(not(any(target_os = "linux", windows)))]
pub fn resident_bytes() -> Option<u64> {
    None
}

// ---------------------------------------------------------------------------
// Local date
// ---------------------------------------------------------------------------

/// Today's date in the daemon's local zone, `YYYY-MM-DD`.
///
/// Local, not UTC: the operator's day ends at midnight where they are, and the
/// container is given TZ=Europe/Paris for exactly this.
#[cfg(unix)]
pub fn local_date() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&now as *const i64, &mut tm) };
    format!(
        "{:04}-{:02}-{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday
    )
}

#[cfg(windows)]
pub fn local_date() -> String {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut st) };
    format!("{:04}-{:02}-{:02}", st.wYear, st.wMonth, st.wDay)
}

// ---------------------------------------------------------------------------
// Network filesystems
// ---------------------------------------------------------------------------

/// Is this path on a network filesystem?
///
/// SQLite's WAL needs shared memory the protocol cannot provide, so a database
/// on one of these has to be handled differently.
#[cfg(target_os = "linux")]
pub fn is_network_fs(path: &Path) -> bool {
    const NFS: i64 = 0x6969;
    const SMB: i64 = 0x517B;
    const CIFS: i64 = 0xFF534D42u32 as i64;
    const SMB2: i64 = 0xFE534D42u32 as i64;
    const FUSE: i64 = 0x65735546;

    let Ok(c_path) = std::ffi::CString::new(path.to_string_lossy().as_bytes()) else {
        return false;
    };
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c_path.as_ptr(), &mut st) } != 0 {
        return false;
    }
    matches!(st.f_type as i64, NFS | SMB | CIFS | SMB2 | FUSE)
}

#[cfg(windows)]
pub fn is_network_fs(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetVolumePathNameW};
    const DRIVE_REMOTE: u32 = 4;

    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    // A UNC path (\\server\share) has no drive letter; GetDriveTypeW answers
    // DRIVE_NO_ROOT_DIR for it, so test the prefix directly first.
    if path.to_string_lossy().starts_with(r"\\") {
        return true;
    }
    let mut root = [0u16; 260];
    if unsafe { GetVolumePathNameW(wide.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
        return false;
    }
    unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_REMOTE }
}

#[cfg(not(any(target_os = "linux", windows)))]
pub fn is_network_fs(_path: &Path) -> bool {
    false
}

// ---------------------------------------------------------------------------
// Discard (TRIM)
// ---------------------------------------------------------------------------

/// Tell the SSD under `mount` which of its blocks the filesystem no longer
/// uses, and return the byte count the filesystem writes back.
///
/// ⚠ That count is the filesystem's to define: XFS answers with the whole
/// range it walked (2.0 TB on a 79 % full 2 TB disk), not what it discarded.
/// Report it as "processed", never as "freed".
///
/// Free space only: the filesystem picks the ranges, so no live data can be
/// touched. What can go wrong is that it is refused -- `EPERM` without
/// CAP_SYS_ADMIN, `EOPNOTSUPP`/`ENOTTY` on ZFS, NFS, FUSE, a hard disk, a
/// dm-crypt without `allow_discards` -- and the error is returned for the
/// caller to say so.
///
/// ⚠ Blocking, for seconds: XFS and btrfs re-discard ALL their free space on
/// every call (19 s for 1.8 TB measured on a WD SN700). Never under a lock,
/// never on the async runtime.
#[cfg(target_os = "linux")]
pub fn trim(mount: &Path) -> std::io::Result<u64> {
    use std::os::unix::io::AsRawFd;
    // linux/fs.h: `struct fstrim_range` and `_IOWR('X', 121, struct fstrim_range)`.
    #[repr(C)]
    struct FstrimRange {
        start: u64,
        len: u64,
        minlen: u64,
    }
    const FITRIM: u32 = 0xC018_5879;
    let dir = std::fs::File::open(mount)?;
    let mut range = FstrimRange {
        start: 0,
        len: u64::MAX,
        minlen: 0,
    };
    // `as _`: the request is a c_ulong on glibc and a c_int on musl.
    if unsafe { libc::ioctl(dir.as_raw_fd(), FITRIM as _, &mut range) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // The filesystem writes its count back into `len` (see above).
    Ok(range.len)
}

/// Windows sends TRIM itself as files are deleted, and there is no FITRIM
/// elsewhere: refused like an unsupported filesystem, not faked as done.
#[cfg(not(target_os = "linux"))]
pub fn trim(_mount: &Path) -> std::io::Result<u64> {
    Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
}

/// What stands in the way of a TRIM before one is tried.
///
/// `trim` only learns it is refused when a drain has run and the ioctl comes
/// back `EPERM`: until the first drain, a switch turned on in a container
/// without the capability looked like it worked. The process can tell from
/// its own capabilities, so the Race tab says so beside the switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrimBlock {
    /// No CAP_SYS_ADMIN: a Docker container without `cap_add: SYS_ADMIN`, or
    /// a non-root process outside one.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    NoCapability,
    /// No FITRIM on this system (Windows trims as files are deleted).
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    Unsupported,
}

impl TrimBlock {
    /// The code the API sends; the page words it, in the reader's language.
    pub fn code(self) -> &'static str {
        match self {
            TrimBlock::NoCapability => "no_cap",
            TrimBlock::Unsupported => "unsupported",
        }
    }
}

/// `None` when nothing the process can see forbids a TRIM. The filesystem may
/// still refuse (ZFS, NFS, a hard disk); that is only known by trying, and the
/// last attempt says so.
#[cfg(target_os = "linux")]
pub fn trim_blocked() -> Option<TrimBlock> {
    // An unreadable status is not a refusal: say nothing rather than warn
    // about a capability the process may well have.
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    match cap_sys_admin_in(&status)? {
        true => None,
        false => Some(TrimBlock::NoCapability),
    }
}

#[cfg(not(target_os = "linux"))]
pub fn trim_blocked() -> Option<TrimBlock> {
    Some(TrimBlock::Unsupported)
}

/// Whether the effective capability set in a `/proc/<pid>/status` holds
/// CAP_SYS_ADMIN (bit 21, linux/capability.h). `None` when there is no
/// readable `CapEff` line.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn cap_sys_admin_in(status: &str) -> Option<bool> {
    const CAP_SYS_ADMIN: u32 = 21;
    let line = status.lines().find(|l| l.starts_with("CapEff:"))?;
    let mask = u64::from_str_radix(line["CapEff:".len()..].trim(), 16).ok()?;
    Some(mask & (1u64 << CAP_SYS_ADMIN) != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The masks as a real kernel writes them: Docker's default set (no
    /// SYS_ADMIN), the same set with `cap_add: SYS_ADMIN`, a privileged
    /// container, and an ordinary user with nothing.
    #[test]
    fn cap_sys_admin_is_read_from_the_effective_set() {
        let status = |eff: &str| {
            format!("Name:\thydranos\nCapInh:\t0000000000000000\nCapPrm:\t000001ffffffffff\nCapEff:\t{eff}\nCapBnd:\t000001ffffffffff\n")
        };
        assert_eq!(
            cap_sys_admin_in(&status("00000000a80425fb")),
            Some(false),
            "docker default"
        );
        assert_eq!(
            cap_sys_admin_in(&status("00000000a82425fb")),
            Some(true),
            "cap_add SYS_ADMIN"
        );
        assert_eq!(
            cap_sys_admin_in(&status("000001ffffffffff")),
            Some(true),
            "privileged"
        );
        assert_eq!(
            cap_sys_admin_in(&status("0000000000000000")),
            Some(false),
            "plain user"
        );
        // The permitted set is not what the ioctl checks.
        assert_eq!(cap_sys_admin_in("CapPrm:\t000001ffffffffff\n"), None);
        assert_eq!(cap_sys_admin_in("CapEff:\tnot-hex\n"), None);
    }

    /// A real hardlink on a real filesystem, because the whole point of
    /// `file_id` is a claim ABOUT a filesystem: a table of made-up numbers
    /// would pass on an implementation that reads the wrong struct field.
    /// Portable on purpose -- this is the test that has to run on Windows,
    /// where the identity comes from a different syscall entirely.
    fn scratch(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("hydranos-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("a writable temp dir");
        d
    }

    #[test]
    fn two_names_for_one_file_share_one_identity() {
        let dir = scratch("fileid");
        let a = dir.join("a.bin");
        let b = dir.join("b.bin");
        std::fs::write(&a, b"0123456789").expect("write");

        let first = file_id(&a).expect("the file is there");
        assert_eq!(first.links, 1, "a file just created has one name");
        assert_eq!(first.size, 10);

        std::fs::hard_link(&a, &b).expect("hard_link");
        let ai = file_id(&a).expect("still there");
        let bi = file_id(&b).expect("the new name too");

        assert_eq!(
            (ai.volume, ai.index),
            (bi.volume, bi.index),
            "two names, one set of bytes -- this pair IS the identity"
        );
        assert_eq!(ai.links, 2);
        assert_eq!(bi.links, 2);

        // And it comes back down, which is what makes the count a live fact
        // rather than a high-water mark.
        std::fs::remove_file(&b).expect("unlink");
        assert_eq!(file_id(&a).expect("a survives").links, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_separate_files_never_share_an_identity() {
        let dir = scratch("distinct");
        let a = dir.join("a.bin");
        let b = dir.join("b.bin");
        std::fs::write(&a, b"same").expect("write");
        std::fs::write(&b, b"same").expect("write");
        let ai = file_id(&a).expect("a");
        let bi = file_id(&b).expect("b");
        assert_ne!(
            (ai.volume, ai.index),
            (bi.volume, bi.index),
            "identical CONTENTS are not one file"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_directory_is_not_a_file() {
        let dir = scratch("dir");
        assert!(
            file_id(&dir).is_none(),
            "a directory's link count counts its children, which would read as \
             'someone else holds these bytes'"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_path_that_is_not_there_answers_none() {
        let missing = std::env::temp_dir().join("hydranos-no-such-file-4a9f2e");
        assert!(file_id(&missing).is_none());
    }
}

#[cfg(all(test, target_os = "linux"))]
mod reflink_tests {
    use super::*;
    use std::io::Write;
    use std::os::fd::AsRawFd;

    #[test]
    fn reflink_only_xfs_and_btrfs_are_asked() {
        assert!(fs_type_supports_fiemap_sharing(0x5846_5342));
        assert!(fs_type_supports_fiemap_sharing(0x9123_683E));
        // ZFS, tmpfs, ext4, overlayfs, NFS.
        for t in [0x2FC1_2FC1, 0x0102_1994, 0xEF53, 0x794C_7630, 0x6969] {
            assert!(!fs_type_supports_fiemap_sharing(t), "{t:#x}");
        }
    }

    /// Where `statfs.f_type` is a signed 32-bit integer (32-bit targets) the
    /// btrfs magic is NEGATIVE; it has to be compared as the bit pattern it
    /// is, not sign-extended to a wider integer.
    #[test]
    fn reflink_a_negative_i32_f_type_is_the_btrfs_magic() {
        let raw: i32 = 0x9123_683Eu32 as i32;
        assert!(raw < 0);
        assert!(fs_type_supports_fiemap_sharing(raw as u32));
        assert!(
            !fs_type_supports_fiemap_sharing(!raw as u32),
            "another negative value is not the magic"
        );
    }

    fn scratch(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("hydranos-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("a writable temp dir");
        d
    }

    /// A filesystem that does not take the question gets NO FIEMAP call, and
    /// no `statfs` either once the volume is known.
    #[test]
    fn reflink_unsupported_filesystem_gets_no_fiemap_call() {
        let dir = scratch("reflink-unsup");
        let (a, b) = (dir.join("a"), dir.join("b"));
        std::fs::write(&a, b"x").unwrap();
        std::fs::write(&b, b"y").unwrap();
        let mut buf = FiemapBuf::new();
        let vol = file_id(&a).unwrap().volume;
        buf.set_volume_supported(vol, false);
        for p in [&a, &b] {
            let id = file_id_measured(p, &mut buf).unwrap();
            assert_eq!(id.sharing, BlockSharing::Unsupported);
        }
        assert_eq!(buf.ioctl_calls, 0, "no FIEMAP on an unsupported volume");
        assert_eq!(buf.statfs_calls, 0, "the volume was already known");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reflink_one_statfs_per_volume_not_per_file() {
        let dir = scratch("reflink-statfs");
        let mut buf = FiemapBuf::new();
        for i in 0..5 {
            let p = dir.join(format!("f{i}"));
            std::fs::write(&p, b"x").unwrap();
            file_id_measured(&p, &mut buf).unwrap();
        }
        assert_eq!(buf.statfs_calls, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn ficlone(dst: &std::fs::File, src: &std::fs::File) -> std::io::Result<()> {
        const FICLONE: u64 = 0x4004_9409;
        let rc = unsafe { libc::ioctl(dst.as_raw_fd(), FICLONE as _, src.as_raw_fd()) };
        if rc < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    fn ficlone_range(
        dst: &std::fs::File,
        src: &std::fs::File,
        off: u64,
        len: u64,
    ) -> std::io::Result<()> {
        const FICLONERANGE: u64 = 0x4020_940D;
        #[repr(C)]
        struct Range {
            src_fd: i64,
            src_offset: u64,
            src_length: u64,
            dest_offset: u64,
        }
        let r = Range {
            src_fd: src.as_raw_fd() as i64,
            src_offset: off,
            src_length: len,
            dest_offset: off,
        };
        let rc = unsafe { libc::ioctl(dst.as_raw_fd(), FICLONERANGE as _, &r as *const Range) };
        if rc < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    fn written(path: &std::path::Path, blocks: usize) -> std::fs::File {
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path)
            .unwrap();
        let block: Vec<u8> = (0..4096).map(|i| (i % 251) as u8).collect();
        for _ in 0..blocks {
            f.write_all(&block).unwrap();
        }
        f.sync_all().unwrap();
        f
    }

    fn sharing_of(p: &std::path::Path, buf: &mut FiemapBuf) -> BlockSharing {
        file_id_measured(p, buf).unwrap().sharing
    }

    /// On a real reflink filesystem (XFS, btrfs), or not at all. Set
    /// `FIEMAP_TEST_DIR` to a directory on one; unset, this says so and
    /// returns, and if it is set the test FAILS when a clone cannot be made.
    #[test]
    fn reflink_real_filesystem() {
        let Some(base) = std::env::var_os("FIEMAP_TEST_DIR") else {
            eprintln!("reflink_real_filesystem: SKIPPED (FIEMAP_TEST_DIR not set)");
            return;
        };
        let dir = std::path::Path::new(&base).join(format!("reflink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("FIEMAP_TEST_DIR is writable");
        let mut buf = FiemapBuf::new();

        // Whole-file clone.
        let (a, b, alone) = (dir.join("a"), dir.join("b"), dir.join("alone"));
        let fa = written(&a, 256);
        let _fl = written(&alone, 256);
        assert_eq!(sharing_of(&a, &mut buf), BlockSharing::NotShared);
        let fb = std::fs::File::create(&b).unwrap();
        ficlone(&fb, &fa).expect("FICLONE failed: FIEMAP_TEST_DIR must be XFS reflink=1 or btrfs");
        fb.sync_all().unwrap();
        assert_eq!(sharing_of(&a, &mut buf), BlockSharing::Shared, "the source");
        assert_eq!(sharing_of(&b, &mut buf), BlockSharing::Shared, "the clone");
        assert_eq!(sharing_of(&alone, &mut buf), BlockSharing::NotShared);

        // A clone of one range only.
        let (c, d) = (dir.join("c"), dir.join("d"));
        let fc = written(&c, 2048);
        let fd = written(&d, 2048);
        assert_eq!(sharing_of(&c, &mut buf), BlockSharing::NotShared);
        ficlone_range(&fd, &fc, 4096 * 1024, 4096 * 64).expect("FICLONERANGE failed");
        fd.sync_all().unwrap();
        assert_eq!(
            sharing_of(&c, &mut buf),
            BlockSharing::Shared,
            "partial source"
        );
        assert_eq!(
            sharing_of(&d, &mut buf),
            BlockSharing::Shared,
            "partial clone"
        );

        // The shared extent is far past the first FIEMAP buffer: the list has
        // to be read to its end.
        let (e, f) = (dir.join("e"), dir.join("f"));
        let fe = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&e)
            .unwrap();
        let block = vec![7u8; 4096];
        for i in 0..300u64 {
            std::os::unix::fs::FileExt::write_all_at(&fe, &block, i * 8192).unwrap();
        }
        fe.sync_all().unwrap();
        let ff = std::fs::File::create(&f).unwrap();
        let before = buf.ioctl_calls;
        assert_eq!(sharing_of(&e, &mut buf), BlockSharing::NotShared);
        assert!(
            buf.ioctl_calls - before > 1,
            "300 extents need several calls"
        );
        ficlone_range(&ff, &fe, 299 * 8192, 4096).expect("FICLONERANGE (last block) failed");
        ff.sync_all().unwrap();
        let before = buf.ioctl_calls;
        assert_eq!(
            sharing_of(&e, &mut buf),
            BlockSharing::Shared,
            "late extent"
        );
        assert!(buf.ioctl_calls - before > 1, "found past the first buffer");

        // The guard of a `shared_blocks` rule sees a clone made after the scan.
        let g = dir.join("g");
        let fg = written(&g, 16);
        assert!(crate::linkindex::guard_shared_blocks(std::slice::from_ref(&g)).is_ok());
        let fh = std::fs::File::create(dir.join("h")).unwrap();
        ficlone(&fh, &fg).expect("FICLONE failed");
        fh.sync_all().unwrap();
        let refused = crate::linkindex::guard_shared_blocks(std::slice::from_ref(&g));
        assert!(refused.is_err(), "a file cloned since the scan must refuse");
        // The existing links guard is not concerned with blocks: unchanged.
        let cached = crate::linkindex::LinkFacts {
            external_links: 0,
            link_count: 1,
            freeable_bytes: 4096 * 16,
            data_missing: false,
            shared_blocks: None,
        };
        assert!(crate::linkindex::guard(&[g], &dir, &cached).is_ok());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
