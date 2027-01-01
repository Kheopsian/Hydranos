//! Which folders the daemon already knows, for the routes that READ a path a
//! caller names.
//!
//! A path given by a client is not read wherever the process happens to be
//! allowed to: it has to lie under a folder the daemon itself already works
//! with. Anything that reads or lists a caller-supplied path (the MCP
//! `.torrent` path, a folder listing) goes through one of two checks:
//!
//! - [`within_known_dirs`] (tests only): every folder the daemon works with,
//!   its own data folder included;
//! - [`within_download_dirs`]: the DOWNLOAD ROOTS only, and refusing anything
//!   inside the data folder: the config and the database (and their names) are
//!   never reachable through it. For a listing a browser shows.
//!
//! The download roots are `[daemon] download_roots` (config file only: no
//! route writes it) or, while that list is empty, a rule of exclusion: any
//! absolute path is allowed EXCEPT what lies in a folder the daemon itself
//! opens ([`excluded_dirs`]: the data folder, the folder of the config file,
//! the state folder of every engine; also where they lead by another name, a
//! second mount of the same folder included). There is no list of system
//! folders: it would differ from one install (Docker, systemd, Windows) to the
//! next. A path a caller names for a save folder, a `.torrent` to read or a
//! listing is judged against them ([`confine_save_path`],
//! [`read_torrent_under_roots`], [`within_roots`]).
//!
//! The MCP `.torrent` path is narrower than both: [`within_torrent_roots`],
//! the folders of `[mcp] torrent_roots` and nothing else.

use std::path::{Path, PathBuf};

/// The answer for every refusal, whatever the reason (relative, missing, not a
/// folder the daemon knows): the caller learns nothing about the disk.
pub(crate) const NOT_KNOWN: &str = "the path is not under a folder this node knows";

/// `path`, canonicalised, if it lies under a folder the daemon already knows;
/// an error that says nothing about why otherwise.
///
/// The known folders are the data folder (`[daemon] data_dir`), each
/// category's save path (and graduation folder), the default save path a
/// client set, and the save path of every torrent any engine holds. The path
/// must be absolute. Symbolic links and `..` are resolved BEFORE the
/// comparison (the folders are resolved too), so a link inside a known folder
/// that points out of it is refused, and one that points to another known
/// folder is accepted. A path that does not exist is refused: there is
/// nothing to resolve.
///
/// A folder that resolves to `/` is never a root. Neither is a TORRENT's save
/// path with fewer than two components (`/mnt`, `/tmp`): any caller of the API
/// can add a torrent with the save path of its choice, so these would make a
/// whole disk "known". Deeper save paths are kept (`/mnt/user/films`), and
/// the configured folders (data folder, categories, default save path) keep
/// working at any depth above `/`, since a one-folder install (`/downloads`,
/// `/config`) is normal.
///
/// Blocking (it stats the disk): call it from a blocking thread.
#[cfg(test)]
pub(crate) fn within_known_dirs(
    state: &crate::api::AppState,
    path: &str,
) -> Result<PathBuf, String> {
    check(state, path, true)
}

/// [`within_known_dirs`] without the data folder: for a listing the web UI
/// shows. The data folder holds the config (API key, password hash) and the
/// database, so a path inside it is refused outright, even where a category or
/// a torrent's save path would cover it, and it is not a root.
pub(crate) fn within_download_dirs(
    state: &crate::api::AppState,
    path: &str,
) -> Result<PathBuf, String> {
    within_roots(state, path)
}

/// `path`, canonicalised, if it lies under a folder of `[mcp] torrent_roots`;
/// a refusal that says nothing about why otherwise. No list (the default) = no
/// path is read.
///
/// Narrower than [`within_known_dirs`] on purpose: every folder THAT one trusts
/// (a torrent's save path, the default save path, a category's folder, and
/// `[daemon] data_dir`, which `/api/settings` writes and a restart then reads)
/// can be set by a caller of the API, so a caller could point one at another
/// program's folder and then read from it. `torrent_roots` is set in the
/// config file only. Same rules for the path: absolute, links and `..`
/// resolved first, `/` never a root.
pub(crate) fn within_torrent_roots(
    state: &crate::api::AppState,
    path: &str,
) -> Result<PathBuf, String> {
    let p = Path::new(path);
    if !p.is_absolute() {
        return Err(NOT_KNOWN.to_string());
    }
    let canon = std::fs::canonicalize(p).map_err(|_| NOT_KNOWN.to_string())?;
    if lies_under(&canon, &state.boot_roots.torrent_roots) {
        return Ok(canon);
    }
    Err(NOT_KNOWN.to_string())
}

