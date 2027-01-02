use sha1::{Digest, Sha1};
use std::path::PathBuf;

use super::meta::{FileEntry, InfoHash, TorrentMeta};

/// Parse a .torrent file and extract metadata.
/// Decode a torrent path/name byte string. Prefer UTF-8; fall back to Latin-1
/// (ISO-8859-1) for legacy non-UTF-8 names (FR scene CP1252 accents). Latin-1 decode
/// is lossless (0xE9 -> '\u{e9}') and NEVER yields an empty component. Previously
/// `filter_map(as_string)` DROPPED non-UTF-8 path parts, leaving an empty PathBuf, so
/// the engine wrote to the parent dir -> `Is a directory` retry-storm (saturated the
/// RPC semaphore, blocked all adds). See feedback_typhon_latin1_path_ddos.
pub fn decode_path_str(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => bytes.iter().map(|&b| b as char).collect(),
    }
}

/// Why `name` cannot be written as a file or folder name on Windows, if it
/// cannot: a device name (`CON`, `NUL`, `COM1`, ..., with or without an
/// extension), a character Win32 forbids (which also covers an alternate
/// data stream, `name:stream`), or a trailing dot or space, which Win32
/// strips so the write lands on another name. Pure, so it is tested on every
/// platform; `check_contained` applies it only where it matters.
pub(crate) fn windows_name_problem(name: &str) -> Option<&'static str> {
    if name.chars().any(|c| c < ' ' || "<>:\"|?*\\".contains(c)) {
        return Some("holds a character Windows does not allow in a name (or a stream suffix)");
    }
    if name.ends_with(['.', ' ']) {
        return Some("ends with a dot or a space, which Windows strips");
    }
    // The device name is what comes before the first dot, spaces trimmed.
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ');
    let up = stem.to_ascii_uppercase();
    let numbered = |p: &str| {
        up.strip_prefix(p).is_some_and(|d| {
            let mut it = d.chars();
            matches!(
                (it.next(), it.next()),
                (Some('0'..='9' | '\u{b9}' | '\u{b2}' | '\u{b3}'), None)
            )
        })
    };
    if matches!(
        up.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || numbered("COM")
        || numbered("LPT")
    {
        return Some("is a reserved device name on Windows");
    }
    None
}

/// A file path from the metainfo, relative to the save path: only plain names.
/// With `windows`, names Windows cannot write faithfully are refused too:
/// they are valid on Linux, so a Linux build takes them.
fn check_contained(rel: &std::path::Path, windows: bool) -> Result<(), String> {
    use std::path::Component;
    if rel.as_os_str().is_empty() {
        return Err("unsafe path in torrent: a file has no name".into());
    }
    for c in rel.components() {
        match c {
            Component::Normal(n) => {
                if windows {
                    if let Some(why) = windows_name_problem(&n.to_string_lossy()) {
                        return Err(format!(
                            "unsafe path in torrent: {:?} {why}",
                            n.to_string_lossy()
                        ));
                    }
                }
            }
            _ => {
                return Err(format!(
                    "unsafe path in torrent: {:?} would be written outside the download folder",
                    rel.display().to_string()
                ))
            }
        }
    }
    Ok(())
}

/// Where a file of the torrent lands, relative to the save path, checked.
///
/// In a multi-file torrent the file's own path must name something: an empty
/// one, or one of only `""` and `.`, joined onto the folder is the folder
/// itself, and every write to it fails.
fn check_file(
    name: &str,
    path: &std::path::Path,
    multi_file: bool,
    windows: bool,
) -> Result<(), String> {
    use std::path::Component;
    if multi_file {
        if !path.components().any(|c| matches!(c, Component::Normal(_))) {
            return Err("unsafe path in torrent: a file has no name".into());
        }
        check_contained(&std::path::Path::new(name).join(path), windows)
    } else {
        check_contained(path, windows)
    }
}

/// The extra checks of a torrent being ADDED, never of one read back from the
/// store (`parse_torrent_bytes` stays as lenient as it was, so a torrent
/// already held keeps loading, checking and seeding):
///
/// - a folder of files with no name is refused: it would make the save path
///   itself the torrent's folder, and whatever is done to "the torrent's
///   folder" (a removal with data tidying empty folders) is then done to it;
/// - two files with data under one path are refused: each piece would check,
///   and the file on disk would hold the one written last;
/// - with `windows`, names Windows cannot write faithfully are refused
///   (`windows_name_problem`).
pub fn check_new_torrent_with(meta: &TorrentMeta, windows: bool) -> Result<(), String> {
    if meta.multi_file && meta.name.is_empty() {
        return Err("unsafe path in torrent: a folder of files has no name".into());
    }
    let mut seen = std::collections::HashSet::new();
    for f in &meta.files {
        check_file(&meta.name, &f.path, meta.multi_file, windows)?;
        // A leading `.` is the one part of a path that names nothing and that
        // comparing two paths does not skip. An empty file is never written.
        let path = f.path.strip_prefix(".").unwrap_or(&f.path);
        if f.length > 0 && !seen.insert(path) {
            return Err(format!(
                "two files of this torrent have the same path: {}",
                path.display()
            ));
        }
    }
    Ok(())
}

/// `check_new_torrent_with`, with the Windows rules where this runs on Windows.
pub fn check_new_torrent(meta: &TorrentMeta) -> Result<(), String> {
    check_new_torrent_with(meta, cfg!(windows))
}

/// The keys of the info dict that say what the torrent is.
const INFO_KEYS: [&[u8]; 8] = [
    b"file tree",
    b"files",
    b"length",
    b"meta version",
    b"name",
    b"piece length",
    b"pieces",
    b"private",
];

/// Longest file or folder name taken on an add, in bytes. No filesystem holds
/// a longer one: 1023 is ZFS with long names on, most stop at 255, and the 255
/// characters of NTFS are at most 765 bytes.
const MAX_NAME_BYTES: usize = 1023;

/// Most bytes the paths of one torrent may take once written out in full. A
/// folder's name is written once in the metainfo and repeated in the path of
/// every file below it, so a few megabytes could otherwise ask for hundreds of
/// gigabytes. Half a million files of 250-byte paths fit.
const MAX_PATHS_BYTES: usize = 128 * 1024 * 1024;

/// Refused on a torrent being added: a key that defines the torrent given
/// twice, a file list no filesystem can hold (`check_new_file_list`), and a v2
/// torrent whose piece layers are missing or do not hash to the info dict's
/// roots: BEP 52 requires them, and without them no piece can ever be checked.
///
/// One of `INFO_KEYS` twice: we read the last one, another client or the
/// tracker may read the first, so the same info hash would stand for two
/// different torrents.
pub fn check_new_info_keys(data: &[u8]) -> Result<(), String> {
    let info_raw = find_info_raw(data)?;
    let mut seen: Vec<&[u8]> = Vec::new();
    for entry in raw_entries(&info_raw) {
        let (key, _) = entry?;
        if !INFO_KEYS.contains(&key) {
            continue;
        }
        if seen.contains(&key) {
            return Err(format!(
                "the info dict gives {:?} twice",
                String::from_utf8_lossy(key)
            ));
        }
        seen.push(key);
    }
    let info = bencode_decode(&info_raw)?;
    check_new_file_list(&info)?;
    if info.as_dict().is_some_and(|i| i.get("pieces").is_none()) {
        v2_piece_table(data)?;
    }
    Ok(())
}

/// Refused on a torrent being added: a name longer than any filesystem holds,
/// paths past `MAX_PATHS_BYTES` in all, or a key given twice in a file's entry
/// (as in the info dict, two readers would not see the same files).
fn check_new_file_list(info: &BencodeValue) -> Result<(), String> {
    let info = info.as_dict().ok_or("info is not a dict")?;
    let name = info.get("name").and_then(|n| n.as_bytes()).unwrap_or(&[]);
    let name = name_len(name)?;
    let (mut files, mut paths) = (0usize, 0usize);
    if info.get("pieces").is_some() {
        let list = info.get("files").and_then(|f| f.as_list()).unwrap_or(&[]);
        for file in list {
            files += 1;
            if let BencodeValue::Dict(entries) = file {
                no_repeat(entries, |k| matches!(k, "length" | "path" | "attr"))?;
            }
            let file = file.as_dict().ok_or("file entry not dict")?;
            let parts = file.get("path").and_then(|p| p.as_list()).unwrap_or(&[]);
            for part in parts.iter().filter_map(|p| p.as_bytes()) {
                paths = paths.saturating_add(name_len(part)? + 1);
            }
        }
    } else if let Some(tree) = info.get("file tree") {
        check_new_tree(tree, 0, &mut files, &mut paths)?;
    }
    if paths.saturating_add(files.saturating_mul(name)) > MAX_PATHS_BYTES {
        return Err("the file paths of this torrent are too long in all".into());
    }
    Ok(())
}

/// `check_new_file_list` for a v2 `file tree`: the files below `node`, whose
/// own path takes `prefix` bytes, are added to `files` and `paths`. The path of
/// a folder counts as well, as it does in `PathRoom`: a torrent accepted here
/// must never be read back with short names in place of its own.
fn check_new_tree(
    node: &BencodeValue,
    prefix: usize,
    files: &mut usize,
    paths: &mut usize,
) -> Result<(), String> {
    let BencodeValue::Dict(entries) = node else {
        return Err("file tree node is not a dict".into());
    };
    no_repeat(entries, |_| true)?;
    for (name, child) in entries {
        let path = prefix.saturating_add(name_len(name.as_bytes())? + 1);
        *paths = paths.saturating_add(path);
        let is_file = matches!(child, BencodeValue::Dict(c) if c.iter().any(|(k, _)| k.is_empty()));
        if is_file {
            *files += 1;
            if let BencodeValue::Dict(c) = child {
                no_repeat(c, |_| true)?;
                for (_, leaf) in c {
                    if let BencodeValue::Dict(leaf) = leaf {
                        no_repeat(leaf, |k| matches!(k, "length" | "pieces root"))?;
                    }
                }
            }
        } else {
            check_new_tree(child, path, files, paths)?;
        }
    }
    Ok(())
}

/// Refused: two entries of one dict under the same key, among the keys `of`
/// picks.
fn no_repeat(entries: &[(String, BencodeValue)], of: fn(&str) -> bool) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();
    for (key, _) in entries.iter().filter(|(k, _)| of(k)) {
        if !seen.insert(key.as_str()) {
            return Err(format!("the file list gives {key:?} twice"));
        }
    }
    Ok(())
}

/// The length of a name from the metainfo, refused if it, or a part of it
/// between slashes, is past `MAX_NAME_BYTES`.
fn name_len(name: &[u8]) -> Result<usize, String> {
    match name.split(|&b| b == b'/').map(<[u8]>::len).max() {
        Some(n) if n > MAX_NAME_BYTES => Err(format!(
            "a name in this torrent is too long: {n} bytes, {MAX_NAME_BYTES} at most"
        )),
        _ => Ok(name.len()),
    }
}

/// The torrent's name as it is held. Whatever lists the files puts it in front
/// of every path, so one no filesystem holds is cut when `files` copies of it
/// would pass `MAX_PATHS_BYTES`: a torrent already held keeps loading.
fn held_name(mut name: String, files: usize) -> String {
    if name.len() > 255 && name.len().saturating_mul(files) > MAX_PATHS_BYTES {
        let end = (0..=200).rev().find(|&i| name.is_char_boundary(i));
        name.truncate(end.unwrap_or(0));
        name.push_str("-cut");
    }
    name
}

/// `parse_torrent_bytes` plus the checks of a torrent being added.
pub fn parse_new_torrent_bytes(data: &[u8]) -> Result<TorrentMeta, String> {
    let meta = parse_torrent_bytes(data)?;
    check_new_torrent(&meta)?;
    check_new_info_keys(data)?;
    Ok(meta)
}

