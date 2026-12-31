//! What was saved and is not in use before a restart.
//!
//! Each route that saves such a change notes it here, and `/api/status` gives
//! the list, so every open page can say that a restart is due. It is kept in
//! memory only: the restart that applies the changes also empties it.

use std::collections::BTreeSet;
use std::sync::{Mutex, MutexGuard};

/// Settings read from the live configuration each time they are used. They
/// need no restart, though `POST /api/settings` asks for one.
const READ_LIVE: &[(&str, &str)] = &[
    ("race_drain", "enabled"),
    ("race_drain", "high_watermark_pct"),
    ("race_drain", "low_watermark_pct"),
    ("daemon", "create_torrent_folder"),
];

pub fn read_live(section: &str, key: &str) -> bool {
    section == "vpn_speedtest" || READ_LIVE.contains(&(section, key))
}

/// Names of what waits: `section.key` for a setting, `engine.<id>` for an
/// engine added or removed, and `network`, `egress`, `wireguard` or `reset`.
#[derive(Default)]
pub struct RestartWait(Mutex<BTreeSet<String>>);

impl RestartWait {
    fn names(&self) -> MutexGuard<'_, BTreeSet<String>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn add(&self, name: impl Into<String>) {
        self.names().insert(name.into());
    }

    /// For a save that compares with what runs: undone, it waits no more.
    pub fn set(&self, name: &str, waits: bool) {
        if waits {
            self.add(name);
        } else {
            self.names().remove(name);
        }
    }

    /// An engine added and removed again before the restart changes nothing.
    pub fn engine_removed(&self, id: &str) {
        let name = format!("engine.{id}");
        let mut names = self.names();
        if !names.remove(&name) {
            names.insert(name);
        }
    }

    pub fn list(&self) -> Vec<String> {
        self.names().iter().cloned().collect()
    }
}

#[cfg(test)]
#[path = "restartwait_tests.rs"]
mod tests;