/// The folders the daemon trusts, read ONCE, when it starts, from the config
/// file.
///
/// `data_dir` is only for [`within_known_dirs`] and [`within_download_dirs`];
/// the `.torrent` read does not trust it (`/api/settings` can write it, and the
/// next start reads it). `torrent_roots` is never written by a route at all,
/// and is the only folder list that read trusts.
#[derive(Debug, Clone, Default)]
pub(crate) struct BootRoots {
    pub(crate) data_dir: PathBuf,
    pub(crate) torrent_roots: Vec<PathBuf>,
    /// `[daemon] download_roots`, as the config file said at startup: when not
    /// empty, the only folders a caller's path may lie under.
    pub(crate) download_roots: Vec<PathBuf>,
    /// Tests only: with no root at all, a save path is not confined (see
    /// `api::testing::state_from`).
    #[cfg(test)]
    pub(crate) lenient_saves: bool,
}

impl BootRoots {
    pub(crate) fn from_config(cfg: &crate::config::Config) -> Self {
        BootRoots {
            data_dir: PathBuf::from(&cfg.daemon.data_dir),
            torrent_roots: cfg.mcp.torrent_roots.iter().map(PathBuf::from).collect(),
            download_roots: cfg
                .daemon
                .download_roots
                .iter()
                .map(PathBuf::from)
                .collect(),
            #[cfg(test)]
            lenient_saves: false,
        }
    }

    /// The operator's `[daemon] download_roots`, or none: with none, the
    /// rule is the exclusion of [`excluded_dirs`].
    pub(crate) fn explicit(&self) -> &[PathBuf] {
        if self
            .download_roots
            .iter()
            .any(|r| !r.as_os_str().is_empty())
        {
            &self.download_roots
        } else {
            &[]
        }
    }
}

/// What the refusal of a path outside the roots says: one text for every
/// reason (missing, not a folder, outside, holding the daemon's own files), so
/// the answer tells nothing about the disk.
pub(crate) const OUTSIDE_ROOTS: &str = "this folder is not allowed: it holds the daemon's own \
files, or lies outside [daemon] download_roots";

/// The folders the daemon opens itself, which no caller's path may lie in
/// while there is no `download_roots`: the data folder, the folder of the
/// config file that was loaded, and the state folder of every engine (where its
/// `state.db` is). They are read as the daemon has them, not resolved: the
/// comparison does that ([`in_excluded`]).
pub(crate) fn excluded_dirs(state: &crate::api::AppState) -> Vec<PathBuf> {
    let mut dirs = vec![state.boot_roots.data_dir.clone()];
    dirs.push(match state.config_path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => PathBuf::from("."),
    });
    dirs.extend(
        state
            .engines
            .engines()
            .iter()
            .map(|e| e.manager.state_dir()),
    );
    dirs.retain(|d| !d.as_os_str().is_empty());
    dirs.sort();
    dirs.dedup();
    dirs
}

/// Whether the canonical `canon` lies in one of the folders of
/// [`excluded_dirs`], by name once resolved and, on Unix, by identity
/// (device and inode): a container can mount ONE host folder at two paths
/// (`/config` and `/configs`), which `canonicalize` does not bring together,
/// and a path below any ancestor that IS an excluded folder is refused. A
/// folder that resolves to `/` excludes nothing.
fn in_excluded(state: &crate::api::AppState, canon: &Path) -> bool {
    let dirs = excluded_dirs(state);
    if lies_under(canon, &dirs) {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let id = |p: &Path| std::fs::metadata(p).map(|m| (m.dev(), m.ino())).ok();
        let ids: Vec<(u64, u64)> = dirs
            .iter()
            .filter(|d| std::fs::canonicalize(d).is_ok_and(|c| c.parent().is_some()))
            .filter_map(|d| id(d))
            .collect();
        if canon
            .ancestors()
            .filter(|a| a.parent().is_some())
            .filter_map(id)
            .any(|i| ids.contains(&i))
        {
            return true;
        }
    }
    false
}

/// `path`, canonicalised, if it exists and lies under an effective download
/// root (and not in the data folder). Same refusal for every other case.
/// Blocking.
pub(crate) fn within_roots(state: &crate::api::AppState, path: &str) -> Result<PathBuf, String> {
    let p = Path::new(path);
    if !p.is_absolute() {
        return Err(OUTSIDE_ROOTS.to_string());
    }
    let canon = std::fs::canonicalize(p).map_err(|_| OUTSIDE_ROOTS.to_string())?;
    under_roots(state, &canon)
}