pub fn parse_torrent_file(path: &str) -> Result<TorrentMeta, String> {
    let data = std::fs::read(path).map_err(|e| format!("read {}: {}", path, e))?;
    parse_torrent_bytes(&data)
}

pub fn parse_torrent_bytes(data: &[u8]) -> Result<TorrentMeta, String> {
    let value = bencode_decode(data)?;
    let dict = value.as_dict().ok_or("torrent is not a dict")?;

    // Extract info dict and compute info_hash
    let info_raw = find_info_raw(data)?;
    let info_hash = sha1_hash(&info_raw);

    let info = dict
        .get("info")
        .ok_or("missing info dict")?
        .as_dict()
        .ok_or("info is not a dict")?;

    // BEP 52, v2 only: no v1 `pieces`, a `file tree` instead. A hybrid has
    // both and is read below as the v1 torrent it also is -- its v1 hashes
    // cover every byte, alignment padding included.
    let is_v2 = info.get("meta version").and_then(|v| v.as_int()) == Some(2);
    if is_v2 && info.get("pieces").is_none() {
        return parse_v2(data, dict, &info, &info_raw);
    }

    // Piece length. Read as an i64: a bare `as u32` turned 0 into a torrent
    // that never completes, -1 into 4 GiB, and 2^32 + 16384 into 16384.
    let piece_length = info
        .get("piece length")
        .ok_or("missing piece length")?
        .as_int()
        .ok_or("piece length not int")?;
    let piece_length = u32::try_from(piece_length)
        .ok()
        .filter(|&p| p > 0 && p <= MAX_PIECE_LENGTH)
        .ok_or_else(|| format!("piece length {piece_length} out of range"))?;

    // Pieces (concatenated 20-byte SHA1 hashes)
    let pieces_raw = info
        .get("pieces")
        .ok_or("missing pieces")?
        .as_bytes()
        .ok_or("pieces not bytes")?;
    if pieces_raw.len() % 20 != 0 {
        return Err("pieces length not multiple of 20".into());
    }
    let num_hashes = (pieces_raw.len() / 20) as u64;

    // Name
    let name = decode_path_str(
        info.get("name")
            .ok_or("missing name")?
            .as_bytes()
            .ok_or("name not bytes")?,
    );

    // Private
    let private = is_private(&info_raw);

    // Files
    let (files, total_size, multi_file) = if let Some(file_list) = info.get("files") {
        // Multi-file torrent
        let file_list = file_list.as_list().ok_or("files not list")?;
        let mut files = Vec::new();
        let mut offset = 0u64;
        for f in file_list {
            let fd = f.as_dict().ok_or("file entry not dict")?;
            let length = file_length(fd.get("length").ok_or("missing file length")?)?;
            let path_parts = fd
                .get("path")
                .ok_or("missing file path")?
                .as_list()
                .ok_or("file path not list")?;
            let path: PathBuf = path_parts
                .iter()
                .filter_map(|p| p.as_bytes())
                .map(decode_path_str)
                .collect();
            // BEP 47 padding: zeros that align the next file to a piece. Part
            // of the stream -- the offsets and the v1 hashes count them --
            // but never a file on disk. Kept as a gap between two files,
            // which `map_block` reads as zeros and never writes.
            let attr = fd.get("attr").and_then(|a| a.as_bytes()).unwrap_or(&[]);
            let is_pad = attr.contains(&b'p') || path.starts_with(".pad");
            if !is_pad {
                files.push(FileEntry {
                    path,
                    offset,
                    length,
                });
            }
            offset = offset.checked_add(length).ok_or("file lengths overflow")?;
        }
        (files, offset, true)
    } else {
        // Single-file torrent
        let length = file_length(info.get("length").ok_or("missing length")?)?;
        let path = PathBuf::from(&name);
        (
            vec![FileEntry {
                path,
                offset: 0,
                length,
            }],
            length,
            false,
        )
    };
    let name = held_name(name, files.len());

    // One hash per piece of the stream, no more, no fewer: every offset the
    // engine computes from here on assumes it.
    if total_size.div_ceil(piece_length as u64) != num_hashes {
        return Err(format!(
            "{num_hashes} piece hashes for {total_size} bytes in pieces of {piece_length}"
        ));
    }
    let num_pieces = u32::try_from(num_hashes).map_err(|_| "too many pieces")?;

    // Every file must stay inside the torrent's folder. The names come from
    // whoever made the .torrent, and joined onto a save path, `..` climbs out
    // of it and an absolute component replaces it outright: a torrent naming
    // `../../etc/cron.d/x` would be downloaded THERE. Refused rather than
    // rewritten -- a legitimate torrent never contains either, and a silently
    // renamed file is one the other seeders' layout no longer matches.
    for f in &files {
        check_file(&name, &f.path, multi_file, false)?;
    }

    let (trackers, url_list) = trackers_and_seeds(&dict);

    Ok(TorrentMeta {
        info_hash,
        name,
        num_pieces,
        piece_length,
        total_size,
        files,
        trackers,
        url_list,
        private,
        multi_file,
        info_dict_len: info_raw.len() as u32,
        v2: false,
        renames: Default::default(),
    })
}

/// Whether the info dict marks the torrent private (BEP 27): any `private`
/// integer but 0, in any of its entries if the key is repeated. Read strictly
/// as `1`, or from the last entry alone, a torrent its tracker holds as private
/// would be announced to the DHT and to peer exchange.
fn is_private(info_raw: &[u8]) -> bool {
    raw_entries(info_raw)
        .map_while(Result::ok)
        .any(|(key, value)| key == b"private" && value.first() == Some(&b'i') && value != b"i0e")
}

/// A file length from the metainfo: an integer that fits a u64.
fn file_length(v: &BencodeValue) -> Result<u64, String> {
    let n = v.as_int().ok_or("file length not int")?;
    u64::try_from(n).map_err(|_| format!("negative file length {n}"))
}

/// Longest tracker address read from a torrent, in bytes. Servers stop at 8 KiB
/// for a whole request line; the list sits outside the info dict, and an
/// address is repeated in every announce and in the error of a failed one.
const MAX_TRACKER_URL: usize = 8192;

/// Trackers and web seeds: the same keys, v1 or v2.
///
/// BEP 19 web seeds: the key is either a single string or a list of them;
/// Internet Archive ships two (the collection URL and the storage node that
/// currently holds the item).
fn trackers_and_seeds(dict: &BencodeDict) -> (Vec<Vec<String>>, Vec<String>) {
    let tracker = |u: &BencodeValue| {
        u.as_string()
            .filter(|s| s.len() <= MAX_TRACKER_URL)
            .map(String::from)
    };
    let mut trackers = Vec::new();
    if let Some(tiers) = dict.get("announce-list").and_then(|v| v.as_list()) {
        for tier in tiers {
            if let Some(urls) = tier.as_list() {
                let t: Vec<String> = urls.iter().filter_map(tracker).collect();
                if !t.is_empty() {
                    trackers.push(t);
                }
            }
        }
    }
    if trackers.is_empty() {
        if let Some(url) = dict.get("announce").and_then(tracker) {
            trackers.push(vec![url]);
        }
    }
    let mut url_list = Vec::new();
    if let Some(ul) = dict.get("url-list") {
        if let Some(s) = ul.as_string() {
            url_list.push(s.to_string());
        } else if let Some(items) = ul.as_list() {
            url_list.extend(items.iter().filter_map(|u| u.as_string()).map(String::from));
        }
    }
    (trackers, clean_url_list(url_list))
}

/// The largest piece length a torrent may declare: 256 MiB, covering ultra-large
/// multi-hundred-GiB archival torrents (e.g. 256 MiB pieces) while still bounding
/// memory. A piece is held whole in memory while it downloads, is read whole by
/// a recheck, and is admitted past the download budget when nothing else is in
/// flight, so a piece length is a memory figure the torrent's author chooses: a
/// 100-byte `.torrent` could otherwise declare 4 GiB.
pub const MAX_PIECE_LENGTH: u32 = 256 * 1024 * 1024;

/// Most web seeds one torrent may name. The `url-list` sits outside the info
/// dict, so anyone relaying a `.torrent` can lengthen it; every entry is a
/// host this client would send ranged GETs to.
pub const MAX_WEBSEEDS: usize = 8;

/// Longest web seed address, in bytes. The address of every file is built from
/// it, and no server takes a longer one.
const MAX_WEBSEED_URL: usize = 4096;

/// A `url-list` as the client will use it: no empty entry, none past
/// `MAX_WEBSEED_URL`, no repeat, and at most `MAX_WEBSEEDS`, in the order
/// given.
fn clean_url_list(raw: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for u in raw {
        if u.is_empty() || u.len() > MAX_WEBSEED_URL || out.contains(&u) {
            continue;
        }
        out.push(u);
        if out.len() == MAX_WEBSEEDS {
            break;
        }
    }
    out
}

/// One file of a v2 `file tree`, in tree order.
struct V2File {
    path: PathBuf,
    length: u64,
    root: Option<[u8; 32]>,
}

/// What is left of `MAX_PATHS_BYTES` while a file tree is read.
struct PathRoom {
    left: usize,
    stand_ins: usize,
}

impl PathRoom {
    /// `prefix/name`, or a short name of its own once the room is spent. A
    /// torrent already held keeps loading, with every file it has; an add of
    /// such a torrent is refused by `check_new_file_list`.
    fn join(&mut self, prefix: &std::path::Path, name: &str) -> PathBuf {
        let len = prefix.as_os_str().len() + name.len() + 1;
        match self.left.checked_sub(len) {
            Some(left) => {
                self.left = left;
                prefix.join(name)
            }
            None => {
                self.stand_ins += 1;
                PathBuf::from(format!("long-path-{}", self.stand_ins))
            }
        }
    }
}

fn walk_file_tree(
    node: &BencodeValue,
    prefix: &std::path::Path,
    room: &mut PathRoom,
    out: &mut Vec<V2File>,
) -> Result<(), String> {
    let BencodeValue::Dict(entries) = node else {
        return Err("file tree node is not a dict".into());
    };
    for (name, child) in entries {
        let child_dict = child.as_dict().ok_or("file tree entry is not a dict")?;
        let path = room.join(prefix, name);
        match child_dict.get("") {
            // A file: its properties under the empty key.
            Some(leaf) => {
                let leaf = leaf.as_dict().ok_or("file entry is not a dict")?;
                let length = leaf
                    .get("length")
                    .and_then(|l| l.as_int())
                    .ok_or("file without length")?;
                if length < 0 {
                    return Err("negative file length".into());
                }
                let root = match leaf.get("pieces root").and_then(|r| r.as_bytes()) {
                    Some(r) if r.len() == 32 => {
                        let mut h = [0u8; 32];
                        h.copy_from_slice(r);
                        Some(h)
                    }
                    Some(_) => return Err("pieces root is not 32 bytes".into()),
                    None if length > 0 => return Err("a non-empty file has no pieces root".into()),
                    None => None,
                };
                out.push(V2File {
                    path,
                    length: length as u64,
                    root,
                });
            }
            None => walk_file_tree(child, &path, room, out)?,
        }
    }
    Ok(())
}

fn v2_files(info: &BencodeDict) -> Result<Vec<V2File>, String> {
    let tree = info
        .get("file tree")
        .ok_or("v2 torrent without a file tree")?;
    let mut files = Vec::new();
    let mut room = PathRoom {
        left: MAX_PATHS_BYTES,
        stand_ins: 0,
    };
    walk_file_tree(tree, std::path::Path::new(""), &mut room, &mut files)?;
    if files.is_empty() {
        return Err("empty file tree".into());
    }
    Ok(files)
}

