//! Builds the changelog the binary serves: CHANGELOG.md plus, as a
//! `## Unreleased` section above it, the fragments of `changelog.d/` that no
//! release has assembled yet. The file on disk is not touched; the result goes
//! to OUT_DIR/CHANGELOG.md, which `hydra/api.rs` includes.
//!
//! Also lists the files of the v5 interface, see `web_v5_build.rs`.

mod changelog_build;
mod web_v5_build;

use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let root = manifest.join("..");
    let changelog_path = root.join("CHANGELOG.md");
    let fragments_dir = root.join("changelog.d");

    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=changelog_build.rs");
    println!("cargo:rerun-if-changed={}", changelog_path.display());
    // The folder catches a file added or removed; each file present now catches
    // an edit of one that was already there.
    println!("cargo:rerun-if-changed={}", fragments_dir.display());
    if let Ok(entries) = std::fs::read_dir(&fragments_dir) {
        let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for p in paths {
            println!("cargo:rerun-if-changed={}", p.display());
        }
    }

    let changelog = std::fs::read_to_string(&changelog_path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", changelog_path.display()));
    let (fragments, skipped) = changelog_build::read_fragments(&fragments_dir);
    for name in skipped {
        println!(
            "cargo:warning=changelog.d/{name} is not a fragment (<zone>-<slug>.<type>.md, not empty) and is left out of the changelog"
        );
    }
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    web_v5_build::write_list(&root, &out_dir);
    let out = out_dir.join("CHANGELOG.md");
    std::fs::write(
        &out,
        changelog_build::with_unreleased(&changelog, &fragments),
    )
    .unwrap_or_else(|e| panic!("cannot write {}: {e}", out.display()));
}