/// Whether the canonical destination `dest` IS or CONTAINS a folder of
/// [`excluded_dirs`], by name once resolved and, on Unix, by identity (device
/// and inode: any ancestor of an excluded folder that is `dest` itself under
/// another name, a second mount included). A destination that does not exist
/// holds nothing.
fn holds_excluded(state: &crate::api::AppState, dest: &Path) -> bool {
    let dirs: Vec<PathBuf> = excluded_dirs(state)
        .iter()
        .filter_map(|d| std::fs::canonicalize(d).ok())
        .collect();
    if dirs.iter().any(|d| d.starts_with(dest)) {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let id = |p: &Path| std::fs::metadata(p).map(|m| (m.dev(), m.ino())).ok();
        if let Some(want) = id(dest) {
            return dirs
                .iter()
                .any(|d| d.ancestors().any(|a| id(a) == Some(want)));
        }
    }
    false
}

fn under_roots(state: &crate::api::AppState, canon: &Path) -> Result<PathBuf, String> {
    let data = state.boot_roots.data_dir.clone();
    if lies_under(canon, std::slice::from_ref(&data)) {
        return Err(OUTSIDE_ROOTS.to_string());
    }
    let allowed = match state.boot_roots.explicit() {
        [] => !in_excluded(state, canon),
        roots => lies_under(canon, roots),
    };
    if allowed {
        Ok(canon.to_path_buf())
    } else {
        Err(OUTSIDE_ROOTS.to_string())
    }
}

/// Whether `path`, a folder to save into (which need not exist yet), lies
/// under an effective download root. The deepest folder that exists is
/// resolved (links and `..` included), the rest must be plain names.
/// Blocking.
pub(crate) fn confine_save_path(state: &crate::api::AppState, path: &str) -> Result<(), String> {
    #[cfg(test)]
    if state.boot_roots.lenient_saves && state.boot_roots.explicit().is_empty() {
        return Ok(());
    }
    let p = Path::new(path);
    if !p.is_absolute() {
        return Err(OUTSIDE_ROOTS.to_string());
    }
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = p;
    let base = loop {
        if let Ok(c) = std::fs::canonicalize(cur) {
            break c;
        }
        match (cur.parent(), cur.file_name()) {
            (Some(parent), Some(name)) if name != ".." => {
                rest.push(name.to_os_string());
                cur = parent;
            }
            _ => return Err(OUTSIDE_ROOTS.to_string()),
        }
    };
    let mut full = base;
    for part in rest.iter().rev() {
        full.push(part);
    }
    under_roots(state, &full)?;
    // With no list, a destination must not HOLD a folder of the daemon either:
    // a torrent's own root folder is named by its metainfo (never with `..`),
    // so one saved in `/` or in the parent of the config folder can write into
    // that folder. (With a list the roots are the operator's choice.)
    if state.boot_roots.explicit().is_empty() && holds_excluded(state, &full) {
        return Err(OUTSIDE_ROOTS.to_string());
    }
    Ok(())
}