/// A v2-only torrent (BEP 52).
///
/// Its identity everywhere a 20-byte hash goes -- handshake, trackers, DHT,
/// the store -- is the SHA-256 of the info dict, truncated to 20 bytes, as
/// BEP 52 specifies. Every file starts on a piece boundary; the gap after a
/// file's last byte is alignment, read as zeros and never stored, exactly as
/// the pad files of a hybrid are.
fn parse_v2(
    data: &[u8],
    dict: BencodeDict,
    info: &BencodeDict,
    info_raw: &[u8],
) -> Result<TorrentMeta, String> {
    use sha2::{Digest, Sha256};
    let full: [u8; 32] = Sha256::digest(info_raw).into();
    let mut info_hash = [0u8; 20];
    info_hash.copy_from_slice(&full[..20]);

    let piece_length = info
        .get("piece length")
        .and_then(|v| v.as_int())
        .ok_or("missing piece length")?;
    if piece_length < 16384
        || (piece_length as u64).count_ones() != 1
        || piece_length > MAX_PIECE_LENGTH as i64
    {
        return Err(
            "a v2 piece length is a power of two between 16 KiB and the largest piece length taken"
                .into(),
        );
    }
    let pl = piece_length as u64;
    let name = decode_path_str(
        info.get("name")
            .and_then(|v| v.as_bytes())
            .ok_or("missing name")?,
    );
    let private = is_private(info_raw);

    let mut tree = v2_files(info)?;
    let name = held_name(name, tree.len());
    // One file at the top of the tree is a single-file torrent: the file sits
    // at the save path under its own name, as a v1 single-file one does.
    let multi_file = !(tree.len() == 1 && tree[0].path.components().count() == 1);
    let mut files = Vec::with_capacity(tree.len());
    let mut pos = 0u64;
    let mut end = 0u64;
    for f in &mut tree {
        files.push(FileEntry {
            // Moved, not copied: the paths are what a file list weighs.
            path: std::mem::take(&mut f.path),
            offset: pos,
            length: f.length,
        });
        if f.length > 0 {
            end = pos.checked_add(f.length).ok_or("file lengths overflow")?;
            pos = end
                .div_ceil(pl)
                .checked_mul(pl)
                .ok_or("file lengths overflow")?;
        }
    }
    for f in &files {
        check_file(&name, &f.path, multi_file, false)?;
    }
    // The piece count comes from the declared sizes alone, and the picker is
    // sized from it: a few hundred bytes naming one huge file would otherwise
    // allocate gigabytes. A real torrent stays far below the ceiling.
    let pieces = end.div_ceil(pl);
    if pieces > MAX_V2_PIECES {
        return Err(format!(
            "{pieces} pieces is past the {MAX_V2_PIECES} a torrent may have"
        ));
    }
    let num_pieces = u32::try_from(pieces).map_err(|_| "too many pieces")?;
    // In a .torrent file (`piece layers` present) every file of more than one
    // piece must come with its layer, one hash per piece: the size is then
    // backed by bytes the sender supplied. A bare info dict (magnet metadata)
    // has no layers to check against; the ceiling bounds that case.
    let layers = piece_layers(data)?;
    if !layers.is_empty() {
        for (f, entry) in tree.iter().zip(&files).filter(|(f, _)| f.length > pl) {
            let want = f.length.div_ceil(pl).saturating_mul(32);
            let have = f.root.and_then(|r| layers.get(&r)).map(|l| l.len() as u64);
            if have != Some(want) {
                return Err(format!(
                    "the piece layer of {} does not match its size",
                    entry.path.display()
                ));
            }
        }
    }
    let (trackers, url_list) = trackers_and_seeds(&dict);
    Ok(TorrentMeta {
        info_hash,
        name,
        num_pieces,
        piece_length: pl as u32,
        total_size: end,
        files,
        trackers,
        url_list,
        private,
        multi_file,
        info_dict_len: info_raw.len() as u32,
        v2: true,
        renames: Default::default(),
    })
}

/// Most pieces a v2 torrent may declare (see `parse_v2`).
const MAX_V2_PIECES: u64 = 1 << 22;

/// Skip one bencoded value, returning where the next one starts.
fn skip_value(data: &[u8], pos: usize) -> Result<usize, String> {
    match data.get(pos) {
        Some(b'd') | Some(b'l') => find_dict_end(data, pos),
        Some(b'i') => {
            let e = data[pos..]
                .iter()
                .position(|&b| b == b'e')
                .ok_or("unterminated int")?;
            Ok(pos + e + 1)
        }
        Some(b'0'..=b'9') => raw_string(data, pos).map(|(_, end)| end),
        _ => Err("bad value".into()),
    }
}

/// A bencoded string at `pos`: its bytes and where it ends.
fn raw_string(data: &[u8], pos: usize) -> Result<(&[u8], usize), String> {
    let c = data[pos..]
        .iter()
        .position(|&b| b == b':')
        .ok_or("bad string")?;
    let len: usize = std::str::from_utf8(&data[pos..pos + c])
        .map_err(|_| "bad string")?
        .parse()
        .map_err(|_| "bad string")?;
    let start = pos + c + 1;
    let end = start.checked_add(len).ok_or("string past the end")?;
    let bytes = data.get(start..end).ok_or("string past the end")?;
    Ok((bytes, end))
}

/// The entries of a raw dict as (key, raw value), repeats included: the
/// decoder's map keeps only the last of each key.
fn raw_entries(dict: &[u8]) -> impl Iterator<Item = Result<(&[u8], &[u8]), String>> {
    let mut i = 1;
    std::iter::from_fn(move || {
        if i >= dict.len() || dict[i] == b'e' {
            return None;
        }
        let entry = raw_string(dict, i).and_then(|(key, at)| {
            let end = skip_value(dict, at)?;
            let value = dict.get(at..end).ok_or("value past the end")?;
            i = end;
            Ok((key, value))
        });
        if entry.is_err() {
            i = dict.len();
        }
        Some(entry)
    })
}

/// `piece layers`, read with its keys as the raw 32 bytes they are: the
/// general decoder turns keys into text, and a SHA-256 is not text.
fn piece_layers(data: &[u8]) -> Result<std::collections::HashMap<[u8; 32], Vec<u8>>, String> {
    let mut out = std::collections::HashMap::new();
    if data.first() != Some(&b'd') {
        return Err("torrent is not a dict".into());
    }
    let mut i = 1;
    while i < data.len() && data[i] != b'e' {
        let (key, after) = raw_string(data, i)?;
        if key == b"piece layers" {
            if data.get(after) != Some(&b'd') {
                return Err("piece layers is not a dict".into());
            }
            let mut j = after + 1;
            while j < data.len() && data[j] != b'e' {
                let (k, v_at) = raw_string(data, j)?;
                let (v, next) = raw_string(data, v_at)?;
                if k.len() == 32 {
                    let mut h = [0u8; 32];
                    h.copy_from_slice(k);
                    out.insert(h, v.to_vec());
                }
                j = next;
            }
            return Ok(out);
        }
        i = skip_value(data, after)?;
    }
    Ok(out)
}

/// What each piece of a v2 torrent is checked against, in piece order.
///
/// A file of more than one piece takes its hashes from `piece layers`, which
/// is checked against the file's `pieces root` first: the layers sit outside
/// the info dict, so the info hash does not vouch for them -- the root does.
pub fn v2_piece_table(data: &[u8]) -> Result<Vec<crate::torrent::merkle::PieceCheck>, String> {
    use crate::torrent::merkle::{self, PieceCheck, BLOCK};
    let value = bencode_decode(data)?;
    let dict = value.as_dict().ok_or("torrent is not a dict")?;
    let info = dict
        .get("info")
        .and_then(|i| i.as_dict())
        .ok_or("missing info dict")?;
    let pl = info
        .get("piece length")
        .and_then(|v| v.as_int())
        .ok_or("missing piece length")? as u64;
    let layers = piece_layers(data)?;
    let per_piece = (pl / BLOCK as u64) as usize;
    // The root of a subtree of zero leaves, one piece wide: what stands for
    // the pieces past the end of a file when its layer is checked.
    let mut pad = [0u8; 32];
    let mut w = 1;
    while w < per_piece {
        pad = merkle_pair(&pad, &pad);
        w *= 2;
    }
    let mut out = Vec::new();
    for f in v2_files(&info)? {
        let Some(root) = f.root else { continue };
        let n = f.length.div_ceil(pl) as usize;
        if f.length <= pl {
            out.push(PieceCheck {
                hash: root,
                data_len: f.length as u32,
                leaves: merkle::small_file_leaves(f.length) as u32,
            });
            continue;
        }
        let layer = layers
            .get(&root)
            .ok_or_else(|| format!("no piece layer for {}", f.path.display()))?;
        if layer.len() != n * 32 {
            return Err(format!(
                "the piece layer of {} has {} hashes, expected {n}",
                f.path.display(),
                layer.len() / 32
            ));
        }
        let mut level: Vec<[u8; 32]> = layer.chunks(32).map(|c| c.try_into().unwrap()).collect();
        level.resize(n.next_power_of_two(), pad);
        while level.len() > 1 {
            level = level.chunks(2).map(|p| merkle_pair(&p[0], &p[1])).collect();
        }
        if level[0] != root {
            return Err(format!(
                "the piece layer of {} does not hash to its pieces root",
                f.path.display()
            ));
        }
        for (j, h) in layer.chunks(32).enumerate() {
            let data_len = (f.length - j as u64 * pl).min(pl);
            out.push(PieceCheck {
                hash: h.try_into().unwrap(),
                data_len: data_len as u32,
                leaves: per_piece as u32,
            });
        }
    }
    Ok(out)
}

fn merkle_pair(a: &[u8; 32], b: &[u8; 32]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(a);
    h.update(b);
    h.finalize().into()
}

fn sha1_hash(data: &[u8]) -> InfoHash {
    let mut hasher = Sha1::new();
    hasher.update(data);
    let result = hasher.finalize();
    let mut hash = [0u8; 20];
    hash.copy_from_slice(&result);
    hash
}

/// Extract the raw bencoded info dict from the torrent data.
/// Read a .torrent from disk and return just its raw info dict bytes, for
/// serving BEP 9. Deliberately re-read rather than cached: this runs only when
/// a peer asks, which is rare next to the cost of holding every dict in memory.
/// Read just the piece hashes back out of a `.torrent` on disk.
///
/// The hashes are 20 bytes per piece and dominate a torrent file: measured
/// across 4000 production torrents they are 91.7% of the bytes, averaging
/// 20.1 KiB each. Holding them resident for every torrent cost 4.2 GB on the
/// 205k-torrent instance, and only two call sites ever read them -- both of
/// them verifying a piece we just read or wrote, both already doing disk I/O
/// and a SHA-1 over the whole piece, so one file read is lost in the noise.
///
/// A pure seeder never calls this at all: serving a piece does not verify it.
/// The piece hash table of a metainfo held in memory.
///
/// The bytes come from the store, which keys them by info-hash, so there is
/// no path to name in the errors -- the caller knows which torrent it asked
/// for. See `TorrentState::piece_hash`.
pub fn piece_hashes_from_bytes(data: &[u8]) -> Result<Vec<[u8; 20]>, String> {
    let info_raw = find_info_raw(data)?;
    let dict = bencode_decode(&info_raw).map_err(|e| format!("info dict: {}", e))?;
    let dict = dict.as_dict().ok_or("info is not a dict")?;
    let raw = dict
        .get("pieces")
        .ok_or("missing pieces")?
        .as_bytes()
        .ok_or("pieces not bytes")?;
    if raw.len() % 20 != 0 {
        return Err("pieces length not multiple of 20".into());
    }
    Ok(raw
        .chunks(20)
        .map(|c| {
            let mut h = [0u8; 20];
            h.copy_from_slice(c);
            h
        })
        .collect())
}

