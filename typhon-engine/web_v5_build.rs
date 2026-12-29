//! Lists the files of the v5 interface (`web-v5/dist`) for `hydra/web_v5.rs`.
//!
//! Vite names its files after their content, so the list cannot be written by
//! hand the way `web.rs` does for v4. Bun is needed to make them and not to
//! build the daemon: without them the build goes on, and `/v5/` says what is
//! missing. `HYDRANOS_REQUIRE_UI=1` makes that an error, for release builds.

use std::path::{Path, PathBuf};

/// Every file under `dir`, as (path below `dir` with `/`, path on disk).
fn files_in(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for entry in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                todo.push(path);
                continue;
            }
            let below = path.strip_prefix(dir).expect("walked from dir");
            let name = below.to_string_lossy().replace('\\', "/");
            // `.gitkeep`, which holds the folder's place in git.
            if !name.starts_with('.') {
                found.push((name, path));
            }
        }
    }
    found.sort();
    found
}

/// Write `web_v5_files.rs` to `out`: a slice of (path, bytes).
pub fn write_list(root: &Path, out: &Path) {
    let dist = root.join("web-v5").join("dist");
    println!("cargo:rerun-if-changed=web_v5_build.rs");
    println!("cargo:rerun-if-env-changed=HYDRANOS_REQUIRE_UI");
    println!("cargo:rerun-if-changed={}", dist.display());

    let mut files = files_in(&dist);
    if !files.iter().any(|(name, _)| name == "index.html") {
        let how =
            "the v5 interface is not built: run `bun install` then `bun run build` in web-v5/";
        assert!(
            std::env::var("HYDRANOS_REQUIRE_UI").as_deref() != Ok("1"),
            "{how}"
        );
        println!("cargo:warning={how}. /v5/ will say so");
        files.clear();
    }

    let mut list = String::from("&[\n");
    for (name, path) in files {
        let path = path
            .canonicalize()
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        list.push_str(&format!(
            "    ({name:?}, include_bytes!({:?}) as &[u8]),\n",
            path.display().to_string()
        ));
    }
    list.push_str("]\n");
    std::fs::write(out.join("web_v5_files.rs"), list)
        .unwrap_or_else(|e| panic!("cannot write web_v5_files.rs: {e}"));
}