/// The bytes of a `.torrent` at `path`, only from under a download root, only
/// a regular file of at most `max` bytes. Every failure is the same answer.
/// Blocking.
pub(crate) fn read_torrent_under_roots(
    state: &crate::api::AppState,
    path: &str,
    max: usize,
) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let canon = within_roots(state, path)?;
    let refused = || OUTSIDE_ROOTS.to_string();
    let file = std::fs::File::open(&canon).map_err(|_| refused())?;
    let meta = file.metadata().map_err(|_| refused())?;
    if !meta.is_file() || meta.len() as usize > max {
        return Err(refused());
    }
    let mut bytes = Vec::new();
    file.take(max as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| refused())?;
    if bytes.len() > max {
        return Err(refused());
    }
    Ok(bytes)
}
#[cfg(test)]
fn check(state: &crate::api::AppState, path: &str, with_data_dir: bool) -> Result<PathBuf, String> {
    let p = Path::new(path);
    if !p.is_absolute() {
        return Err(NOT_KNOWN.to_string());
    }
    let canon = std::fs::canonicalize(p).map_err(|_| NOT_KNOWN.to_string())?;

    let data = state.boot_roots.data_dir.clone();
    if !with_data_dir && lies_under(&canon, std::slice::from_ref(&data)) {
        return Err(NOT_KNOWN.to_string());
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    if with_data_dir {
        roots.push(data);
    }
    roots.extend(
        crate::api::category_save_paths(state)
            .into_iter()
            .map(PathBuf::from),
    );
    roots.push(PathBuf::from(crate::api::qbit_default_save_path(state)));
    if lies_under(&canon, &roots) {
        return Ok(canon);
    }
    if torrent_dirs(state).iter().any(|d| canon.starts_with(d)) {
        return Ok(canon);
    }
    Err(NOT_KNOWN.to_string())
}

/// The rule a link in a torrent's data path is judged by (see
/// `typhon_engine::disk::set_link_policy`): the canonical target of a data file
/// reached through a link must pass the same test as any folder an API caller
/// names, [`under_roots`] -- under `[daemon] download_roots` when there is a
/// list, else outside the folders the daemon opens itself. A cross-seed link to
/// data under a root passes; one to a config, a database or any other file
/// outside the roots is refused, with a reason the log can say.
pub(crate) fn link_policy(state: &crate::api::AppState) -> typhon_engine::disk::LinkPolicy {
    let state = state.clone();
    std::sync::Arc::new(move |target: &Path| {
        under_roots(&state, target).map(|_| ()).map_err(|_| {
            "its target lies outside [daemon] download_roots, or in a folder the daemon \
             opens itself (config, data, engine state)"
                .to_string()
        })
    })
}

/// Whether the canonical `path` lies under any of `roots` (each resolved the
/// same way; an empty, missing or `/` root is no root).
fn lies_under(path: &Path, roots: &[PathBuf]) -> bool {
    roots
        .iter()
        .filter(|r| !r.as_os_str().is_empty())
        .filter_map(|r| std::fs::canonicalize(r).ok())
        .filter(|r| r.parent().is_some())
        .any(|r| path.starts_with(&r))
}

/// The canonical save paths of every torrent, as roots (see
/// [`within_known_dirs`] for which are dropped).
///
/// Each engine keeps the set of its save paths as torrents come, go and move
/// (`TorrentManager::save_paths`): a few dozen keys at a million torrents, read
/// under a lock with no walk of the catalogue, so a refusal costs the same
/// whatever the library holds and however fast torrents are being added. Each
/// key is canonicalised.
#[cfg(test)]
fn torrent_dirs(state: &crate::api::AppState) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = state
        .engines
        .engines()
        .iter()
        .flat_map(|e| e.manager.save_paths())
        .filter_map(|p| std::fs::canonicalize(p).ok())
        // Two components below `/` at least: `/` is the root itself, one
        // component is a whole mount.
        .filter(|p| p.components().count() >= 3)
        .collect();
    dirs.sort();
    dirs.dedup();
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::testing::{state_from, TestState};

    const KEY: &str = "0123456789abcdef0123456789abcdef";

    fn st(tag: &str, extra: &str) -> TestState {
        state_from(tag, &format!("[daemon]\napi_key = \"{KEY}\"\n{extra}"))
    }

    fn torrent_bytes(name: &str) -> Vec<u8> {
        let mut info = Vec::new();
        info.extend_from_slice(format!("d6:lengthi16384e4:name{}:{name}", name.len()).as_bytes());
        info.extend_from_slice(b"12:piece lengthi16384e6:pieces20:");
        let mut piece = [0xCDu8; 20];
        piece[0] = name.as_bytes()[0];
        piece[1] = name.len() as u8;
        info.extend_from_slice(&piece);
        info.push(b'e');
        let announce = "https://tracker.example/announce";
        let mut out = Vec::new();
        out.extend_from_slice(format!("d8:announce{}:{announce}4:info", announce.len()).as_bytes());
        out.extend_from_slice(&info);
        out.push(b'e');
        out
    }

    /// A torrent saved at `save_path`, held paused and trusted as complete so
    /// nothing is written there. Its info hash.
    fn add_at(s: &TestState, name: &str, save_path: &str) -> String {
        crate::api::add_torrent_bytes(
            &s.state,
            &torrent_bytes(name),
            "",
            save_path,
            "",
            true,
            true,
            "hoard",
        )
        .unwrap_or_else(|e| panic!("add {name}: {e}"))
        .0
    }

    /// The manager and info hash of a torrent the daemon holds.
    fn manager_and_hash(
        s: &TestState,
        hash: &str,
    ) -> (
        std::sync::Arc<typhon_engine::torrent::TorrentManager>,
        typhon_engine::torrent::meta::InfoHash,
    ) {
        let (engine, t) = crate::api::find_torrent(&s.state, hash).expect("held");
        (
            s.state.engines.get(&engine).unwrap().manager.clone(),
            t.meta.info_hash,
        )
    }

    fn file_in(dir: &Path, name: &str) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let f = dir.join(name);
        std::fs::write(&f, b"x").unwrap();
        f
    }

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pathroots-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_path_lies_under_a_root_by_component_not_by_prefix() {
        let d = scratch("lies");
        std::fs::create_dir_all(d.join("data")).unwrap();
        std::fs::create_dir_all(d.join("data-other")).unwrap();
        let root = std::fs::canonicalize(d.join("data")).unwrap();
        let other = std::fs::canonicalize(d.join("data-other")).unwrap();
        assert!(lies_under(&root.join("x"), std::slice::from_ref(&root)));
        assert!(lies_under(&root, std::slice::from_ref(&root)));
        assert!(!lies_under(&other.join("x"), std::slice::from_ref(&root)));
        assert!(!lies_under(&root, &[PathBuf::new()]));
        assert!(!lies_under(&root, &[d.join("missing")]));
        assert!(!lies_under(&root, &[PathBuf::from("/")]), "/ is no root");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A torrent added with `/` as its save path does not make the disk known.
    #[test]
    fn a_torrent_saved_at_the_filesystem_root_makes_nothing_known() {
        let s = st("pr-slash", "");
        add_at(&s, "rooted", "/");
        let out = scratch("slash");
        let f = file_in(&out, "a.torrent");
        assert!(within_known_dirs(&s.state, &f.to_string_lossy()).is_err());
        let _ = std::fs::remove_dir_all(&out);
    }

    /// Nor does one saved a single folder below it: that is a whole mount.
    #[test]
    fn a_torrent_saved_one_folder_below_the_root_makes_nothing_known() {
        let s = st("pr-one", "");
        add_at(&s, "shallow", "/tmp");
        let out = scratch("one");
        let f = file_in(&out, "a.torrent");
        assert!(within_known_dirs(&s.state, &f.to_string_lossy()).is_err());
        let _ = std::fs::remove_dir_all(&out);
    }

    /// The data folder is known to `within_known_dirs` and invisible to
    /// `within_download_dirs`.
    #[test]
    fn the_data_folder_is_known_but_not_a_download_folder() {
        let data = scratch("data");
        let s = st("pr-data", &format!("data_dir = '{}'\n", data.display()));
        let f = file_in(&data, "default.toml");
        assert!(within_known_dirs(&s.state, &f.to_string_lossy()).is_ok());
        assert!(within_download_dirs(&s.state, &f.to_string_lossy()).is_err());
        // Even a torrent saved inside it does not open it to a listing.
        let deep = data.join("a").join("b");
        std::fs::create_dir_all(&deep).unwrap();
        add_at(&s, "inside", &deep.to_string_lossy());
        let g = file_in(&deep, "c.torrent");
        assert!(within_known_dirs(&s.state, &g.to_string_lossy()).is_ok());
        assert!(within_download_dirs(&s.state, &g.to_string_lossy()).is_err());
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A folder a torrent is saved in is known from the next call; once its
    /// last torrent is gone it is not; a move makes the old folder unknown and
    /// the new one known.
    #[test]
    fn the_folders_follow_the_torrents_as_they_come_go_and_move() {
        let s = st("pr-follow", "");
        let base = scratch("follow");
        let (one, two, other) = (
            base.join("lib").join("one"),
            base.join("lib").join("two"),
            base.join("lib").join("other"),
        );
        let (f1, f2, fo) = (
            file_in(&one, "a.torrent"),
            file_in(&two, "a.torrent"),
            file_in(&other, "a.torrent"),
        );
        let known = |f: &PathBuf| within_known_dirs(&s.state, &f.to_string_lossy()).is_ok();
        assert!(!known(&f1) && !known(&f2));

        let h1 = add_at(&s, "first", &one.to_string_lossy());
        assert!(known(&f1), "known at once");
        // A second torrent in the same folder keeps it known after the first goes.
        let h1b = add_at(&s, "second", &one.to_string_lossy());
        let (m, ih) = manager_and_hash(&s, &h1);
        m.remove_torrent(&ih, true).unwrap();
        assert!(known(&f1), "one torrent still saved there");
        let (m, ihb) = manager_and_hash(&s, &h1b);
        m.set_save_path(&ihb, &two.to_string_lossy()).unwrap();
        assert!(!known(&f1), "the old folder is unknown after the move");
        assert!(known(&f2), "the new folder is known after the move");
        m.remove_torrent(&ihb, true).unwrap();
        assert!(!known(&f2), "the last torrent is gone");
        assert!(!known(&fo));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A refusal costs the same after an add as before it: nothing is walked.
    /// (A rebuild of the folder set at this size takes tens of milliseconds
    /// even on a fast machine; a lookup takes microseconds. The median is judged:
    /// a walk would slow every refusal, a busy machine only delays a few.)
    #[test]
    fn a_refusal_right_after_an_add_does_not_walk_the_catalogue() {
        use typhon_engine::torrent::meta::TorrentState;
        let s = st("pr-fast", "");
        let engines = s.state.engines.engines();
        let manager = engines[0].manager.clone();
        let base =
            typhon_engine::torrent::metainfo::parse_torrent_bytes(&torrent_bytes("bench")).unwrap();
        let root = scratch("fast");
        let dirs: Vec<PathBuf> = (0..20)
            .map(|i| root.join(format!("vol{i}")).join("lib"))
            .collect();
        for d in &dirs {
            std::fs::create_dir_all(d).unwrap();
        }
        let mut n = 0u64;
        let mut add_one = |manager: &typhon_engine::torrent::TorrentManager| {
            let mut meta = base.clone();
            meta.info_hash[..8].copy_from_slice(&n.to_be_bytes());
            let st = TorrentState::new(meta, dirs[n as usize % dirs.len()].clone(), true);
            manager.insert_prebuilt(std::sync::Arc::new(st));
            n += 1;
        };
        for _ in 0..150_000 {
            add_one(&manager);
        }
        let outside = file_in(&root.join("elsewhere").join("deep"), "a.torrent");
        let path = outside.to_string_lossy().into_owned();
        assert!(within_known_dirs(&s.state, &path).is_err());
        let mut took = Vec::new();
        for _ in 0..20 {
            add_one(&manager);
            let t = std::time::Instant::now();
            assert!(within_known_dirs(&s.state, &path).is_err());
            took.push(t.elapsed());
        }
        took.sort();
        assert!(
            took[took.len() / 2] < std::time::Duration::from_millis(20),
            "refusals after an add took {took:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A daemon whose config file, data folder and engines' state folders are
    /// three different folders, none of them under the other, all beside `base`.
    /// Returns the state with no `download_roots`, and the three folders.
    fn apart(tag: &str) -> (TestState, PathBuf, PathBuf, PathBuf) {
        let base = scratch(tag);
        let (conf, data) = (base.join("conf"), base.join("data"));
        std::fs::create_dir_all(&conf).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let mut s = st(tag, &format!("data_dir = '{}'\n", data.display()));
        let mut roots = (*s.state.boot_roots).clone();
        roots.lenient_saves = false;
        s.state.boot_roots = std::sync::Arc::new(roots);
        s.state.config_path = conf.join("default.toml");
        std::fs::write(&s.state.config_path, b"x").unwrap();
        let state_dir = s.state.engines.engines()[0].manager.state_dir();
        std::fs::create_dir_all(&state_dir).unwrap();
        (s, conf, data, state_dir)
    }

    /// With no `download_roots`, any folder is allowed but the ones the daemon
    /// opens itself: the data folder, the folder of the config file and the
    /// state folder of an engine, whatever else is or is not saved anywhere. A
    /// list in the config replaces the rule.
    #[test]
    fn without_a_list_a_path_is_allowed_except_the_folders_the_daemon_opens() {
        let (mut s, conf, data, state_dir) = apart("pr-auto");
        let base = scratch("auto");
        let media = base.join("media").join("films");
        let fresh = file_in(&media, "a.torrent");
        let listed =
            |s: &TestState, f: &Path| within_download_dirs(&s.state, &f.to_string_lossy()).is_ok();
        let confined = |s: &TestState, p: &Path| confine_save_path(&s.state, &p.to_string_lossy());
        assert!(listed(&s, &fresh), "a folder no torrent is saved in");
        assert!(confined(&s, &media).is_ok());
        assert!(
            confined(&s, &media.join("not").join("yet")).is_ok(),
            "a folder not made yet"
        );
        // Nothing to do with the torrents the daemon holds.
        add_at(&s, "held", &base.join("other").to_string_lossy());
        assert!(listed(&s, &fresh));

        for (what, dir) in [
            ("data", &data),
            ("config", &conf),
            ("engine state", &state_dir),
        ] {
            let inside = file_in(&dir.join("sub"), "x.torrent");
            assert!(!listed(&s, &inside), "{what} folder: a file below it");
            assert_eq!(confined(&s, dir).unwrap_err(), OUTSIDE_ROOTS, "{what}");
            assert!(
                confined(&s, &dir.join("new")).is_err(),
                "{what}: not made yet"
            );
            assert!(
                confined(&s, &dir.join("a").join("..").join("b")).is_err(),
                "{what}: ..",
            );
        }
        assert!(
            confined(&s, &conf.join("..").join("elsewhere")).is_ok(),
            ".. that leaves the config folder"
        );
        assert!(
            confined(&s, &conf.join("..").join("conf").join("x")).is_err(),
            ".. that comes back into it"
        );
        // A DESTINATION that holds a folder of the daemon is refused too: a
        // torrent named `conf` would write there. A listing may show it.
        let parent = conf.parent().unwrap();
        assert!(
            confined(&s, parent).is_err(),
            "the parent of the config folder"
        );
        assert!(
            confined(&s, &parent.join("new")).is_ok(),
            "a sibling folder"
        );
        assert!(confined(&s, Path::new("/")).is_err(), "/ holds them all");
        assert!(
            listed(&s, &file_in(parent, "p.torrent")),
            "a listing of that parent stays allowed"
        );
        assert!(confined(&s, Path::new("relative/path")).is_err());
        assert!(
            confined(&s, &media.join("..")).is_ok(),
            "an ordinary parent of a folder"
        );

        // A list in the config replaces the rule, and its data-folder carve-out stays.
        let mut roots = (*s.state.boot_roots).clone();
        roots.download_roots = vec![conf.parent().unwrap().to_path_buf()];
        s.state.boot_roots = std::sync::Arc::new(roots);
        assert!(!listed(&s, &fresh), "outside the listed root");
        assert!(
            !listed(&s, &file_in(&data, "y.torrent")),
            "data under a root"
        );
        assert!(
            listed(&s, &file_in(&conf, "y.torrent")),
            "with a list, only the data folder is carved out"
        );
        let mut roots = (*s.state.boot_roots).clone();
        roots.download_roots = vec![media.clone()];
        s.state.boot_roots = std::sync::Arc::new(roots);
        assert!(listed(&s, &fresh));
        assert!(!listed(&s, &file_in(&conf, "y.torrent")));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A data file reached through a link is judged like a folder the API
    /// names: cross-seed data under the roots passes, the daemon's own files
    /// and anything outside a configured list are refused, with a reason.
    #[cfg(unix)]
    #[test]
    fn a_link_in_a_data_path_is_judged_like_a_folder_the_api_names() {
        let (mut s, conf, data, state_dir) = apart("pr-linkpol");
        let base = scratch("linkpol");
        let lib = base.join("library");
        let other = base.join("other");
        for d in [&lib, &other] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join("f.mkv"), b"x").unwrap();
        }
        std::fs::write(data.join("hydra.db"), b"x").unwrap();
        std::fs::write(state_dir.join("state.db"), b"x").unwrap();
        let canon = |p: PathBuf| std::fs::canonicalize(p).unwrap();
        let verdict = |s: &TestState, p: &Path| link_policy(&s.state)(&canon(p.to_path_buf()));
        // No list: everything but the folders the daemon opens.
        assert!(verdict(&s, &lib.join("f.mkv")).is_ok());
        assert!(verdict(&s, &other.join("f.mkv")).is_ok());
        for (what, f) in [
            ("config", conf.join("default.toml")),
            ("data", data.join("hydra.db")),
            ("engine state", state_dir.join("state.db")),
        ] {
            let why = verdict(&s, &f).unwrap_err();
            assert!(why.contains("download_roots"), "{what}: {why}");
        }
        // A list: only under it.
        let mut roots = (*s.state.boot_roots).clone();
        roots.download_roots = vec![lib.clone()];
        s.state.boot_roots = std::sync::Arc::new(roots);
        assert!(verdict(&s, &lib.join("f.mkv")).is_ok());
        assert!(verdict(&s, &other.join("f.mkv")).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The same folder reached by another name is the same folder: a link to
    /// the config folder, to the data folder or to an engine's state folder is
    /// refused, a link inside a free folder that leads there too, and a link
    /// to a free folder is allowed. (A second MOUNT of one folder, as in a
    /// container, is judged by the same device and inode; a link is what a
    /// test can make without a privileged bind mount.)
    #[cfg(unix)]
    #[test]
    fn a_second_name_for_a_folder_the_daemon_opens_is_refused() {
        let (s, conf, data, state_dir) = apart("pr-names");
        let base = scratch("names");
        let free = base.join("free");
        std::fs::create_dir_all(&free).unwrap();
        let listed = |p: &Path| within_download_dirs(&s.state, &p.to_string_lossy()).is_ok();
        let confined = |p: &Path| confine_save_path(&s.state, &p.to_string_lossy()).is_ok();
        for (name, target) in [
            ("to-config", &conf),
            ("to-data", &data),
            ("to-state", &state_dir),
        ] {
            let link = base.join(name);
            std::os::unix::fs::symlink(target, &link).unwrap();
            let f = file_in(target, &format!("{name}.torrent"));
            assert!(!listed(&link), "{name}");
            assert!(
                !listed(&link.join(f.file_name().unwrap())),
                "{name}: a file"
            );
            assert!(!confined(&link), "{name}: as a save folder");
            assert!(!confined(&link.join("new")), "{name}: below, not made yet");
            // The same through a link that lies in a free folder.
            let inner = free.join(name);
            std::os::unix::fs::symlink(target, &inner).unwrap();
            assert!(!confined(&inner.join("x")), "{name}: through a free folder");
        }
        let other = base.join("other");
        std::fs::create_dir_all(&other).unwrap();
        let ok = base.join("to-other");
        std::os::unix::fs::symlink(&other, &ok).unwrap();
        assert!(confined(&ok.join("new")), "a link to a free folder");
        assert!(listed(&ok));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A relative config path (`hydranos.toml`) names the folder the daemon runs in.
    #[test]
    fn a_config_file_named_without_a_folder_excludes_the_working_folder() {
        let mut s = st("pr-rel", "");
        s.state.config_path = PathBuf::from("hydranos.toml");
        // `in_excluded` takes a canonical path, as its callers pass it: on
        // Windows a canonical path carries the `\\?\` prefix the bare working
        // folder lacks.
        let cwd = std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap();
        assert!(!excluded_dirs(&s.state).is_empty());
        assert!(in_excluded(&s.state, &cwd.join("anything")));
    }

    /// A save folder is judged by its nearest folder that exists, so a folder
    /// not made yet is allowed under a root, and `..` or a link out is not.
    #[test]
    fn a_save_path_is_confined_to_the_roots_even_before_it_exists() {
        let base = scratch("confine");
        let (root, outside) = (base.join("root"), base.join("outside"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        let s = st(
            "pr-confine",
            &format!("download_roots = ['{}']\n", root.display()),
        );
        let ok = |p: String| confine_save_path(&s.state, &p);
        assert!(ok(root.display().to_string()).is_ok());
        assert!(ok(format!("{}/new/deeper", root.display())).is_ok());
        assert_eq!(
            ok(outside.display().to_string()).unwrap_err(),
            OUTSIDE_ROOTS
        );
        assert!(ok(format!("{}/../outside", root.display())).is_err());
        assert!(ok(format!("{}/new/../../outside", root.display())).is_err());
        #[cfg(unix)]
        assert!(
            ok(format!("{}/link/x", root.display())).is_err(),
            "link out"
        );
        assert!(ok("relative/path".into()).is_err());
        assert!(ok("/".into()).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    fn rss_kb() -> u64 {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|t| {
                t.lines()
                    .find(|l| l.starts_with("VmRSS:"))
                    .map(String::from)
            })
            .and_then(|l| l.split_whitespace().nth(1).and_then(|n| n.parse().ok()))
            .unwrap_or(0)
    }

    /// At the size of the production catalogue: what a refused call costs, and
    /// what an insertion costs with the save path counts kept. Run apart (it
    /// holds a million torrents):
    /// `cargo test --release --bin hydranos pathroots::tests::cost_at -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn cost_at_a_million_torrents() {
        use typhon_engine::torrent::meta::TorrentState;
        let s = st("pr-million", "");
        let engines = s.state.engines.engines();
        let manager = engines[0].manager.clone();
        let base =
            typhon_engine::torrent::metainfo::parse_torrent_bytes(&torrent_bytes("bench")).unwrap();
        let root = scratch("million");
        let dirs: Vec<PathBuf> = (0..40)
            .map(|i| root.join(format!("vol{i}")).join("lib"))
            .collect();
        for d in &dirs {
            std::fs::create_dir_all(d).unwrap();
        }
        let outside = file_in(&root.join("elsewhere").join("deep"), "a.torrent");
        let path = outside.to_string_lossy().into_owned();
        let states = |from: usize, to: usize| -> Vec<std::sync::Arc<TorrentState>> {
            (from..to)
                .map(|i| {
                    let mut meta = base.clone();
                    meta.info_hash[..8].copy_from_slice(&(i as u64).to_be_bytes());
                    std::sync::Arc::new(TorrentState::new(meta, dirs[i % dirs.len()].clone(), true))
                })
                .collect()
        };
        let mut filled = 0usize;
        for target in [100_000usize, 300_000, 1_100_000] {
            let rss = rss_kb();
            if filled > 0 && rss / filled as u64 * target as u64 > 20 * 1024 * 1024 {
                eprintln!(
                    "stopping before {target}: projected RSS above 20 GB (now {} MB at {filled})",
                    rss / 1024
                );
                break;
            }
            let batch = states(filled, target);
            let t0 = std::time::Instant::now();
            for st in batch {
                manager.insert_prebuilt(st);
            }
            let insert_total = t0.elapsed();
            eprintln!(
                "{target} torrents in memory: {} insertions in {insert_total:?} = {:?} each (RSS {} MB)",
                target - filled,
                insert_total / (target - filled) as u32,
                rss_kb() / 1024
            );
            filled = target;
            let _ = within_known_dirs(&s.state, &path);
            let n = 10_000u32;
            let t1 = std::time::Instant::now();
            for _ in 0..n {
                assert!(within_known_dirs(&s.state, &path).is_err());
            }
            eprintln!(
                "refused call at {filled} torrents: {:?} each (mean of {n})",
                t1.elapsed() / n
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