#[cfg(test)]
pub fn piece_hashes_from_file(path: &str) -> Result<Vec<[u8; 20]>, String> {
    let info_raw = info_dict_from_file(path)?;
    let dict = bencode_decode(&info_raw).map_err(|e| format!("{}: info dict: {}", path, e))?;
    let dict = dict
        .as_dict()
        .ok_or_else(|| format!("{}: info is not a dict", path))?;
    let raw = dict
        .get("pieces")
        .ok_or_else(|| format!("{}: missing pieces", path))?
        .as_bytes()
        .ok_or_else(|| format!("{}: pieces not bytes", path))?;
    if raw.len() % 20 != 0 {
        return Err(format!("{}: pieces length not multiple of 20", path));
    }
    Ok(raw
        .chunks(20)
        .map(|c| {
            let mut h = [0u8; 20];
            h.copy_from_slice(c);
            h
        })
        .collect())
}

/// The raw info dict of a metainfo held in memory, for BEP 9.
pub fn info_dict_from_bytes(data: &[u8]) -> Result<Vec<u8>, String> {
    find_info_raw(data)
}

#[cfg(test)]
pub fn info_dict_from_file(path: &str) -> Result<Vec<u8>, String> {
    let data = std::fs::read(path).map_err(|e| format!("read {}: {}", path, e))?;
    find_info_raw(&data)
}

/// The raw bytes of the top-level `info` value, for the info_hash.
///
/// Walks the OUTER dict key by key and returns the value under the real `info`
/// key. It must never scan for the bytes `4:info` across the whole file: a
/// `comment` (or any string that sorts before `info`) can embed `4:infod...e`
/// and steal the identity of another torrent, or embed a length that loops the
/// scanner. Reading each value by its declared length skips such strings whole.
///
/// A second `info` key is refused: the hash would name the first while the
/// decoder's map keeps the last, so the torrent would carry one identity and
/// another's files.
fn find_info_raw(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.first() != Some(&b'd') {
        return Err("torrent is not a dict".into());
    }
    let mut found: Option<(usize, usize)> = None;
    let mut i = 1;
    while i < data.len() && data[i] != b'e' {
        let (key, after) = raw_string(data, i)?;
        let end = skip_value(data, after)?;
        if key == b"info" {
            if found.is_some() {
                return Err("torrent has two info dicts".into());
            }
            if data.get(after) != Some(&b'd') {
                return Err("info value is not a dict".into());
            }
            found = Some((after, end));
        }
        i = end;
    }
    let (start, end) = found.ok_or("cannot find info dict")?;
    Ok(data[start..end].to_vec())
}

/// Depth beyond which a bencode structure is refused rather than recursed into
/// or walked. Matches the peer decoder's cap; a legitimate .torrent never nests
/// anywhere near this.
const MAX_BENCODE_DEPTH: i32 = 100;

fn find_dict_end(data: &[u8], start: usize) -> Result<usize, String> {
    let mut depth = 0i32;
    let mut i = start;
    while i < data.len() {
        match data[i] {
            b'd' | b'l' => {
                depth += 1;
                if depth > MAX_BENCODE_DEPTH {
                    return Err("bencode nested too deep".into());
                }
                i += 1;
            }
            b'i' => {
                i += 1;
                while i < data.len() && data[i] != b'e' {
                    i += 1;
                }
                i += 1; // skip 'e'
            }
            b'e' => {
                depth -= 1;
                i += 1;
                if depth == 0 {
                    return Ok(i);
                }
            }
            b'0'..=b'9' => {
                let num_start = i;
                while i < data.len() && data[i] != b':' {
                    i += 1;
                }
                let len_str = std::str::from_utf8(&data[num_start..i])
                    .map_err(|_| "invalid string length")?;
                let len: usize = len_str.parse().map_err(|_| "invalid string length")?;
                // checked: a forged huge length must not wrap `i` backwards and
                // spin the scanner forever (release has no overflow-checks).
                i = i
                    .checked_add(1)
                    .and_then(|x| x.checked_add(len))
                    .ok_or("string length overflow")?;
            }
            _ => return Err(format!("unexpected byte {} at {}", data[i], i)),
        }
    }
    Err("unterminated dict".into())
}

// ── Minimal bencode decoder ──

#[derive(Debug, Clone)]
pub enum BencodeValue {
    Int(i64),
    Bytes(Vec<u8>),
    List(Vec<BencodeValue>),
    Dict(Vec<(String, BencodeValue)>),
}

use std::collections::HashMap;

impl BencodeValue {
    pub fn as_int(&self) -> Option<i64> {
        if let BencodeValue::Int(v) = self {
            Some(*v)
        } else {
            None
        }
    }
    pub fn as_bytes(&self) -> Option<&[u8]> {
        if let BencodeValue::Bytes(v) = self {
            Some(v)
        } else {
            None
        }
    }
    pub fn as_string(&self) -> Option<&str> {
        if let BencodeValue::Bytes(v) = self {
            std::str::from_utf8(v).ok()
        } else {
            None
        }
    }
    pub fn as_list(&self) -> Option<&[BencodeValue]> {
        if let BencodeValue::List(v) = self {
            Some(v)
        } else {
            None
        }
    }
    pub fn as_dict(&self) -> Option<BencodeDict<'_>> {
        if let BencodeValue::Dict(v) = self {
            let map: HashMap<&str, &BencodeValue> =
                v.iter().map(|(k, v)| (k.as_str(), v)).collect();
            Some(BencodeDict(map))
        } else {
            None
        }
    }
}

pub struct BencodeDict<'a>(HashMap<&'a str, &'a BencodeValue>);

impl<'a> BencodeDict<'a> {
    pub fn get(&self, key: &str) -> Option<&'a BencodeValue> {
        self.0.get(key).copied()
    }
}

/// Max bencode nesting depth. A hostile tracker response or a forged `.torrent`
/// can be nothing but opening tokens (`llll...`); decoding it recursively would
/// overflow the stack and abort the whole process. Real metainfo and tracker
/// replies nest only a handful deep, so this ceiling is never reached by honest
/// data.
const MAX_DEPTH: usize = 100;

/// Most values one document may decode to. Depth does not bound breadth: an
/// empty list is 2 bytes on the wire and 32 or more in memory, so a 64 MiB add
/// body of them cost gigabytes. A torrent spends a handful of values per file,
/// so this is room for several hundred thousand files.
const MAX_VALUES: usize = 4_000_000;

pub fn bencode_decode(data: &[u8]) -> Result<BencodeValue, String> {
    let mut left = MAX_VALUES;
    let (val, _) = decode_value(data, 0, 0, &mut left)?;
    Ok(val)
}

/// `left` is how many more values the document may hold.
fn decode_value(
    data: &[u8],
    pos: usize,
    depth: usize,
    left: &mut usize,
) -> Result<(BencodeValue, usize), String> {
    if depth >= MAX_DEPTH {
        return Err("bencode nested too deep".into());
    }
    *left = left.checked_sub(1).ok_or("bencode holds too many values")?;
    if pos >= data.len() {
        return Err("unexpected end of data".into());
    }
    match data[pos] {
        b'i' => decode_int(data, pos),
        b'l' => decode_list(data, pos, depth, left),
        b'd' => decode_dict(data, pos, depth, left),
        b'0'..=b'9' => decode_string(data, pos),
        b => Err(format!("unexpected byte '{}' at {}", b as char, pos)),
    }
}

fn decode_int(data: &[u8], pos: usize) -> Result<(BencodeValue, usize), String> {
    let end = data[pos + 1..]
        .iter()
        .position(|&b| b == b'e')
        .ok_or("unterminated int")?;
    let s = std::str::from_utf8(&data[pos + 1..pos + 1 + end]).map_err(|_| "invalid int")?;
    let v: i64 = s.parse().map_err(|_| "invalid int")?;
    Ok((BencodeValue::Int(v), pos + 1 + end + 1))
}

fn decode_string(data: &[u8], pos: usize) -> Result<(BencodeValue, usize), String> {
    let colon = data[pos..]
        .iter()
        .position(|&b| b == b':')
        .ok_or("unterminated string length")?;
    let len_str =
        std::str::from_utf8(&data[pos..pos + colon]).map_err(|_| "invalid string length")?;
    let len: usize = len_str.parse().map_err(|_| "invalid string length")?;
    let start = pos + colon + 1;
    let end = start.checked_add(len).ok_or("string length overflow")?;
    if end > data.len() {
        return Err("string extends past end".into());
    }
    Ok((BencodeValue::Bytes(data[start..end].to_vec()), end))
}

fn decode_list(
    data: &[u8],
    pos: usize,
    depth: usize,
    left: &mut usize,
) -> Result<(BencodeValue, usize), String> {
    let mut items = Vec::new();
    let mut i = pos + 1;
    while i < data.len() && data[i] != b'e' {
        let (val, next) = decode_value(data, i, depth + 1, left)?;
        items.push(val);
        i = next;
    }
    // Ran off the end: a truncated list, not a short one.
    if i >= data.len() {
        return Err("unterminated list".into());
    }
    Ok((BencodeValue::List(items), i + 1))
}

