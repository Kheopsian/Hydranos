//! A database the daemon refuses leads to the repair page, and to no engine.
//!
//! The program itself is run: what matters is the order `main` does things in.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const LOADED: &str = "engine state loaded";
const RESCUE: &str = "starting in rescue mode";

struct Daemon {
    child: Child,
    dir: PathBuf,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn free_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

/// What the daemon logs, up to the first line that holds one of the two
/// outcomes. `prepare` is given the folder of its database. Read from the log
/// file: on Windows the output goes to the console, never to a pipe.
fn log_until_settled(tag: &str, prepare: impl Fn(&Path)) -> Vec<String> {
    let dir = std::env::temp_dir().join(format!("hydranos-store-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    prepare(&dir);
    let config = dir.join("default.toml");
    let text = include_str!("../../configs/default.toml")
        .replace("api_host = \"0.0.0.0\"", "api_host = \"127.0.0.1\"")
        .replace("api_port = 8199", &format!("api_port = {}", free_port()))
        .replace(
            "data_dir = \"/config\"",
            &format!("data_dir = '{}'", dir.display()),
        );
    assert!(text.contains(&dir.display().to_string()), "data_dir is set");
    std::fs::write(&config, text).unwrap();

    let child = Command::new(env!("CARGO_BIN_EXE_hydranos"))
        .arg("--config")
        .arg(&config)
        // No listener, no announce: only the order of the startup matters.
        .env("HYDRANOS_ENGINE_NET", "0")
        .env("RUST_LOG", "info")
        .env_remove("HYDRANOS_LOG_STDOUT")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let daemon = Daemon { child, dir };
    let log = daemon.dir.join("hydranos.log");
    let start = Instant::now();
    loop {
        let said = std::fs::read(&log).unwrap_or_default();
        let said = String::from_utf8_lossy(&said);
        let settled = |l: &&str| l.contains(LOADED) || l.contains(RESCUE);
        if let Some(last) = said.lines().position(|l| settled(&l)) {
            return said.lines().take(last + 1).map(String::from).collect();
        }
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "neither outcome after a minute:\n{said}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// ⭐ A column is missing: the repair page, before any engine loads a torrent.
/// The engines used to load and announce all of them first.
#[test]
fn a_refused_database_starts_no_engine() {
    let said = log_until_settled("refused", |dir| {
        let db = rusqlite::Connection::open(dir.join("hydra.db")).unwrap();
        db.execute_batch("CREATE TABLE torrents (info_hash TEXT PRIMARY KEY, name TEXT)")
            .unwrap();
    });
    let last = said.last().unwrap();
    assert!(last.contains(RESCUE), "{}", said.join("\n"));
}

/// The line the test above must not see is one a healthy start does log.
#[test]
fn a_healthy_database_starts_the_engines() {
    let said = log_until_settled("healthy", |_| {});
    let last = said.last().unwrap();
    assert!(last.contains(LOADED), "{}", said.join("\n"));
}
