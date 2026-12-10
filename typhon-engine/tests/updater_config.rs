//! `hydranos-update` leaves the way the daemon's config says, wherever the
//! install keeps that config, and sends nothing when it cannot know.
//!
//! The program itself is run: what matters is which file it finds. Every case
//! ends before a request is made.

use std::path::{Path, PathBuf};

/// A kill switch with no way out: the one config that allows no request.
const CLOSED: &str = "[daemon]\nkill_switch = true\n";

struct Place(PathBuf);

impl Place {
    fn new(tag: &str) -> Place {
        let p = std::env::temp_dir().join(format!("hyd-updcfg-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(p.join("bin")).unwrap();
        std::fs::create_dir_all(p.join("home")).unwrap();
        Place(p)
    }
    /// `--check` with the binaries in `bin/`, no config beside them.
    fn check(&self, more: &[&str]) -> String {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_hydranos-update"))
            .args(["--check", "--dir"])
            .arg(self.0.join("bin"))
            .args(more)
            .current_dir(&self.0)
            .env("HOME", self.0.join("home"))
            .env_remove("XDG_CONFIG_HOME")
            .output()
            .unwrap();
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!out.status.success(), "{said}");
        said
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// ⭐ The installs that keep the config away from the binaries: it is found,
/// and its kill switch holds.
#[cfg(unix)]
#[test]
fn a_config_away_from_the_binaries_is_found_and_obeyed() {
    let p = Place::new("away");
    write(&p.0.join("home/.config/hydranos/default.toml"), CLOSED);
    let said = p.check(&[]);
    assert!(said.contains("kill switch"), "{said}");
    assert!(!said.contains("GET http"), "a request was made: {said}");
}

/// ⭐ No config anywhere: it may exist and hold a kill switch, so nothing is
/// sent, and the message says how to go on.
#[test]
fn no_config_found_sends_nothing() {
    let said = Place::new("none").check(&[]);
    assert!(
        said.contains("--config") && said.contains("--no-config"),
        "{said}"
    );
}

/// ⭐ A config that was named and cannot be read is not "no config".
#[test]
fn a_named_config_that_is_not_there_sends_nothing() {
    let said = Place::new("named").check(&["--config", "missing.toml"]);
    assert!(said.contains("missing.toml"), "{said}");
    assert!(!said.contains("GET http"), "a request was made: {said}");
}