fn decode_dict(
    data: &[u8],
    pos: usize,
    depth: usize,
    left: &mut usize,
) -> Result<(BencodeValue, usize), String> {
    let mut items = Vec::new();
    let mut i = pos + 1;
    while i < data.len() && data[i] != b'e' {
        let (key_val, next) = decode_string(data, i)?;
        let key = match key_val {
            // BEP-3: bencode dict keys are byte strings, NOT required to be UTF-8. BT v2 /
            // hybrid torrents (BEP-52) use raw 32-byte SHA-256 merkle roots as keys in the
            // root `piece layers` dict. Lossy-decode so v1/hybrid torrents parse instead of
            // being rejected. Safe: info_hash is computed from raw bytes (find_info_raw, not
            // re-encoded) and every lookup uses a known-ASCII key, so binary keys are never
            // read by name (collisions in the lookup map are harmless).
            BencodeValue::Bytes(b) => String::from_utf8_lossy(&b).into_owned(),
            _ => return Err("dict key not string".into()),
        };
        let (val, next2) = decode_value(data, next, depth + 1, left)?;
        items.push((key, val));
        i = next2;
    }
    if i >= data.len() {
        return Err("unterminated dict".into());
    }
    Ok((BencodeValue::Dict(items), i + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deeply_nested_bencode_is_rejected_not_overflow() {
        // A hostile tracker reply or forged .torrent of nothing but `l` must
        // error out before it can overflow the stack and abort the process.
        let bomb = vec![b'l'; 200_000];
        assert!(bencode_decode(&bomb).is_err());
    }

    /// A top-level dict cut off before its closing `e` (a partial download, a
    /// truncated store file) is read to its last byte and refused cleanly: the
    /// scan must stop at the end of the data, not index one past it.
    #[test]
    fn find_info_raw_on_a_truncated_head_dict_errors_instead_of_indexing_past_the_end() {
        // Complete pairs, no info key, no closing `e`.
        let e = find_info_raw(b"d3:foo3:bar").expect_err("no info dict");
        assert!(e.contains("cannot find info dict"), "{e}");
        // A key whose value is the last thing in the data.
        assert!(find_info_raw(b"d1:ai1e").is_err());
        // The info dict is found even when the head is cut after it.
        assert_eq!(find_info_raw(b"d4:infod1:ai1eee").unwrap(), b"d1:ai1ee");
        assert_eq!(find_info_raw(b"d4:infod1:ai1ee").unwrap(), b"d1:ai1ee");
    }

    /// Depth does not bound breadth: a flat run of empty lists is refused once
    /// it passes the ceiling, in a list or as dict values.
    #[test]
    fn a_flat_run_of_values_is_capped() {
        let list = |n: usize| format!("l{}e", "le".repeat(n)).into_bytes();
        // The outer list is a value too.
        assert!(bencode_decode(&list(MAX_VALUES - 1)).is_ok());
        let e = bencode_decode(&list(MAX_VALUES)).expect_err("over the ceiling");
        assert!(e.contains("too many values"), "{e}");
        let dict = format!("d{}e", "0:le".repeat(MAX_VALUES)).into_bytes();
        assert!(bencode_decode(&dict).is_err());
    }

    #[test]
    fn huge_string_length_does_not_panic() {
        // A length that overflows start + len must error, not panic on slice.
        assert!(bencode_decode(b"99999999999999999999:x").is_err());
    }

    /// A torrent whose info dict ends with `extra`, entries as written.
    fn with_info_extra(extra: &str) -> Vec<u8> {
        format!(
            "d4:infod6:lengthi1e4:name1:a12:piece lengthi16384e6:pieces20:AAAAAAAAAAAAAAAAAAAA{extra}ee"
        )
        .into_bytes()
    }

    /// Any non-zero `private` is private, and a second entry saying 0 does not
    /// undo it.
    #[test]
    fn a_private_flag_other_than_zero_is_private() {
        let private = |extra: &str| {
            parse_torrent_bytes(&with_info_extra(extra))
                .unwrap()
                .private
        };
        for yes in [
            "7:privatei1e",
            "7:privatei2e",
            "7:privatei-1e",
            "7:privatei1e7:privatei0e",
            "7:privatei0e7:privatei1e",
        ] {
            assert!(private(yes), "{yes}");
        }
        assert!(!private(""));
        assert!(!private("7:privatei0e"));
    }

    /// A key that defines the torrent, given twice, is refused on an add; one
    /// already held keeps loading, and an unknown key may repeat.
    #[test]
    fn a_repeated_info_key_is_refused_on_an_add_only() {
        for twice in [
            "7:privatei1e7:privatei0e",
            "4:name1:b",
            "12:piece lengthi16384e",
        ] {
            let t = with_info_extra(twice);
            parse_torrent_bytes(&t).expect("a held torrent still loads");
            let e = parse_new_torrent_bytes(&t).unwrap_err();
            assert!(e.contains("twice"), "{e}");
        }
        parse_new_torrent_bytes(&with_info_extra("7:privatei1e")).unwrap();
        parse_new_torrent_bytes(&with_info_extra("6:source1:x6:source1:y")).unwrap();
    }

    /// A torrent from its name and file list, lengths computed.
    fn with_paths(name: &str, files: &[&[&str]]) -> Vec<u8> {
        let mut info = Vec::new();
        if files.is_empty() {
            info.extend_from_slice(b"d6:lengthi1e");
        } else {
            info.extend_from_slice(b"d5:filesl");
            for parts in files {
                info.extend_from_slice(b"d6:lengthi1e4:pathl");
                for p in *parts {
                    info.extend_from_slice(format!("{}:{p}", p.len()).as_bytes());
                }
                info.extend_from_slice(b"ee");
            }
            info.push(b'e');
        }
        info.extend_from_slice(format!("4:name{}:{name}", name.len()).as_bytes());
        info.extend_from_slice(b"12:piece lengthi16384e6:pieces20:");
        info.extend_from_slice(&[7u8; 20]);
        info.push(b'e');
        let mut b = b"d4:info".to_vec();
        b.extend_from_slice(&info);
        b.push(b'e');
        b
    }

    fn refused(bytes: &[u8]) -> String {
        match parse_torrent_bytes(bytes) {
            Ok(m) => panic!("accepted a torrent that escapes its folder: {:?}", m.files),
            Err(e) => e,
        }
    }

    #[test]
    fn a_file_path_that_climbs_out_is_refused() {
        let e = refused(&with_paths("show", &[&["..", "..", "etc", "cron.d", "x"]]));
        assert!(e.contains("unsafe path"), "{e}");
        refused(&with_paths(
            "show",
            &[&["ok.bin"], &["sub", "..", "..", "x"]],
        ));
    }

    #[test]
    fn an_absolute_component_is_refused() {
        refused(&with_paths("show", &[&["/etc", "passwd"]]));
        refused(&with_paths("show", &[&["a/../../x"]]));
    }

    #[test]
    fn a_name_that_climbs_out_is_refused() {
        refused(&with_paths("..", &[]));
        refused(&with_paths("../x.bin", &[]));
        refused(&with_paths("..", &[&["a.bin"]]));
        refused(&with_paths("/abs", &[]));
    }

    /// A file whose path names nothing resolves to the torrent's own folder.
    #[test]
    fn a_file_without_a_name_is_refused() {
        for parts in [&[][..], &[""], &["."], &["", "."]] {
            let e = refused(&with_paths("show", &[parts]));
            assert!(e.contains("no name"), "{parts:?}: {e}");
        }
        let m = parse_torrent_bytes(&with_paths("show", &[&["", "e01.mkv"]]))
            .expect("an empty component before a name is harmless");
        assert_eq!(m.files[0].path, std::path::PathBuf::from("e01.mkv"));
        // v2: a file under the empty name at the top of the tree.
        let mut t = b"d4:infod".to_vec();
        t.extend(bstr(b"file tree"));
        t.extend(b"d0:d0:d6:lengthi10e");
        t.extend(bstr(b"pieces root"));
        t.extend(bstr(&[3u8; 32]));
        t.extend(b"eee");
        t.extend(b"12:meta versioni2e4:name1:x12:piece lengthi16384eee");
        assert!(parse_torrent_bytes(&t).unwrap_err().contains("no name"));
    }

    #[test]
    fn ordinary_nested_paths_still_parse() {
        let m = parse_torrent_bytes(&with_paths(
            "Show S01",
            &[&["e01.mkv"], &["Extras", "making of.mkv"]],
        ))
        .expect("a normal torrent");
        assert_eq!(m.files.len(), 2);
        parse_torrent_bytes(&with_paths("file..name.v2.bin", &[]))
            .expect("dots inside a name are fine");
        parse_torrent_bytes(&with_paths("show", &[&[".hidden"]]))
            .expect("a dotfile is a plain name");
    }

    /// Smallest legal single-file torrent, with `n` piece hashes. Info keys
    /// stay in the bencode-required sorted order: length, name, piece length,
    /// pieces.
    fn torrent_bytes(n: usize) -> (Vec<u8>, Vec<[u8; 20]>) {
        let mut hashes = Vec::new();
        let mut pieces = Vec::new();
        for i in 0..n {
            let h = [i as u8; 20];
            hashes.push(h);
            pieces.extend_from_slice(&h);
        }
        let mut b = Vec::new();
        b.extend_from_slice(b"d8:announce19:http://tracker/annc");
        b.extend_from_slice(b"4:infod");
        b.extend_from_slice(format!("6:lengthi{}e", n * 16384).as_bytes());
        b.extend_from_slice(b"4:name8:some.bin");
        b.extend_from_slice(b"12:piece lengthi16384e");
        b.extend_from_slice(format!("6:pieces{}:", pieces.len()).as_bytes());
        b.extend_from_slice(&pieces);
        b.extend_from_slice(b"ee");
        (b, hashes)
    }

    /// ⭐ The `url-list` is outside the info dict, so whoever relays a torrent
    /// can lengthen it: a repeat names no new host, and the list is capped.
    #[test]
    fn the_web_seed_list_is_deduplicated_and_capped() {
        let (mut bytes, _) = torrent_bytes(1);
        bytes.pop(); // the outer dict's `e`: the list goes after the info dict
        bytes.extend_from_slice(b"8:url-listl");
        let mut add = |u: &str| bytes.extend_from_slice(format!("{}:{}", u.len(), u).as_bytes());
        for _ in 0..2000 {
            add("http://198.51.100.7/f/");
        }
        for i in 0..40 {
            add(&format!("http://203.0.113.{i}/"));
        }
        bytes.extend_from_slice(b"ee");
        let m = parse_torrent_bytes(&bytes).expect("parses");
        assert!(
            m.url_list.len() <= MAX_WEBSEEDS,
            "{} mirrors",
            m.url_list.len()
        );
        let mut seen = m.url_list.clone();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), m.url_list.len(), "no entry twice");
        assert_eq!(m.url_list[0], "http://198.51.100.7/f/");
    }

    /// Single-file v1 torrent of one piece of `pl` bytes.
    fn one_piece_torrent(pl: u64) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(b"d4:infod");
        b.extend_from_slice(format!("6:lengthi{pl}e").as_bytes());
        b.extend_from_slice(b"4:name8:some.bin");
        b.extend_from_slice(format!("12:piece lengthi{pl}e").as_bytes());
        b.extend_from_slice(b"6:pieces20:");
        b.extend_from_slice(&[7u8; 20]);
        b.extend_from_slice(b"ee");
        b
    }

    /// ⭐ A piece is held whole in memory, so its length is a memory figure the
    /// torrent's author picks: an absurd one is refused, a large honest one
    /// is not.
    #[test]
    fn an_absurd_piece_length_is_refused_and_a_large_honest_one_is_not() {
        for pl in [u32::MAX as u64, 1 << 31, (MAX_PIECE_LENGTH as u64) + 1] {
            let e = parse_torrent_bytes(&one_piece_torrent(pl)).expect_err("too large");
            assert!(e.contains("piece length"), "{e}");
        }
        for pl in [
            16384u64,
            16 << 20,
            64 << 20,
            128 << 20,
            256 << 20,
            MAX_PIECE_LENGTH as u64,
        ] {
            let m = parse_torrent_bytes(&one_piece_torrent(pl)).expect("an honest length");
            assert_eq!(m.piece_length as u64, pl);
        }
        let v = v2_torrent(65536, &[("a.bin", 10)]);
        let huge = String::from_utf8_lossy(&v.torrent)
            .replace("piece lengthi65536e", "piece lengthi2147483648e");
        assert!(
            parse_torrent_bytes(huge.as_bytes()).is_err(),
            "a v2 piece length has the same ceiling"
        );
    }

    fn write_temp(name: &str, bytes: &[u8]) -> String {
        let mut p = std::env::temp_dir();
        p.push(format!(
            "typhon-test-{}-{}.torrent",
            std::process::id(),
            name
        ));
        std::fs::write(&p, bytes).unwrap();
        p.to_string_lossy().into_owned()
    }

    /// Parsing keeps the piece COUNT and drops the 20-byte hashes: that is the
    /// 4.2 GB the engine used to hold resident for 205k torrents.
    #[test]
    fn parsing_keeps_the_count_not_the_hashes() {
        let (bytes, hashes) = torrent_bytes(7);
        let meta = parse_torrent_bytes(&bytes).unwrap();
        assert_eq!(meta.num_pieces(), 7);
        assert_eq!(hashes.len(), 7);
        // TorrentMeta has no field able to hold them any more; the only way
        // back to the hashes is the file.
        assert_eq!(std::mem::size_of_val(&meta.num_pieces), 4);
    }

    /// The lazy loader must return exactly what the parser saw.
    #[test]
    fn piece_hashes_round_trip_through_the_file() {
        let (bytes, hashes) = torrent_bytes(5);
        let path = write_temp("roundtrip", &bytes);
        let loaded = piece_hashes_from_file(&path).unwrap();
        assert_eq!(loaded, hashes, "loaded hashes differ from the ones written");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn missing_file_is_an_error_not_an_empty_table() {
        let err = piece_hashes_from_file("/nonexistent/nope.torrent").unwrap_err();
        assert!(err.contains("read"), "unexpected error: {}", err);
    }

    // --- BEP 47 / BEP 52 --------------------------------------------------

    fn bstr(b: &[u8]) -> Vec<u8> {
        let mut o = format!("{}:", b.len()).into_bytes();
        o.extend_from_slice(b);
        o
    }

    /// A hybrid-style v1 torrent with a pad file between its two files.
    fn padded(pl: u64) -> Vec<u8> {
        let mut info = b"d5:filesl".to_vec();
        info.extend(b"d6:lengthi100e4:pathl5:a.bineed4:attr1:p6:lengthi");
        info.extend(format!("{}e4:pathl4:.pad3:924ee", pl - 100).as_bytes());
        info.extend(b"d6:lengthi10e4:pathl5:b.bineee");
        info.extend(b"4:name3:set12:piece lengthi");
        info.extend(format!("{pl}e6:pieces40:").as_bytes());
        info.extend([1u8; 40]);
        info.push(b'e');
        let mut b = b"d4:info".to_vec();
        b.extend(info);
        b.push(b'e');
        b
    }

    /// A pad file is part of the stream, never a file: the next file starts
    /// after it, and nothing named `.pad` is in the list.
    #[test]
    fn a_pad_file_is_a_gap_not_a_file() {
        let m = parse_torrent_bytes(&padded(16384)).unwrap();
        assert_eq!(m.files.len(), 2);
        assert_eq!((m.files[0].offset, m.files[1].offset), (0, 16384));
        assert!(m.files.iter().all(|f| !f.path.starts_with(".pad")));
        let ops = m.map_block(0, 0, 16384);
        assert_eq!(ops.len(), 2);
        assert!(!ops[0].pad && ops[0].length == 100);
        assert!(
            ops[1].pad && ops[1].length == 16384 - 100,
            "the rest of piece 0 is padding"
        );
        let ops = m.map_block(1, 0, 10);
        assert_eq!(
            (ops.len(), ops[0].pad, ops[0].file_offset),
            (1, false, 0),
            "piece 1 is b.bin"
        );
    }

    struct V2 {
        torrent: Vec<u8>,
        files: Vec<(String, Vec<u8>)>,
    }

    /// A v2-only torrent built by BEP 52's rules, piece layers included.
    fn v2_torrent(pl: usize, files: &[(&str, usize)]) -> V2 {
        use crate::torrent::merkle::{root, small_file_leaves, BLOCK};
        let mut tree = b"d".to_vec();
        let mut layers = Vec::new();
        let mut out_files = Vec::new();
        let mut sorted: Vec<_> = files.to_vec();
        sorted.sort();
        for (i, (name, len)) in sorted.iter().enumerate() {
            let data: Vec<u8> = (0..*len).map(|j| ((j * 7 + i * 13) % 251) as u8).collect();
            let per_piece = pl / BLOCK;
            let (rt, layer) = if *len <= pl {
                (root(&data, small_file_leaves(*len as u64)), None)
            } else {
                let pieces: Vec<[u8; 32]> = data.chunks(pl).map(|c| root(c, per_piece)).collect();
                let total_leaves = (len.div_ceil(BLOCK)).next_power_of_two();
                (root(&data, total_leaves), Some(pieces.concat()))
            };
            tree.extend(bstr(name.as_bytes()));
            tree.extend(b"d0:d6:lengthi");
            tree.extend(format!("{len}e").as_bytes());
            tree.extend(bstr(b"pieces root"));
            tree.extend(bstr(&rt));
            tree.extend(b"ee");
            if let Some(l) = layer {
                layers.push((rt, l));
            }
            out_files.push((name.to_string(), data));
        }
        tree.push(b'e');
        let mut info = b"d".to_vec();
        info.extend(bstr(b"file tree"));
        info.extend(tree);
        info.extend(b"12:meta versioni2e4:name3:set12:piece lengthi");
        info.extend(format!("{pl}ee").as_bytes());
        layers.sort();
        let mut t = b"d4:info".to_vec();
        t.extend(info);
        t.extend(bstr(b"piece layers"));
        t.push(b'd');
        for (k, v) in layers {
            t.extend(bstr(&k));
            t.extend(bstr(&v));
        }
        t.extend(b"ee");
        V2 {
            torrent: t,
            files: out_files,
        }
    }

    /// ⭐ Every piece of a v2 torrent is aligned to its file and checks
    /// against its merkle hash; the identity is the truncated SHA-256.
    #[test]
    fn a_v2_torrent_reads_and_every_piece_checks() {
        use sha2::{Digest, Sha256};
        let pl = 65536;
        let v = v2_torrent(
            pl,
            &[
                ("a.bin", 100),
                ("b.bin", 3 * 16384 + 5),
                ("c.bin", 3 * pl + 1000),
            ],
        );
        let m = parse_torrent_bytes(&v.torrent).expect("v2 parses");
        assert!(m.v2 && m.multi_file);
        let info = find_info_raw(&v.torrent).unwrap();
        assert_eq!(
            m.info_hash[..],
            Sha256::digest(&info)[..20],
            "the truncated SHA-256"
        );
        let offs: Vec<u64> = m.files.iter().map(|f| f.offset).collect();
        assert_eq!(
            offs,
            vec![0, pl as u64, 2 * pl as u64],
            "each file on a piece boundary"
        );
        assert_eq!(m.num_pieces, 1 + 1 + 4);

        let table = v2_piece_table(&v.torrent).expect("layers check out");
        assert_eq!(table.len(), 6);
        // Rebuild each piece as `map_block` lays it out and check it.
        let mut stream = vec![0u8; m.total_size as usize];
        for (f, (_, data)) in m.files.iter().zip(&v.files) {
            stream[f.offset as usize..f.offset as usize + data.len()].copy_from_slice(data);
        }
        for p in 0..m.num_pieces {
            let start = p as usize * pl;
            let piece = &stream[start..start + m.piece_size(p) as usize];
            assert!(table[p as usize].matches(piece), "piece {p}");
        }
        let mut bad = stream[..pl].to_vec();
        bad[5] ^= 1;
        assert!(!table[0].matches(&bad));
    }

    /// The piece layers are outside the info dict: one that does not hash
    /// to its file's pieces root is refused, not trusted.
    #[test]
    fn a_tampered_piece_layer_is_refused() {
        let v = v2_torrent(16384, &[("big.bin", 5 * 16384)]);
        let mut t = v.torrent.clone();
        let at = t.windows(12).position(|w| w == b"piece layers").unwrap();
        let last = t.len() - 3;
        assert!(at < last);
        t[last] ^= 0xff;
        assert!(v2_piece_table(&t)
            .unwrap_err()
            .contains("does not hash to its pieces root"));
    }

    #[test]
    fn a_malformed_v2_torrent_is_refused() {
        let v = v2_torrent(65536, &[("a.bin", 10)]);
        let bad_pl = String::from_utf8_lossy(&v.torrent)
            .replace("piece lengthi65536e", "piece lengthi65535e");
        assert!(
            parse_torrent_bytes(bad_pl.as_bytes()).is_err(),
            "not a power of two"
        );
        let single = parse_torrent_bytes(&v.torrent).unwrap();
        assert!(
            !single.multi_file,
            "one file at the top is a single-file torrent"
        );
        assert_eq!(single.files[0].path, std::path::PathBuf::from("a.bin"));
    }

    /// The info hash is taken over the first `info` and the files were read
    /// from the last: one torrent's identity with another's names. A metainfo
    /// has one `info`; two are refused.
    #[test]
    fn a_second_info_dict_is_refused() {
        let info = |name: &str| {
            let mut i = format!(
                "d6:lengthi16384e4:name{}:{name}12:piece lengthi16384e6:pieces20:",
                name.len()
            )
            .into_bytes();
            i.extend([1u8; 20]);
            i.push(b'e');
            i
        };
        let mut t = b"d4:info".to_vec();
        t.extend(info("a.bin"));
        t.extend(b"4:info");
        t.extend(info("b.exe"));
        t.push(b'e');
        match parse_torrent_bytes(&t) {
            Ok(m) => panic!("accepted two info dicts, hashed one and named {:?}", m.name),
            Err(e) => assert!(e.contains("info"), "{e}"),
        }
        assert!(piece_hashes_from_bytes(&t).is_err());
    }

    /// A single-file torrent from its raw numbers, with `hashes` piece hashes.
    fn single(length: &str, piece_length: &str, hashes: usize) -> Vec<u8> {
        let mut b = format!(
            "d4:infod6:lengthi{length}e4:name1:x12:piece lengthi{piece_length}e6:pieces{}:",
            hashes * 20
        )
        .into_bytes();
        b.extend(std::iter::repeat_n(9u8, hashes * 20));
        b.extend(b"ee");
        b
    }

    #[test]
    fn piece_length_is_a_positive_u32() {
        for pl in ["0", "-1", "4294983680"] {
            assert!(
                parse_torrent_bytes(&single("16384", pl, 1)).is_err(),
                "piece length {pl} accepted"
            );
        }
        parse_torrent_bytes(&single("16384", "16384", 1)).expect("a sane one");
    }

    #[test]
    fn file_lengths_are_non_negative_and_their_sum_does_not_wrap() {
        assert!(
            parse_torrent_bytes(&single("-1", "16384", 1)).is_err(),
            "negative length accepted"
        );
        let mut info = b"d5:filesl".to_vec();
        for n in ["a", "b", "c"] {
            info.extend(format!("d6:lengthi{}e4:pathl1:{n}ee", i64::MAX).as_bytes());
        }
        info.extend(b"e4:name1:x12:piece lengthi16384e6:pieces20:");
        info.extend([1u8; 20]);
        info.push(b'e');
        let mut t = b"d4:info".to_vec();
        t.extend(info);
        t.push(b'e');
        assert!(
            parse_torrent_bytes(&t).is_err(),
            "a wrapped total size accepted"
        );
    }

    #[test]
    fn the_piece_count_matches_the_size() {
        assert!(
            parse_torrent_bytes(&single("100", "16384", 0)).is_err(),
            "no piece for 100 bytes"
        );
        assert!(
            parse_torrent_bytes(&single("16385", "16384", 1)).is_err(),
            "one piece short"
        );
        assert!(
            parse_torrent_bytes(&single("16384", "16384", 2)).is_err(),
            "one piece too many"
        );
        assert!(
            parse_torrent_bytes(&single(&(1u64 << 60).to_string(), "16384", 1)).is_err(),
            "2^60 bytes in one piece"
        );
        parse_torrent_bytes(&single("16385", "16384", 2)).expect("exact count");
    }

    #[test]
    fn v2_file_lengths_do_not_wrap_nor_overflow_the_piece_index() {
        let v2 = |lengths: &[u64]| {
            let mut tree = b"d".to_vec();
            for (n, len) in ["a", "b", "c"].iter().zip(lengths) {
                tree.extend(bstr(n.as_bytes()));
                tree.extend(format!("d0:d6:lengthi{len}e").as_bytes());
                tree.extend(bstr(b"pieces root"));
                tree.extend(bstr(&[3u8; 32]));
                tree.extend(b"ee");
            }
            tree.push(b'e');
            let mut t = b"d4:infod".to_vec();
            t.extend(bstr(b"file tree"));
            t.extend(tree);
            t.extend(b"12:meta versioni2e4:name1:x12:piece lengthi16384eee");
            t
        };
        let m = i64::MAX as u64;
        assert!(
            parse_torrent_bytes(&v2(&[m, m, m])).is_err(),
            "wrapped offsets accepted"
        );
        assert!(
            parse_torrent_bytes(&v2(&[1 << 50])).is_err(),
            "more pieces than a u32 counts"
        );
        parse_torrent_bytes(&v2(&[100, 20000])).expect("a sane one");
    }

    /// A v2 torrent of a few hundred bytes can declare a file of any size, and
    /// the piece count follows from that size alone: the picker is sized from
    /// it. Past the ceiling it is refused; a torrent right at the ceiling is
    /// a real (very large) one and passes.
    #[test]
    fn a_v2_torrent_cannot_declare_more_pieces_than_the_ceiling() {
        let one_file = |len: u64| {
            let mut t = b"d4:infod".to_vec();
            t.extend(bstr(b"file tree"));
            t.extend(b"d1:ad0:d");
            t.extend(format!("6:lengthi{len}e").as_bytes());
            t.extend(bstr(b"pieces root"));
            t.extend(bstr(&[3u8; 32]));
            t.extend(b"eee");
            t.extend(b"12:meta versioni2e4:name1:a12:piece lengthi16384eee");
            t
        };
        let at = MAX_V2_PIECES * 16384;
        let m = parse_torrent_bytes(&one_file(at)).expect("a huge but real torrent");
        assert_eq!(m.num_pieces as u64, MAX_V2_PIECES);
        assert!(
            parse_torrent_bytes(&one_file(at + 1)).is_err(),
            "one piece past the ceiling"
        );
        assert!(
            parse_torrent_bytes(&one_file(1 << 44)).is_err(),
            "a 2^30-piece picker from a 200-byte file"
        );
    }

    /// With `piece layers` in the file, a file of several pieces must have its
    /// layer, and exactly one hash per piece: the piece count is then backed
    /// by bytes the sender had to supply.
    #[test]
    fn a_v2_size_the_piece_layers_do_not_back_is_refused() {
        let v = v2_torrent(16384, &[("a.bin", 5 * 16384 + 1)]);
        parse_torrent_bytes(&v.torrent).expect("the honest one");
        let honest = format!("6:lengthi{}e", 5 * 16384 + 1).into_bytes();
        let at = v
            .torrent
            .windows(honest.len())
            .position(|w| w == honest)
            .unwrap();
        let mut forged = v.torrent[..at].to_vec();
        forged.extend(b"6:lengthi1073741824e");
        forged.extend(&v.torrent[at + honest.len()..]);
        assert!(
            parse_torrent_bytes(&forged).is_err(),
            "65536 pieces claimed, six layer hashes supplied"
        );
    }

    #[test]
    fn an_unterminated_list_or_dict_is_an_error() {
        assert!(bencode_decode(b"l1:a").is_err(), "open list accepted");
        assert!(bencode_decode(b"d1:ai1e").is_err(), "open dict accepted");
        let (mut t, _) = torrent_bytes(1);
        assert_eq!(t.pop(), Some(b'e'));
        assert!(
            parse_torrent_bytes(&t).is_err(),
            "a truncated torrent accepted"
        );
        bencode_decode(b"d1:ali1eee").expect("a closed one");
    }

    #[test]
    fn a_huge_key_length_is_an_error_not_a_panic() {
        assert!(piece_hashes_from_bytes(b"d18446744073709551615:x").is_err());
    }

    #[test]
    fn truncated_hash_table_is_rejected() {
        let (mut bytes, _) = torrent_bytes(3);
        // 3 hashes = 60 bytes; claim 59 so the table is not a multiple of 20.
        let at = bytes.windows(9).position(|w| w == b"6:pieces6").unwrap();
        bytes[at + 9] = b'5';
        bytes.remove(bytes.len() - 3);
        let path = write_temp("truncated", &bytes);
        assert!(
            piece_hashes_from_file(&path).is_err(),
            "truncated table accepted"
        );
        std::fs::remove_file(&path).ok();
    }

    /// The info dict of a one-piece torrent named `name`, whose single piece
    /// hash is `fill` repeated.
    fn one_piece_info(name: &str, fill: u8) -> Vec<u8> {
        let mut i = format!(
            "d6:lengthi16384e4:name{}:{name}12:piece lengthi16384e6:pieces20:",
            name.len()
        )
        .into_bytes();
        i.extend([fill; 20]);
        i.push(b'e');
        i
    }

    /// ⭐ The identity of a torrent is the hash of ITS top-level `info`, not of
    /// the first `4:info` anywhere in the file. A `comment` sorts before `info`
    /// and may hold any bytes, another torrent's info entry included.
    #[test]
    fn the_info_hash_is_read_from_the_top_level_info_key() {
        let real = one_piece_info("real.bin", 7);
        let decoy = one_piece_info("decoy.bin", 9);
        let comment = [b"4:info".as_slice(), &decoy].concat();
        let mut t = b"d7:comment".to_vec();
        t.extend(format!("{}:", comment.len()).into_bytes());
        t.extend(&comment);
        t.extend(b"4:info");
        t.extend(&real);
        t.push(b'e');

        assert_eq!(
            info_dict_from_bytes(&t).expect("the real info dict"),
            real,
            "the dict handed to BEP 9"
        );
        let m = parse_torrent_bytes(&t).expect("a valid torrent");
        assert_eq!(m.name, "real.bin");
        assert_eq!(
            m.info_hash,
            sha1_hash(&real),
            "hashed the dict that names the files"
        );
        assert_ne!(
            m.info_hash,
            sha1_hash(&decoy),
            "took the identity of the dict in the comment"
        );
    }

    /// A comment that merely mentions `4:info` is a string, not a key.
    #[test]
    fn a_comment_mentioning_info_does_not_break_the_torrent() {
        let real = one_piece_info("real.bin", 7);
        let comment = b"see 4:info for the dict";
        let mut t = b"d7:comment".to_vec();
        t.extend(format!("{}:", comment.len()).into_bytes());
        t.extend(comment);
        t.extend(b"4:info");
        t.extend(&real);
        t.push(b'e');
        assert_eq!(info_dict_from_bytes(&t).expect("the real info dict"), real);
        parse_torrent_bytes(&t).expect("a valid torrent");
    }

    /// Run a scanner off the test thread with a deadline: one that spins, or
    /// panics, fails the test instead of hanging or aborting the run.
    fn within<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(std::time::Duration::from_secs(10))
            .expect("the scanner neither returned nor errored: it looped or panicked")
    }

    fn nested(depth: usize) -> Vec<u8> {
        let mut v = vec![b'l'; depth];
        v.extend(vec![b'e'; depth]);
        v
    }

    /// ⭐ `find_dict_end` refuses a structure nested past 100 levels, and still
    /// reads one at the limit.
    #[test]
    fn the_dict_end_scanner_refuses_deep_nesting() {
        let ok = within(|| find_dict_end(&nested(100), 0));
        assert_eq!(ok, Ok(200), "100 levels is the last that is read");
        let e = within(|| find_dict_end(&nested(101), 0)).expect_err("101 levels accepted");
        assert!(e.contains("too deep"), "{e}");
        let e = within(|| find_dict_end(&nested(50_000), 0)).expect_err("50 000 levels accepted");
        assert!(e.contains("too deep"), "{e}");
    }

    /// The same bound holds on the way in: nesting in a key that is not `info`
    /// is skipped by that scanner, so it must be refused there too.
    #[test]
    fn deep_nesting_beside_the_info_dict_is_refused() {
        let build = |depth: usize| {
            let mut t = b"d1:z".to_vec();
            t.extend(nested(depth));
            t.extend(b"4:info");
            t.extend(one_piece_info("a.bin", 1));
            t.push(b'e');
            t
        };
        within(move || {
            info_dict_from_bytes(&build(5)).expect("a shallow one is fine");
            info_dict_from_bytes(&build(1000))
                .map(|v| v.len())
                .expect_err("1000 levels accepted");
        });
    }

    /// ⭐ A string length that overflows the position is an error. Unchecked, it
    /// panics a debug build and wraps `i` backwards in a release one, where the
    /// scanner then walks the same bytes forever.
    #[test]
    fn the_dict_end_scanner_refuses_a_forged_string_length() {
        for forged in [
            "18446744073709551615",
            "18446744073709551614",
            "9223372036854775808",
        ] {
            let data = format!("l{forged}:xe").into_bytes();
            within(move || assert!(find_dict_end(&data, 0).is_err(), "length {forged} accepted"));
        }
        assert_eq!(
            find_dict_end(b"l5:abcdee", 0),
            Ok(9),
            "an honest length still reads"
        );
        // The same forged length behind a key, as a torrent carries it.
        let mut t = b"d1:z".to_vec();
        t.extend(b"l18446744073709551615:xe4:info");
        t.extend(one_piece_info("a.bin", 1));
        t.push(b'e');
        within(move || assert!(info_dict_from_bytes(&t).is_err()));
    }

    /// ⭐ A torrent named `.` is the download folder itself: neither a single
    /// file nor a folder of files may be written under that name.
    #[test]
    fn a_torrent_named_dot_is_refused() {
        let e = refused(&with_paths(".", &[]));
        assert!(e.contains("unsafe path"), "{e}");
        let e = refused(&with_paths(".", &[&["a.bin"]]));
        assert!(e.contains("unsafe path"), "{e}");
        // A dot inside a name is still a name.
        parse_torrent_bytes(&with_paths(".x", &[])).expect("a dot-prefixed name is plain");
        parse_torrent_bytes(&with_paths("x.", &[&["a.bin"]])).expect("a trailing dot is plain");
    }

    /// ⭐ A torrent of several files with no name would make the download
    /// folder itself its folder: refused when it is ADDED. One already held
    /// (read back from the store by `parse_torrent_bytes`) keeps loading.
    #[test]
    fn a_folder_of_files_with_an_empty_name_is_refused_at_the_add_only() {
        for bytes in [
            with_paths("", &[&["a.bin"]]),
            with_paths("", &[&["sub", "a.bin"], &["b.bin"]]),
        ] {
            let held = parse_torrent_bytes(&bytes).expect("a torrent already held still reads");
            assert!(held.multi_file && held.name.is_empty());
            let e = check_new_torrent_with(&held, false).unwrap_err();
            assert!(e.contains("unsafe path"), "{e}");
            let e = parse_new_torrent_bytes(&bytes).unwrap_err();
            assert!(e.contains("has no name"), "{e}");
        }
        // A named folder, and a single file, are untouched.
        parse_new_torrent_bytes(&with_paths("show", &[&["a.bin"]])).unwrap();
        parse_new_torrent_bytes(&with_paths("one.bin", &[])).unwrap();
    }

    /// Names Windows cannot write faithfully are refused when a torrent is
    /// added on Windows and taken, untouched, by any other build: they are
    /// valid names there. A torrent already held always reads.
    #[test]
    fn a_name_windows_cannot_write_is_refused_at_the_add_on_windows_only() {
        for bad in [
            "CON",
            "nul",
            "COM1",
            "lpt9",
            "AUX",
            "PRN",
            "con.txt",
            "Nul.tar.gz",
            "CONIN$",
            "file.txt:$DATA",
            "a:b",
            "name.",
            "name ",
            "a<b",
            "a>b",
            "a\"b",
            "a|b",
            "a?b",
            "a*b",
            "a\u{1}b",
        ] {
            // The rule, whatever the platform the test runs on.
            let why = windows_name_problem(bad).unwrap_or_else(|| panic!("{bad:?} taken"));
            for (name, files) in [
                ("show", vec![vec![bad]]),
                ("show", vec![vec![bad, "a.bin"]]),
                (bad, vec![vec!["a.bin"]]),
                (bad, vec![]),
            ] {
                let files: Vec<&[&str]> = files.iter().map(|f| f.as_slice()).collect();
                let bytes = with_paths(name, &files);
                // Windows itself reads `a:` as a drive, so that path was
                // never contained there: refused when read, not only added.
                if cfg!(windows) && bad == "a:b" {
                    let e = parse_torrent_bytes(&bytes).unwrap_err();
                    assert!(e.contains("unsafe path"), "{e}");
                    continue;
                }
                let held = parse_torrent_bytes(&bytes)
                    .unwrap_or_else(|e| panic!("{bad:?}: a held torrent stopped reading: {e}"));
                let e = check_new_torrent_with(&held, true).unwrap_err();
                assert!(e.contains("unsafe path"), "{why}: {e}");
                check_new_torrent_with(&held, false)
                    .unwrap_or_else(|e| panic!("{bad:?} refused without the Windows rules: {e}"));
                // What an add does on this platform.
                assert_eq!(
                    parse_new_torrent_bytes(&bytes).is_err(),
                    cfg!(windows),
                    "{bad:?}"
                );
            }
        }
        for ok in [
            "CONSOLE",
            "console.txt",
            "COM",
            "COM10",
            "LPT",
            "a b",
            " lead",
            ".hidden",
            "a.b.c",
            "x-y_z (1)",
        ] {
            let m = parse_torrent_bytes(&with_paths("show", &[&[ok]]))
                .unwrap_or_else(|e| panic!("{ok:?}: {e}"));
            check_new_torrent_with(&m, true).unwrap_or_else(|e| panic!("{ok:?}: {e}"));
        }
    }

    /// A v2 torrent of `n` empty files, all under one folder named `dir`.
    fn v2_folder(dir: &str, n: usize) -> Vec<u8> {
        let mut t = b"d4:infod".to_vec();
        t.extend(bstr(b"file tree"));
        t.push(b'd');
        t.extend(bstr(dir.as_bytes()));
        t.push(b'd');
        for i in 0..n {
            t.extend(format!("5:{i:05}d0:d6:lengthi0eee").as_bytes());
        }
        t.extend(b"ee12:meta versioni2e4:name1:x12:piece lengthi16384eee");
        t
    }

    /// ⭐ A name no filesystem can hold is refused on an add, wherever it sits:
    /// the torrent's name, a folder, a file. A long name some filesystem does
    /// hold is taken.
    #[test]
    fn a_name_no_filesystem_can_hold_is_refused_at_the_add() {
        let long = "n".repeat(64 * 1024);
        let long = long.as_str();
        for (what, t) in [
            ("v2 folder", v2_folder(long, 20)),
            ("v1 name, many files", with_paths(long, &[&["a"], &["b"]])),
            ("v1 name, one file", with_paths(long, &[])),
            ("v1 folder", with_paths("show", &[&[long, "a"]])),
            ("v1 file", with_paths("show", &[&["ok", long]])),
        ] {
            let e = parse_new_torrent_bytes(&t)
                .map(|m| m.files.len())
                .expect_err(what);
            assert!(e.contains("too long"), "{what}: {e}");
        }
        // 255 characters of three bytes each: a legal name on NTFS.
        let wide = "\u{3042}".repeat(255);
        let wide = wide.as_str();
        parse_new_torrent_bytes(&v2_folder(wide, 20)).expect("a wide v2 folder");
        parse_new_torrent_bytes(&with_paths(wide, &[&[wide, "a"]])).expect("a wide v1 name");
    }

    /// ⭐ Reading a torrent never costs a copy of a long folder name per file,
    /// and a torrent already held still loads, with every file it had.
    #[test]
    fn a_held_torrent_with_an_oversized_name_loads_in_bounded_memory() {
        const ROOM: usize = 128 * 1024 * 1024;
        let long = "n".repeat(64 * 1024);
        let n = 3000;

        let m = parse_torrent_bytes(&v2_folder(&long, n)).expect("a held v2 torrent loads");
        assert_eq!(m.files.len(), n);
        let held: usize = m.files.iter().map(|f| f.path.as_os_str().len()).sum();
        assert!(held <= ROOM, "{held} bytes of paths");
        let distinct: std::collections::HashSet<_> = m.files.iter().map(|f| &f.path).collect();
        assert_eq!(distinct.len(), n, "two files share a path");

        // v1: the name is written once, and put in front of every path by
        // whatever lists the files.
        let names: Vec<String> = (0..n).map(|i| i.to_string()).collect();
        let parts: Vec<[&str; 1]> = names.iter().map(|s| [s.as_str()]).collect();
        let files: Vec<&[&str]> = parts.iter().map(|p| p.as_slice()).collect();
        let m = parse_torrent_bytes(&with_paths(&long, &files)).expect("a held v1 torrent loads");
        assert_eq!(m.files.len(), n);
        let listed = m.name.len() * m.files.len();
        assert!(listed <= ROOM, "{listed} bytes of names once listed");

        // Few files: nothing is multiplied, and nothing is renamed.
        let m = parse_torrent_bytes(&with_paths(&long, &[&["a"], &["b"]])).unwrap();
        assert_eq!(m.name, long);
    }

    /// What an add accepts keeps the names it was given: a torrent of many
    /// folders is refused before the reader runs out of room for its paths and
    /// puts short names in their place.
    #[test]
    fn a_torrent_accepted_at_the_add_keeps_its_own_names() {
        let long = "n".repeat(1000);
        let mut t = format!("d4:infod9:file treed1000:{long}d").into_bytes();
        for i in 0..70_000 {
            t.extend(format!("5:{i:05}d1:ad0:d6:lengthi0eeee").as_bytes());
        }
        t.extend(b"ee12:meta versioni2e4:name1:x12:piece lengthi16384eee");
        match parse_new_torrent_bytes(&t) {
            Ok(m) => {
                let renamed = m.files.iter().filter(|f| !f.path.starts_with(&long));
                assert_eq!(renamed.count(), 0, "accepted under other names");
            }
            Err(e) => assert!(e.contains("too long"), "{e}"),
        }
    }

    /// ⭐ A web seed address is repeated for every file it serves: one longer
    /// than any server takes is dropped, the torrent and its other mirrors stay.
    #[test]
    fn an_oversized_web_seed_address_is_dropped() {
        let (mut bytes, _) = torrent_bytes(1);
        bytes.pop();
        bytes.extend_from_slice(b"8:url-listl");
        bytes.extend(bstr(
            format!("http://203.0.113.1/{}", "a".repeat(64 * 1024)).as_bytes(),
        ));
        bytes.extend(bstr(b"http://203.0.113.2/f/"));
        bytes.extend_from_slice(b"ee");
        for m in [
            parse_torrent_bytes(&bytes).expect("a held torrent loads"),
            parse_new_torrent_bytes(&bytes).expect("and it can be added"),
        ] {
            let sizes: Vec<usize> = m.url_list.iter().map(|u| u.len()).collect();
            assert_eq!(sizes, ["http://203.0.113.2/f/".len()]);
        }
    }

    /// ⭐ A key given twice inside a file entry is refused on an add, as one of
    /// the info dict is: two readers would not see the same file list. A
    /// torrent already held keeps loading.
    #[test]
    fn a_repeated_key_in_a_file_entry_is_refused_on_an_add_only() {
        let v1 = |entry: &str| {
            let mut t = format!("d4:infod5:filesl{entry}e").into_bytes();
            t.extend(b"4:name4:show12:piece lengthi16384e6:pieces20:");
            t.extend([7u8; 20]);
            t.extend(b"ee");
            t
        };
        let v2 = |tree: &str| {
            format!(
                "d4:infod9:file treed{tree}e12:meta versioni2e4:name1:x12:piece lengthi16384eee"
            )
            .into_bytes()
        };
        for (what, t) in [
            ("path", v1("d6:lengthi1e4:pathl1:ae4:pathl1:bee")),
            ("length", v1("d6:lengthi2e6:lengthi1e4:pathl1:aee")),
            ("attr", v1("d4:attr1:p4:attr1:x6:lengthi1e4:pathl1:aee")),
            ("v2 length", v2("1:ad0:d6:lengthi0e6:lengthi0eee")),
            ("v2 name", v2("1:ad0:d6:lengthi0eee1:ad0:d6:lengthi0eee")),
        ] {
            parse_torrent_bytes(&t).unwrap_or_else(|e| panic!("{what}: held, not loaded: {e}"));
            let e = parse_new_torrent_bytes(&t)
                .map(|m| m.files.len())
                .expect_err(what);
            assert!(e.contains("twice"), "{what}: {e}");
        }
        parse_new_torrent_bytes(&v1("d6:lengthi1e4:pathl1:aee")).expect("an ordinary v1");
        parse_new_torrent_bytes(&v1("d6:lengthi1e4:pathl1:ae1:z1:a1:z1:be"))
            .expect("an unknown key may repeat");
        parse_new_torrent_bytes(&v2("1:ad0:d6:lengthi0eee1:bd0:d6:lengthi0eee"))
            .expect("an ordinary v2");
    }

    /// ⭐ Two files with data under one path would overwrite each other while
    /// the torrent reads complete: refused on an add. One already held loads.
    #[test]
    fn two_files_of_one_path_are_refused_at_the_add_only() {
        let pairs: [[&[&str]; 2]; 4] = [
            [&["a"], &["a"]],
            [&["a"], &[".", "a"]],
            [&["sub", "a"], &["sub", "", "a"]],
            [&["sub", "a"], &["sub/./a"]],
        ];
        for files in pairs {
            let t = with_paths("show", &files);
            parse_torrent_bytes(&t).expect("a held torrent still loads");
            let e = parse_new_torrent_bytes(&t)
                .map(|m| m.files.len())
                .expect_err("two files, one path");
            assert!(e.contains("same path"), "{files:?}: {e}");
        }
        parse_new_torrent_bytes(&with_paths("show", &[&["a"], &["A"], &["s", "a"]]))
            .expect("different paths");
        // An empty file is never written: a repeat of one harms nothing.
        let mut t = b"d4:infod5:filesl".to_vec();
        for len in [0, 1, 0] {
            t.extend(format!("d6:lengthi{len}e4:pathl1:aee").as_bytes());
        }
        t.extend(b"e4:name4:show12:piece lengthi16384e6:pieces20:");
        t.extend([7u8; 20]);
        t.extend(b"ee");
        parse_new_torrent_bytes(&t).expect("empty repeats");
    }

    /// ⭐ A v2 torrent whose piece layers are missing or false can never be
    /// checked, and the layers are outside the info hash: refused on an add
    /// (BEP 52 requires them). One already held loads.
    #[test]
    fn a_v2_torrent_that_cannot_be_checked_is_refused_at_the_add_only() {
        let v = v2_torrent(16384, &[("big.bin", 5 * 16384), ("small.bin", 100)]);
        parse_new_torrent_bytes(&v.torrent).expect("an honest v2");
        let at = v
            .torrent
            .windows(15)
            .position(|w| w == b"12:piece layers")
            .unwrap();
        let mut without = v.torrent[..at].to_vec();
        without.push(b'e');
        let mut false_layer = v.torrent.clone();
        let last = false_layer.len() - 3;
        false_layer[last] ^= 1;
        for (what, t) in [("no layers", without), ("a false layer", false_layer)] {
            parse_torrent_bytes(&t).expect("a held torrent still loads");
            let e = parse_new_torrent_bytes(&t)
                .map(|m| m.num_pieces)
                .expect_err(what);
            assert!(e.contains("piece layer"), "{what}: {e}");
        }
        // Files of one piece need no layer.
        let v = v2_torrent(16384, &[("a.bin", 100), ("b.bin", 16384)]);
        let mut t = v.torrent;
        let at = t.windows(15).position(|w| w == b"12:piece layers").unwrap();
        t.truncate(at);
        t.push(b'e');
        parse_new_torrent_bytes(&t).expect("single-piece files");
    }

    /// ⭐ A tracker address longer than any server reads is dropped, the
    /// torrent and its other trackers stay.
    #[test]
    fn an_oversized_tracker_address_is_dropped() {
        let long = format!("http://203.0.113.1/{}", "a".repeat(64 * 1024));
        let fine = format!("http://203.0.113.2/{}/announce", "k".repeat(4000));
        let list = |body: &[u8], info: Vec<u8>| {
            let mut t = b"d13:announce-list".to_vec();
            t.extend_from_slice(body);
            t.extend(b"4:info");
            t.extend(info);
            t.push(b'e');
            t
        };
        let mut tiers = b"ll".to_vec();
        tiers.extend(bstr(long.as_bytes()));
        tiers.extend(bstr(fine.as_bytes()));
        tiers.extend(b"el");
        tiers.extend(bstr(long.as_bytes()));
        tiers.extend(b"ee");
        for info in [
            one_piece_info("a.bin", 1),
            find_info_raw(&v2_torrent(16384, &[("a.bin", 10)]).torrent).unwrap(),
        ] {
            let m = parse_torrent_bytes(&list(&tiers, info)).expect("a held torrent loads");
            let sizes: Vec<Vec<usize>> = m
                .trackers
                .iter()
                .map(|t| t.iter().map(|u| u.len()).collect())
                .collect();
            assert_eq!(sizes, [[fine.len()]]);
        }
    }
}
