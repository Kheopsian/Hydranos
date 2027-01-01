//! The daemon configuration, read from the same default.toml the Go binary reads.
//!
//! The file format is frozen for the port. An existing install must be able to
//! run 4.0.0 against the config it already has, and roll back to 3.x against
//! that same file: a config the new binary rewrote in its own dialect would
//! make the rollback a restore-from-backup instead of an image change.
//!
//! Only the sections the ported surface needs are typed. Everything else is
//! kept verbatim in `rest` so that a round trip never drops a key the rest of
//! the daemon still relies on.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// `[daemon] node_move_mode`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MoveMode {
    #[default]
    Automatic,
    /// The files are copied from node to node: no tracker counts a download.
    Direct,
    /// The node downloads them from the swarm, the other node included.
    Fast,
}

impl MoveMode {
    /// As an API names it; `None` for another word.
    pub fn named(s: &str) -> Option<Self> {
        match s {
            "automatic" => Some(MoveMode::Automatic),
            "direct" => Some(MoveMode::Direct),
            "fast" => Some(MoveMode::Fast),
            _ => None,
        }
    }

    pub fn is_direct_for(self, private: bool) -> bool {
        match self {
            MoveMode::Automatic => private,
            MoveMode::Direct => true,
            MoveMode::Fast => false,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Daemon {
    #[serde(default)]
    pub api_host: String,
    #[serde(default)]
    pub api_port: u16,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub data_dir: String,
    /// The folders a path named through the API (a save path, a category's
    /// folder, a `.torrent` to read, a listing) must lie under. Empty (the
    /// default): any absolute path is allowed except what lies in a folder
    /// the daemon opens itself (the folder of the config file, `data_dir`, the
    /// state folder of each engine, also reached by another name). Setting the
    /// list is recommended: it limits where torrents can be added, moved and
    /// listed (it protects a media library). A path in this list replaces that
    /// rule.
    ///
    /// Written in this file by hand only: no route of the API changes it, so a
    /// caller of the API cannot widen what it may name. Read at startup.
    #[serde(default)]
    pub download_roots: Vec<String>,
    /// This node was enrolled into a fleet and is driven through its API key by
    /// the controller. First-run setup (which would hand that key to whoever
    /// holds the setup code) is closed on it; the operator sets a password on
    /// the host with `hydranos reset-password`. Off by default.
    #[serde(default)]
    pub enrolled: bool,
    // No `agent_token`: the 3.x agent channel it guarded is gone, and a key
    // still in an old file is named at startup by `deadkeys`.
    #[serde(default)]
    pub create_torrent_folder: bool,
    #[serde(default)]
    pub update_check_disabled: bool,
    /// The interface the daemon's OWN requests leave by (tracker lists,
    /// ipfilter lists, the update check, webhooks, `.torrent` URLs). Empty =
    /// the default route. Not the engines': each has its own in its section.
    #[serde(default)]
    pub bind_interface: String,
    /// The kill switch, as written. Absent = deduced from `[network] mode`:
    /// armed in every mode but direct (`killswitch::armed`). `false` disarms
    /// it on purpose; `true` arms it even in direct mode.
    #[serde(default)]
    pub kill_switch: Option<bool>,
    /// Where the daemon's own requests go: "auto" (empty, follows the mode),
    /// "direct", "proxy" (`[proxy]`) or "engine:<id>". See `egress::resolve`.
    #[serde(default)]
    pub egress: String,
    /// Destinations the daemon's own requests reach by the host's default
    /// route whatever `egress` says, the kill switch included: networks
    /// (`192.168.1.0/24`), addresses and host names (`prowlarr`). For a feed or
    /// an indexer on the LAN while everything else stays in the tunnel. See
    /// `egress::Bypass`.
    #[serde(default)]
    pub bypass: Vec<String>,
    /// `/health` answers anyone with the status word and the version; with
    /// this on, the engines, the store, the problems and the uptime need the
    /// API key. The status code is the same either way. Absent = on; `false`
    /// leaves the detail public.
    /// Exception: while the catalogue loads (before the API is up) `/health`
    /// still answers its startup form -- status "starting", version, uptime
    /// and restore progress -- to anyone, as `/api/startup` does: the
    /// startup screen reads that progress without a key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_detail_requires_key: Option<bool>,
    /// `/metrics` needs the API key (`X-Api-Key`; `?apikey=` too when
    /// `api_key_in_query` is on). Absent = on: a Prometheus scrape sends the
    /// key. `false` leaves it public.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics_require_key: Option<bool>,
    /// Accept the API key as an `?apikey=` query parameter. Off by default:
    /// an address ends up in proxy access logs, browser history and the
    /// Referer, and the key is the whole instance. The `X-Api-Key` header is
    /// always accepted. Turn it on for a client that cannot set a header.
    #[serde(default)]
    pub api_key_in_query: bool,
    /// Host names this daemon answers to. Absent or empty = any, as before.
    /// With a list, a request whose `Host` is none of them, not an IP
    /// literal, not `localhost` and not the host of `public_url` is refused
    /// (403): a name an attacker controls that resolves to this machine is
    /// then not served. An entry is a host (`hydra.lan`) or a host and port
    /// (`hydra.lan:8199`); case and a trailing dot do not matter. A single
    /// name written as a string (`allowed_hosts = "hydra.lan"`) is read as a
    /// list of one rather than stopping the daemon at startup.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "one_or_many"
    )]
    pub allowed_hosts: Vec<String>,
    /// Serve the API over https: paths of a PEM certificate chain and a PEM
    /// private key. Both set and readable: the API answers https on its port.
    /// Both empty (the default): http, as always. One without the other, or a
    /// file that cannot be read or does not match: the daemon refuses to
    /// start, never falls back to http.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tls_cert: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tls_key: String,
    /// The address this daemon is reached on, as a node being enrolled should
    /// use it (`https://hydra.example.net:9443`). Empty = the caller's `Host`
    /// header, as before.
    #[serde(default)]
    pub public_url: String,
    /// Networks (CIDR, or a bare address) a fleet node may be declared over
    /// plain `http://` on, besides loopback and the WireGuard networks
    /// Hydranos manages: for a LAN, or a WireGuard or Tailscale network you
    /// run yourself. Empty (the default) = none. An entry that is not an
    /// address or a CIDR stops the daemon at start, naming this setting.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub node_trusted_networks: Vec<String>,
    /// How a torrent goes from one node to another: `automatic` (the default)
    /// copies a private one from node to node and lets a public one download
    /// from the swarm, `direct` always copies, `fast` always downloads.
    #[serde(default)]
    pub node_move_mode: MoveMode,
    /// Whether the daemon asks an address-echo service which address it leaves
    /// by (the header's exit address, `/api/public-ip`, the Network tab's
    /// check). Absent = yes. `false` sends nothing to any echo service: what
    /// depends on the exit address then reads "unknown".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_probe: Option<bool>,
    /// The echo service `exit_probe` asks, answering a bare address. Empty =
    /// the default one. A custom service is asked over IPv4 or IPv6 as the
    /// system picks, so the IPv6-only measurement is not made for it.
    #[serde(default)]
    pub exit_probe_url: String,
    /// In gluetun mode: whether to check that the address the daemon leaves
    /// by is the one gluetun reports for its tunnel. "warn" (empty, the
    /// default) logs a mismatch; "off" checks nothing; "block" keeps every
    /// engine off the network on a mismatch, or when the check cannot be made
    /// (`exit_probe = false`, gluetun's control server unreachable). An
    /// unknown word is read as "warn" and warned about by name. The check is
    /// made once, at startup (under "block", up to four tries five seconds
    /// apart); there is no later re-check, so an engine kept off because
    /// gluetun stayed unready needs the daemon restarted.
    #[serde(default)]
    pub gluetun_verify: String,
    /// While the kill switch is armed, a tracker name that would go to the
    /// host's own resolver (a pinned interface with no tunnel DNS server: one
    /// Hydranos does not manage, or a WireGuard file without `DNS =`) fails
    /// instead; this includes the address-echo name of an engine's exit
    /// probe. Off by default. No other resolver is ever added.
    #[serde(default)]
    pub dns_no_host_fallback: bool,
    /// The daemon's own files are created 0600, and ones that exist are
    /// brought back to 0600 at startup: hydranos.log (and its rotated .1 to
    /// .4), this config file, hydra.db and bench.db, each with its -wal, -shm
    /// and -journal. NOT covered: categories.json (a 3.x file the daemon only
    /// reads) and everything downloaded. Default off: another account on the
    /// host (a backup job, a reader of the config) keeps reading them, except
    /// bench.db, which holds peer addresses and is always 0600. Unix only.
    #[serde(default)]
    pub private_files: bool,
    /// Resident-memory ceiling for the whole daemon, in MiB. Past it the daemon
    /// logs one error (and one line when it is back under), so the Logs tab
    /// shows it before the kernel's OOM killer does. 0 = off, the default.
    /// A negative value is refused when the file is read.
    #[serde(default)]
    pub memory_alert_mb: i64,
    /// Reserve a torrent's files (`fallocate`) at its first write in this
    /// process, so a disk too small fails on the first piece. Linux only.
    /// Default off; read at startup, a change needs a restart.
    #[serde(default)]
    pub preallocate: bool,
    /// Checks (and path-claim proofs) reading at once across every disk.
    /// 0 = no cap: each disk is read by `recheck_per_disk` checks at a time,
    /// and every disk can be at once. Absent = `TYPHON_RECHECK_TORRENTS`,
    /// else 0. 0 to 64. Applied live.
    #[serde(default)]
    pub recheck_torrents: Option<i64>,
    /// Checks reading one disk at once. 0 = by the kind of disk: 1 on a hard
    /// drive (two make it seek between them for every read), 4 on an SSD;
    /// Linux only tells them apart, elsewhere every disk is a hard drive.
    /// Absent = `TYPHON_RECHECK_PER_DISK`, else 0. 0 to 64. Applied live.
    #[serde(default)]
    pub recheck_per_disk: Option<i64>,
    /// Pieces one check reads at once. 0 = by the kind of disk: 4 on a hard
    /// drive, 8 on an SSD. Absent = `TYPHON_RECHECK_CONCURRENCY`, else 0.
    /// 0 to 64. Applied live, from the next check on.
    #[serde(default)]
    pub recheck_pieces: Option<i64>,
    /// Memory for the slices read to serve peers, in MiB, one budget for
    /// every engine of the daemon. 0 = no cache: every request is read from
    /// disk. Absent = 256. 0 to 65536. Applied live: a smaller value drops
    /// the coldest slices at once.
    #[serde(default)]
    pub read_cache_mb: Option<i64>,
    /// Check a piece against its hash before sending it, when it was not
    /// checked since the torrent was added or its file changed since. Each
    /// piece is read whole once. Absent = true. Applied live.
    #[serde(default)]
    pub verify_on_upload: Option<bool>,
}

/// The echo service asked when `[daemon] exit_probe_url` is empty.
pub const DEFAULT_EXIT_PROBE_URL: &str = "https://api.ipify.org/";

impl Daemon {
    /// `node_trusted_networks`, read: every entry, or the first one that is
    /// neither an address nor a CIDR, said with the setting's name.
    pub fn node_trusted_networks(
        &self,
    ) -> Result<Vec<typhon_engine::peer::proxy_protocol::Cidr>, String> {
        self.node_trusted_networks
            .iter()
            .map(|s| {
                typhon_engine::peer::proxy_protocol::Cidr::parse(s.trim()).map_err(|e| {
                    format!(
                        "[daemon] node_trusted_networks: {s:?} is not an address or a CIDR ({e})"
                    )
                })
            })
            .collect()
    }

    /// The three recheck limits, named as in the file, as set there.
    pub fn recheck_limits(&self) -> [(&'static str, Option<i64>); 3] {
        [
            ("recheck_torrents", self.recheck_torrents),
            ("recheck_per_disk", self.recheck_per_disk),
            ("recheck_pieces", self.recheck_pieces),
        ]
    }

    /// Why a recheck limit is refused: one outside 0 (no cap, or by the kind
    /// of disk) to 64.
    pub fn recheck_limits_error(&self) -> Option<String> {
        let max = typhon_engine::torrent::RECHECK_LIMIT_MAX as i64;
        self.recheck_limits().into_iter().find_map(|(name, v)| {
            let min = 0;
            v.filter(|v| !(min..=max).contains(v)).map(|v| {
                format!(
                    "[daemon] {name} = {v} is out of range: {min} to {max}, or leave it out for the default"
                )
            })
        })
    }

    /// Put the recheck limits in force in the engine, now.
    pub fn apply_recheck_limits(&self) {
        let n = |v: Option<i64>| v.and_then(|v| usize::try_from(v).ok());
        typhon_engine::torrent::set_recheck_limits(
            n(self.recheck_torrents),
            n(self.recheck_per_disk),
            n(self.recheck_pieces),
        );
    }

    /// Why `read_cache_mb` is refused: one outside 0 to 65536.
    pub fn read_cache_error(&self) -> Option<String> {
        let max = typhon_engine::disk::readcache::MAX_MB as i64;
        self.read_cache_mb
            .filter(|v| !(0..=max).contains(v))
            .map(|v| {
                format!(
                    "[daemon] read_cache_mb = {v} is out of range: 0 to {max}, or leave it out for the default"
                )
            })
    }

    /// The read cache budget in bytes.
    pub fn read_cache_bytes(&self) -> u64 {
        let mb = self
            .read_cache_mb
            .and_then(|v| u64::try_from(v).ok())
            .unwrap_or(typhon_engine::disk::readcache::DEFAULT_MB)
            .min(typhon_engine::disk::readcache::MAX_MB);
        mb << 20
    }

    /// Put the read cache budget in force, now.
    pub fn apply_read_cache(&self) {
        typhon_engine::disk::ReadCache::process().set_budget(self.read_cache_bytes());
    }

    /// Put `verify_on_upload` in force, now.
    pub fn apply_verify_on_upload(&self) {
        typhon_engine::torrent::proof::set_verify_on_upload(self.verify_on_upload.unwrap_or(true));
    }

    /// The API is served over https (`tls_cert` and `tls_key`).
    pub fn tls_enabled(&self) -> bool {
        !self.tls_cert.trim().is_empty() && !self.tls_key.trim().is_empty()
    }

    /// `/metrics` wants the key unless the file says `false`.
    pub fn metrics_needs_key(&self) -> bool {
        self.metrics_require_key.unwrap_or(true)
    }

    /// The detail of `/health` wants the key unless the file says `false`.
    pub fn health_detail_needs_key(&self) -> bool {
        self.health_detail_requires_key.unwrap_or(true)
    }

    pub fn exit_probe_enabled(&self) -> bool {
        self.exit_probe.unwrap_or(true)
    }

    /// The memory ceiling in bytes, 0 = off.
    pub fn memory_alert_bytes(&self) -> u64 {
        u64::try_from(self.memory_alert_mb)
            .unwrap_or(0)
            .saturating_mul(1 << 20)
    }

    pub fn exit_probe_url(&self) -> String {
        let u = self.exit_probe_url.trim();
        if u.is_empty() {
            DEFAULT_EXIT_PROBE_URL.to_string()
        } else {
            u.to_string()
        }
    }
}

/// `[proxy]`: the SOCKS5 proxy the daemon's own requests go through. The
/// section and its keys are 3.x's, where they carried the public-IP lookup
/// and the speed test; an old file keeps meaning what it said.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Proxy {
    #[serde(default)]
    pub socks5_host: String,
    #[serde(default)]
    pub socks5_port: u16,
    #[serde(default)]
    pub socks5_user: String,
    #[serde(default)]
    pub socks5_pass: String,
}

impl Session {
    pub fn udp_trackers(&self) -> bool {
        self.enable_udp_trackers.unwrap_or(true)
    }

    /// How long a race keeps retrying, every 5 s, a tracker that answers
    /// "unregistered torrent". 6 minutes when unset.
    pub fn registration_retry_minutes(&self) -> u64 {
        self.registration_retry_minutes.unwrap_or(6)
    }
}

/// Order in which an engine's torrents join the announce schedule.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum AnnounceSort {
    #[default]
    Default = 0,
    Size = 1,
    Ratio = 2,
}

/// An engine's announce order while it runs: a settings save changes it, and
/// the scheduler reads it on its next cycle.
#[derive(Debug, Default)]
pub struct LiveAnnounceSort(std::sync::atomic::AtomicU8);

impl LiveAnnounceSort {
    pub fn new(sort: AnnounceSort) -> Self {
        Self(std::sync::atomic::AtomicU8::new(sort as u8))
    }

    pub fn get(&self) -> AnnounceSort {
        match self.0.load(std::sync::atomic::Ordering::Relaxed) {
            1 => AnnounceSort::Size,
            2 => AnnounceSort::Ratio,
            _ => AnnounceSort::Default,
        }
    }

    pub fn set(&self, sort: AnnounceSort) {
        self.0
            .store(sort as u8, std::sync::atomic::Ordering::Relaxed);
    }
}

/// One engine's section of the config ([race] or [hoard]).
///
/// Only the keys the ported surface reads are typed. The rest stays in the file
/// and is served verbatim by /api/settings, which re-reads it.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Session {
    /// Default folder offered by the WebUI for adds without a category.
    /// An empty value requires an explicit folder or a category.
    #[serde(default)]
    pub default_save_path: String,
    /// I2P-only engine via an existing router's numeric SAM endpoint.
    #[serde(default, deserialize_with = "typhon_engine::i2p::deserialize_sam")]
    pub i2p_sam: String,
    /// Order in which torrents not announced yet join the schedule. Applied live.
    #[serde(default)]
    pub announce_sort: AnnounceSort,
    #[serde(default)]
    pub registration_retry_minutes: Option<u64>,
    #[serde(default)]
    pub listen_port: u16,
    #[serde(default)]
    pub bind_interface: String,
    #[serde(default)]
    pub start_paused: bool,
    #[serde(default)]
    pub max_connections: i64,
    /// New outbound peer dials per second, 0 = unlimited. Written by the
    /// dial-limits route; until 4.4 nothing read it from the file, so the
    /// route's change was the only way to set it and a restart lost it.
    /// Defaults to 50 when the key is absent, so an upgrade that keeps an old
    /// config file is bounded too; write 0 explicitly to keep it unlimited.
    #[serde(default = "default_max_dials_per_sec")]
    pub max_dials_per_sec: f64,
    /// Download memory budget in MiB (pieces in flight and pieces waiting
    /// for their write); 0 = automatic, an eighth of the memory available.
    #[serde(default)]
    pub piece_memory_mb: i64,
    // On unless switched off, as the template and the documentation say: in
    // 4.3 a section without these keys turned DHT, PEX and webseeds off.
    #[serde(default = "default_true")]
    pub enable_dht: bool,
    #[serde(default = "default_true")]
    pub enable_pex: bool,
    #[serde(default = "default_true")]
    pub enable_webseed: bool,
    /// Let private torrents use the webseed mirrors their .torrent lists.
    /// Absent means yes (the behaviour so far); `false` keeps them off the
    /// mirrors. Only matters while `enable_webseed` is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webseed_private: Option<bool>,
    /// Let a webseed mirror be an internal address (loopback, private,
    /// link-local...), by address or by a name that resolves to one. Absent
    /// means no: the mirrors come from the .torrent. Only matters while
    /// `enable_webseed` is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webseed_allow_internal: Option<bool>,
    /// Open this engine's listening port while it goes out through a SOCKS5
    /// proxy (`socks5_outbound_host`). Absent = yes, as before: the port is
    /// what a forwarded port seeds through. `false` binds nothing for incoming
    /// peers behind the proxy (TCP, uTP, PROXY v2); `/health` does not count
    /// that engine's missing listener as a fault.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen_when_proxied: Option<bool>,
    /// Announce to `udp://` trackers (BEP 15). Absent means yes: a tracker a
    /// torrent lists is one it expects to hear from. An Option rather than a
    /// bool with a serde default, because a missing `[race]`/`[hoard]` table
    /// is built by `Default`, which would have said no.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enable_udp_trackers: Option<bool>,
    /// Local Service Discovery (BEP 14). Absent means the role's default
    /// (`lsd_on`), not false: an Option for the same reason as
    /// `enable_udp_trackers`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enable_lsd: Option<bool>,
    /// Announce seeds by LSD too. Absent means yes (the behaviour so far);
    /// `false` announces only torrents still downloading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lsd_announce_seeds: Option<bool>,
    /// Keep searching the DHT for finished torrents. Absent means yes (the
    /// behaviour so far); `false` searches only for torrents still
    /// downloading, and announces finished ones every 15 minutes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dht_follow_seeds: Option<bool>,
    #[serde(default)]
    pub aio_threads: Option<usize>,
    #[serde(default)]
    pub active_downloads: i64,
    /// qBittorrent's queue: `active_seeds` and `active_limit` are read ONLY
    /// while this is on, as qBittorrent reads `max_active_uploads` /
    /// `max_active_torrents` only under `queueing_enabled`. Off unless set,
    /// and that is the safety of it: 3.x's built-in defaults put
    /// `active_seeds = 50` / `active_limit = 100` on [race], and a file that
    /// carries them would otherwise stop all but 50 seeds at the upgrade.
    /// `active_downloads` keeps working without it, as it always has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queueing: Option<bool>,
    /// Seeds allowed to run at once under `queueing`; absent or < 0 = no cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_seeds: Option<i64>,
    /// Torrents (downloads + seeds) allowed to run at once under `queueing`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_limit: Option<i64>,
    /// qBittorrent's "do not count slow torrents in these limits": a running
    /// torrent that has stayed under its threshold for
    /// `slow_torrent_inactive_timer` seconds keeps running but frees its slot
    /// in `active_downloads` / `active_seeds` / `active_limit`, so a release
    /// stuck at 99 % waiting for a seed does not hold one of five slots.
    /// Off unless set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dont_count_slow_torrents: Option<bool>,
    /// KiB/s under which a download is slow. Absent = 2, qBittorrent's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slow_torrent_dl_rate_threshold: Option<i64>,
    /// KiB/s under which a seed is slow. Absent = 2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slow_torrent_ul_rate_threshold: Option<i64>,
    /// Seconds a torrent must stay under its threshold before it stops
    /// counting. Absent = 60.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slow_torrent_inactive_timer: Option<i64>,
    /// Share limits, qBittorrent's: when a seed reaches ANY of them, the
    /// share-limit worker applies `share_limit_action`. Each one absent or
    /// negative = off, which is the default -- Options rather than plain
    /// numbers because a `Default` session would otherwise read as "ratio 0",
    /// and a ratio limit of 0 is reached by every torrent at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_ratio: Option<f64>,
    /// Minutes of seeding, as qBittorrent counts them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_seeding_time: Option<i64>,
    /// Minutes of seeding with nothing uploaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_inactive_seeding_time: Option<i64>,
    /// `stop` (default), `remove` or `remove_with_files`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_limit_action: Option<String>,
    /// Unchoke slots per seeding torrent, read only while `choking` is on.
    /// 0 / absent = 4, negative = unlimited. Live, NOT a dead key.
    #[serde(default)]
    pub max_uploads_per_torrent: i64,
    /// Cap on the peers unchoked across all the engine's seeding torrents,
    /// read only while `choking` is on. 0 = 4, negative (default) = no cap.
    /// Live.
    #[serde(default = "default_max_uploads")]
    pub max_uploads: i64,
    /// Run the choker. Off unless set: it was removed in 2.4.13 after it
    /// churned a hoard's peers into a fraction of their upload, and is back
    /// as an opt-in for an uplink that is the bottleneck. Applied live.
    #[serde(default)]
    pub choking: bool,
    /// Engine-wide upload cap in BYTES per second, the unit the settings
    /// screen has always announced and the one 3.x handed its engine as is.
    /// 0 (or negative) = unlimited. Applied at start and live when the
    /// settings are saved.
    #[serde(default)]
    pub upload_rate_limit: i64,
    /// Engine-wide download cap, bytes/s. 0 = unlimited.
    #[serde(default)]
    pub download_rate_limit: i64,
    /// Seconds a peer may send nothing useful before it is dropped. 0 /
    /// absent = 300, under 120 is raised to 120 (see
    /// `PeerPolicy::set_idle_timeout_secs`). Applied live.
    #[serde(default)]
    pub peer_timeout: u64,
    /// Seconds between the quick resume passes, which save the progress of
    /// the downloads that wrote pieces since their last save. Absent = the
    /// engine's default (60); 0 = off, only the full sweep (300 s) saves.
    /// Read at start.
    #[serde(default)]
    pub resume_fast_secs: Option<u64>,
    /// Peer-wire encryption (MSE/PE): `allow` (default, also when absent:
    /// plaintext first, MSE as the fallback, both accepted), `prefer` (MSE
    /// first, plaintext fallback) or `require` (never plaintext, in either
    /// direction; peers without MSE are turned away). Applied live.
    #[serde(default)]
    pub peer_encryption: String,
    /// Inbound handshakes naming an info_hash this engine does not have, per
    /// source IP per minute, before the source is ignored for ten minutes.
    /// 20 when absent (the default), 0 = no limit. Applied live.
    #[serde(default = "default_max_unknown_infohash_per_ip")]
    pub max_unknown_infohash_per_ip: u32,
    #[serde(default)]
    pub enable_ipv6: bool,
    #[serde(default)]
    pub gluetun_port_forward: bool,
    #[serde(default)]
    pub gluetun_url: String,
    #[serde(default)]
    pub gluetun_api_key: String,
    #[serde(default)]
    pub listen_port_proxy_v2: u16,
    #[serde(default)]
    pub listen_addr_proxy_v2: String,
    #[serde(default)]
    pub proxy_v2_trusted_sources: Vec<String>,
    /// The only sources whose PROXY v2 headers are believed (addresses or CIDR
    /// ranges). Absent: the private ranges plus `proxy_v2_trusted_sources`;
    /// `[]`: none. See `typhon_engine::config::EngineConfig::trusted_proxies`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trusted_proxies: Option<Vec<String>>,
    #[serde(default)]
    pub socks5_outbound_host: String,
    #[serde(default)]
    pub socks5_outbound_port: u16,
    #[serde(default)]
    pub socks5_outbound_user: String,
    #[serde(default)]
    pub socks5_outbound_pass: String,
    /// Proxy URL for this engine's tracker announces and webseed fetches,
    /// when they must go another way than the peers. Empty = the SOCKS5 peer
    /// proxy above (`socks5h://`), or direct when there is none.
    #[serde(default)]
    pub announce_proxy: String,
    /// The address trackers are asked to list for us: BEP 7 `ip=` over HTTP,
    /// the `ip` field over UDP (IPv4 only, BEP 15 has no room for more).
    /// Empty = not sent, the tracker uses the address the announce came from.
    #[serde(default)]
    pub announce_ip: String,
    /// Managed WireGuard (`[network] mode = "wireguard"`): bring a tunnel up
    /// for this engine and pin it there. See `wgtunnel`.
    ///
    /// Kept as written: `Some(false)` is a file saved by the tab when it had
    /// a tick box, with this engine left unticked -- on the default route on
    /// purpose, which `killswitch` reads as `allow_direct`. Absent is an
    /// engine nobody has assigned yet, which the kill switch blocks.
    #[serde(default)]
    pub wireguard_enabled: Option<bool>,
    /// This engine leaves by the host's default route ON PURPOSE: the kill
    /// switch lets it, and says so. Without it, an engine with no tunnel, no
    /// interface and no proxy is blocked in every armed mode.
    #[serde(default)]
    pub allow_direct: bool,
    /// The provider file, by NAME, in `<data_dir>/wireguard`. Never its
    /// contents: the private key stays out of the config tree.
    #[serde(default)]
    pub wireguard_config: String,
    /// Provider id (`wgtunnel::providers`): decides how the port is forwarded.
    #[serde(default)]
    pub wireguard_provider: String,
    /// The port a provider assigned out of band (AirVPN, PIA, Windscribe).
    #[serde(default)]
    pub wireguard_port: u16,
    /// Empty = the provider's own way; "manual", "off" or "natpmp" override it.
    #[serde(default)]
    pub wireguard_port_forward: String,
}

/// `[network]`: how the engines reach the network, as the Network tab saved it.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Network {
    /// DNS servers reached through an externally managed, pinned interface.
    /// A configured interface never falls back to the host resolver.
    #[serde(default)]
    pub interface_dns: std::collections::BTreeMap<String, Vec<std::net::IpAddr>>,
    /// "direct", "wireguard", "gluetun", "socks5" or "proxy_v2". Stored rather
    /// than deduced: WireGuard leaves no trace in [race]/[hoard] for a
    /// deduction to find, so the tab reopened on another mode than the one
    /// picked. Empty (a file from before 4.4) = deduced as before.
    #[serde(default)]
    pub mode: String,
    /// "Network to confirm": written by Hydranos itself when it creates a
    /// config from its template (first start, or the reset to defaults),
    /// because the template chooses no network mode and the mode is then
    /// deduced as "direct". While it is present and the store already holds
    /// torrents, the engines stay off the network (`killswitch::confirm_hold`);
    /// saving the Network tab (`POST /api/network/mode`) removes it.
    ///
    /// Limit, on purpose: only a config Hydranos wrote from its template
    /// carries it. A config restored from a backup or rewritten by hand does
    /// not, and this protection does not cover it.
    #[serde(default)]
    pub mode_unconfirmed: bool,
}

/// The starting template with the "network to confirm" mark added.
///
/// Added when the text is written rather than kept in `configs/default.toml`:
/// that file is also the documented example, and a person copying it by hand
/// should not inherit a mark that blocks their engines.
pub fn with_unconfirmed_mark(template: &str) -> String {
    crate::tomledit::set_toml_table(
        template,
        "network",
        &[("mode_unconfirmed".to_string(), "true".to_string())],
    )
    .unwrap_or_else(|_| template.to_string())
}

/// At startup: the mark on a store that holds no torrent is a new install,
/// with nothing that could leave by the wrong route. It is removed from the
/// file then, so it survives only where it serves -- a config recreated or
/// reset while torrents were already there. Left in place, it blocked every
/// new install from its second start on. Returns whether it was removed.
pub fn clear_unconfirmed_mark_on_empty_store(
    config: &mut Config,
    path: &Path,
    store_has_torrents: bool,
) -> bool {
    if !config.network.mode_unconfirmed || store_has_torrents {
        return false;
    }
    let _writer = crate::cfgfile::lock();
    let Ok(doc) = std::fs::read_to_string(path) else {
        return false;
    };
    let edited = crate::tomledit::delete_toml_key(&doc, "network", "mode_unconfirmed");
    if let Err(e) = crate::cfgfile::write_atomic(path, &edited) {
        tracing::warn!(error = %e, path = %path.display(), "cannot remove [network] mode_unconfirmed from a new install's config");
        return false;
    }
    config.network.mode_unconfirmed = false;
    tracing::info!("new install (no torrent yet): [network] mode_unconfirmed removed");
    true
}

/// The startup step: the mark goes on a store known to be empty, and stays
/// on one that holds torrents or that cannot be read -- unknown is not empty.
pub fn settle_unconfirmed_mark_at_start(config: &mut Config, path: &Path) {
    if !config.network.mode_unconfirmed {
        return;
    }
    let has_torrents = store_has_torrents(&config.daemon.data_dir).unwrap_or_else(|e| {
        tracing::warn!(error = %e, "cannot tell whether the store holds torrents: [network] mode_unconfirmed kept");
        true
    });
    clear_unconfirmed_mark_on_empty_store(config, path, has_torrents);
}

/// Whether the store under `data_dir` holds at least one torrent.
///
/// `Ok(false)` in two cases only: there is no `hydra.db` yet, or it answers
/// with no torrent row. A store that is there and cannot be opened or read
/// (permissions after a PUID change, a WAL a read-only connection cannot
/// replay, damage) is an error: the callers keep the guard shut on it.
pub fn store_has_torrents(data_dir: &str) -> anyhow::Result<bool> {
    let db = Path::new(data_dir).join("hydra.db");
    // Not `exists()`: it says false for a file it may not look at.
    match std::fs::metadata(&db) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
        Ok(_) => {}
    }
    crate::store::Store::open(&db, true)?.has_torrents()
}

impl Session {
    /// A section the file does not have at all: the same defaults as one
    /// that is present but empty.
    pub fn with_defaults() -> Session {
        Session {
            enable_dht: true,
            enable_pex: true,
            enable_webseed: true,
            max_dials_per_sec: default_max_dials_per_sec(),
            max_uploads: default_max_uploads(),
            ..Default::default()
        }
    }

    /// Whether this engine runs Local Service Discovery: `enable_lsd` when
    /// written, else on for race and off for anything else.
    ///
    /// qBittorrent turns LSD on by default, and race is the engine that
    /// downloads, which is what LSD helps: a LAN peer with the same public
    /// torrent serves pieces at LAN speed. A hoard is a seedbox of mostly
    /// private torrents -- LSD never announces those -- that downloads little;
    /// LSD there buys nothing, so it stays off unless asked for. A file from
    /// before LSD existed keeps that same split: hoard is unchanged, and race
    /// only starts announcing its active public torrents, at most one
    /// datagram a second on the LAN (`lsd::MAX_MESSAGES_PER_ROUND`).
    pub fn lsd_on(&self, role: &str) -> bool {
        self.enable_lsd.unwrap_or(role == "race")
    }

    /// How many file descriptors the engine's disk pool keeps open.
    ///
    /// 3.x derives it from aio_threads when set; the fallback matches the
    /// engine's own default so an unset config behaves identically.
    pub fn file_pool_size(&self) -> usize {
        self.aio_threads.unwrap_or(256)
    }

    /// `(upload, download)` caps as the engine takes them: bytes/s, a
    /// negative value read as 0 (unlimited).
    pub fn rate_caps(&self) -> (u64, u64) {
        (
            self.upload_rate_limit.max(0) as u64,
            self.download_rate_limit.max(0) as u64,
        )
    }
}

/// The race drain: it deletes payload when the disk fills, so every field here
/// is read rather than assumed.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Agent {
    #[serde(default)]
    pub name: String,
    /// Empty means "started here". Present means "reached over the network",
    /// and then everything below is ignored: the engine's settings live on the
    /// far side.
    #[serde(default)]
    pub addr: String,
    /// `token` and `tls_ca` belonged to the 3.x agent channel and are read by
    /// nothing; they stay typed so a rollback finds them, and `deadkeys`
    /// warns about them at startup.
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub tls_ca: String,
    /// "race" or "hoard". Required for a local entry, and deliberately so: an
    /// entry that merely forgot its `addr` would otherwise be started here,
    /// turning a remote node into a local one without a word.
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub engine_id: String,
    /// A SPARSE override of the role profile, not a whole configuration. The
    /// entry holds what is true of this engine -- its port, its interface --
    /// and nothing else; everything shared comes from [race] or [hoard], where
    /// a change is made once.
    #[serde(default)]
    pub session: toml::value::Table,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RaceDrain {
    #[serde(default)]
    pub enabled: bool,
    /// Refuse a race that does not fit the volume's projected free space. On
    /// when the file says nothing: admitting it would leave the drain to make
    /// room by deleting what is already there.
    #[serde(default = "default_true")]
    pub add_block_enabled: bool,
    #[serde(default)]
    pub check_interval_seconds: i64,
    #[serde(default)]
    pub high_watermark_pct: i64,
    #[serde(default)]
    pub low_watermark_pct: i64,
    #[serde(default)]
    pub reserve_free_gb: i64,
}

impl Default for RaceDrain {
    fn default() -> Self {
        Self {
            enabled: false,
            add_block_enabled: true,
            check_interval_seconds: 0,
            high_watermark_pct: 0,
            low_watermark_pct: 0,
            reserve_free_gb: 0,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct VpnSpeedtest {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub iperf3_server: String,
    /// Absent = 5201, iperf3's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iperf3_port: Option<u16>,
    /// Seconds between two automatic tests; absent or 0 = only "Run now".
    /// Never under 300: each test saturates the line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_secs: Option<u64>,
    /// Seconds per direction, 1-60. Absent = 10.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<u64>,
}

/// Per-tracker client identity override.
///
/// The field names are capitalised because that is what the Go structure
/// serialises to: it has no json tags, so encoding/json used the exported Go
/// field names as-is. Renaming them here to something more idiomatic would be
/// an invisible break for every client that already parses this endpoint.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Auth {
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password_hash: String,
}

/// `[mcp]`: what the agent endpoint may do.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Mcp {
    /// List and allow the tools that cannot be undone: removing torrents,
    /// with or without their data. Off by default, and OFF means the tools are
    /// not even shown to the agent -- one it cannot see is one it cannot pick
    /// by mistake.
    #[serde(default)]
    pub allow_destructive: bool,
    /// Folders, besides `[daemon] data_dir`, the agent endpoint may read a
    /// `.torrent` from (`add_torrent`'s `torrent_path`). Empty by default.
    ///
    /// Written in this file by hand only: no route of the API changes it, so
    /// a caller of the API cannot widen what it may read.
    #[serde(default)]
    pub torrent_roots: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Dedup {
    /// Link an incoming torrent onto payload we already hold.
    ///
    /// ON by default, which is the deliberate choice. A hardlink destroys
    /// nothing: it adds a directory entry pointing at an inode that is already
    /// there, touching no existing file. The behaviour it replaces is
    /// downloading bytes we are already storing -- so leaving this off to be
    /// "safe" spends bandwidth and disk to avoid writing a directory entry.
    ///
    /// There is deliberately no third "just tell me about it" setting. The
    /// duplicates come from automatic imports -- an *arr, autobrr, a batch
    /// ingest -- and none of those has anyone in front of a screen, so a queue
    /// of offers nobody reads is dead weight that still has to be maintained.
    #[serde(default = "dedup_default_enabled")]
    pub enabled: bool,
    /// `hardlink` (the default) or `reflink`: how the held files are made to
    /// appear under the new torrent's names. Reflink gives each torrent its
    /// own file sharing the blocks; where the filesystem cannot clone, the
    /// torrent downloads instead. See `dedup::Method`.
    #[serde(default)]
    pub method: crate::dedup::Method,
    /// An incoming torrent naming files another torrent holds with other
    /// bytes: `isolate` (a folder of its own, identical files hardlinked in),
    /// `refuse`, or `legacy` (share the path and let the recheck overwrite,
    /// as every version before 4.4 did). See `pathclaim.rs`.
    #[serde(default)]
    pub path_collision: crate::pathclaim::Mode,
}

/// A list of strings, or one string read as a list of one.
fn one_or_many<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(String),
        Many(Vec<String>),
    }
    Ok(match OneOrMany::deserialize(d)? {
        OneOrMany::One(s) => vec![s],
        OneOrMany::Many(v) => v,
    })
}

fn dedup_default_enabled() -> bool {
    true
}

impl Default for Dedup {
    fn default() -> Self {
        Self {
            enabled: dedup_default_enabled(),
            method: Default::default(),
            path_collision: Default::default(),
        }
    }
}

/// Unknown info_hash handshakes one source IP may send per minute before it
/// is ignored for ten minutes, when the config does not say.
fn default_max_unknown_infohash_per_ip() -> u32 {
    20
}

fn default_max_uploads() -> i64 {
    -1
}

fn default_true() -> bool {
    true
}

fn default_max_dials_per_sec() -> f64 {
    50.0
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Config {
    #[serde(default)]
    pub daemon: Daemon,

    /// Every node of the fleet, local and remote alike.
    ///
    /// An entry with an `addr` is reached over the network and its engine is
    /// configured on the far side. An entry without one runs HERE: this
    /// process starts that engine itself. That is what "one agent, one engine"
    /// means -- a node hosts an arbitrary set of engines, each able to sit on
    /// its own tunnel, rather than exactly a race and a hoard.
    #[serde(default)]
    pub agent: Vec<Agent>,

    /// The engines this node hosts, under the name that says what they are.
    ///
    /// `[[agent]]` meant two different things at once -- an engine started here
    /// and a machine reached over the network -- which is why nobody could say
    /// what either word meant. A node is now a whole Hydra, held in the store,
    /// and an engine is a session inside one; this block is only ever the
    /// latter.
    ///
    /// `[[agent]]` is still read, and read FIRST, so an existing file keeps
    /// working and a rollback finds what it left behind. Same id in both means
    /// `[[engine]]` wins: it is the newer spelling, so it is the deliberate one.
    #[serde(default)]
    pub engine: Vec<Agent>,

    #[serde(default)]
    pub auth: Auth,

    /// Recognising payload we already hold when a torrent is added.
    #[serde(default)]
    pub dedup: Dedup,

    /// Ask the network to forward the listen port, by NAT-PMP or UPnP.
    ///
    /// On by default, as every other client has it: a user who is not
    /// reachable uploads to nobody, and most of them have no idea that is what
    /// is happening. It only ever ADDS a mapping -- the listen port itself is
    /// never changed, because the tracker has already been told which port we
    /// are on. Turn it off if the forward is configured by hand.
    #[serde(default = "default_true")]
    pub auto_port_forward: bool,

    /// tracker host -> "v4" | "v6" | ...
    #[serde(default)]
    pub announce_ip_modes: BTreeMap<String, String>,
    /// Trackers whose faults the operator has seen and accepted.
    ///
    /// A badge that is always lit is not a badge. This node points 107k torrents
    /// at an archive.org it cannot reach and 6k at a gemini that refuses it:
    /// without a way to say "I know", the Trackers tab would be red forever and
    /// the day a working tracker breaks it would say nothing new.
    #[serde(default)]
    pub announce_muted: BTreeMap<String, String>,

    /// tracker host -> hours this tracker requires a torrent to be seeded.
    ///
    /// The OBLIGATION, and it belongs to the tracker because it is the
    /// tracker's rule -- not an operator preference and not a property of a
    /// category. A category says what to DO with a torrent; this says what may
    /// not be done to it yet.
    ///
    /// Empty means no obligation is declared, and the drain then treats the
    /// torrent as protected rather than free: an unknown rule is not the same
    /// as no rule, and guessing wrong costs a hit-and-run.
    #[serde(default)]
    pub announce_min_seed_hours: BTreeMap<String, String>,

    /// tracker host -> hidden from the Trackers tab.
    ///
    /// Listing a tracker because the CATALOGUE names it turned 15 rows into 91
    /// on this node: every public tracker baked into a stray .torrent gets one,
    /// most of them holding a single torrent. Hiding is a VIEW decision and
    /// nothing else -- a hidden tracker is still announced to, still counted,
    /// and still surfaces on the tab when it needs action. Saying "I know, stop
    /// telling me" is what announce_muted is for, and the two must not be
    /// confused: one declutters, the other silences.
    #[serde(default)]
    pub announce_hidden: BTreeMap<String, String>,

    /// tracker host -> passkey substituted into the announce URL.
    #[serde(default)]
    pub announce_passkeys: BTreeMap<String, String>,

    /// A passkey on an `http://` or `udp://` tracker: "warn" (default, one log line
    /// per tracker host, the announce goes out unchanged), "allow" (silent) or
    /// "refuse" (no announce, shown as a tracker error).
    #[serde(default)]
    pub announce_cleartext_passkey: String,

    /// `true`: no announce, scrape or magnet lookup goes to a tracker whose URL
    /// writes a loopback, private or link-local address (or `localhost`). On
    /// when absent; `false` lets a tracker on the LAN announce.
    #[serde(default = "default_true")]
    pub tracker_refuse_internal: bool,

    /// Which tracker tiers a hoard announces to: "auto" (default, every tier
    /// for a public torrent, the first that answers for a private one),
    /// "all" or "first". A race announces to every tracker regardless.
    #[serde(default)]
    pub announce_tiers: String,

    #[serde(default)]
    pub vpn_speedtest: VpnSpeedtest,

    #[serde(default = "Session::with_defaults")]
    pub race: Session,

    #[serde(default = "Session::with_defaults")]
    pub hoard: Session,

    #[serde(default)]
    pub race_drain: RaceDrain,

    #[serde(default)]
    pub network: Network,

    /// The daemon's own SOCKS5 proxy (`egress`).
    #[serde(default)]
    pub proxy: Proxy,

    /// The agent endpoint, `/mcp`.
    #[serde(default)]
    pub mcp: Mcp,

    /// Every section not yet typed, preserved so nothing is lost on rewrite.
    #[serde(flatten)]
    pub rest: BTreeMap<String, toml::Value>,
}

impl Config {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| anyhow::anyhow!("reading {}: {}", path.display(), e))?;
        let cfg: Config = toml::from_str(&text)
            .map_err(|e| anyhow::anyhow!("parsing {}: {}", path.display(), e))?;
        cfg.check()
            .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
        for (name, s) in [("race", &cfg.race), ("hoard", &cfg.hoard)] {
            if s.max_uploads >= 0 && !s.choking {
                tracing::warn!(
                    "[{name}] max_uploads is set but the choker is off: it has no effect (set choking = true to use it)"
                );
            }
        }
        Ok(cfg)
    }

    /// Why the daemon does not start on this config although it parses. Asked
    /// when the file is loaded, and before a route writes one: what the start
    /// refuses must not get into the file.
    pub fn check(&self) -> Result<(), String> {
        crate::interface_dns::validate(&self.network.interface_dns)?;
        if self.daemon.memory_alert_mb < 0 {
            return Err(format!(
                "[daemon] memory_alert_mb = {} is negative; use 0 to turn the memory alert off, or a ceiling in MiB",
                self.daemon.memory_alert_mb
            ));
        }
        if let Some(e) = self.daemon.recheck_limits_error() {
            return Err(e);
        }
        if let Some(e) = self.daemon.read_cache_error() {
            return Err(e);
        }
        self.daemon.node_trusted_networks()?;
        for engine in self.local_engines_as_written() {
            if let Some(list) = &engine.session.trusted_proxies {
                typhon_engine::peer::proxy_protocol::parse_trusted_proxies(list)
                    .map_err(|e| format!("engine {:?}: {e}", engine.id))?;
            }
        }
        Ok(())
    }
}

/// The placeholder shipped in configs/default.toml.
///
/// Published in the repository, so an install that kept it has a key that
/// every reader of the source already knows.
pub const PLACEHOLDER_API_KEY: &str = "change-me-in-production";

/// Whether a configured key may open the API: set, and not the published
/// placeholder. Every door that compares a key asks this first, so an install
/// whose config could not be rewritten at boot (`ensure_api_key` keeps the old
/// value then) does not accept the one string the whole repository knows.
pub fn api_key_usable(key: &str) -> bool {
    !key.is_empty() && key != PLACEHOLDER_API_KEY
}

/// What the log says, once, while the configured key is the placeholder.
pub fn warn_placeholder_key_refused() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::error!(
            "[daemon] api_key is the published placeholder, so it is refused as a key:              set a key of your own in the config file (for example `head -c 24 /dev/urandom | \
             xxd -p -c 48`), make the file writable so a generated one can be stored, and restart"
        );
    });
}

/// A key no one else can guess: 24 bytes of system entropy, hex encoded.
///
/// Same shape and same source as `install.sh` uses when it enrols a node
/// (`head -c 24 /dev/urandom`), so a key looks the same whichever path made it.
pub(crate) fn fresh_api_key() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 24];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    typhon_engine::torrent::hex_encode_bytes(&bytes)
}

/// Give this instance an API key of its own before it serves anything.
///
/// 3.x generated one on first boot and persisted it; the port dropped that
/// step while keeping a template that ships `api_key = ""`. The result was an
/// install whose expected key was the empty string -- and `authorised` matched
/// it against a caller who sent no key at all, so the whole API answered
/// unauthenticated. `authorised` now fails closed on an empty key, which makes
/// generating one here the thing that keeps a fresh install usable.
///
/// The placeholder is treated as absent for the same reason: it is a published
/// constant, not a secret.
///
/// Written back to the TOML so it survives a restart and so a headless
/// operator can read it out of the file. If the file cannot be written the old
/// value is kept rather than replaced by a key that would change at every
/// boot -- an instance whose key rotates behind the operator's back is worse
/// than one still carrying the placeholder, and the warning says so.
///
/// Returns whether a key was generated, so the caller can log it once.
pub fn ensure_api_key(config: &mut Config, path: &Path) -> bool {
    let current = config.daemon.api_key.as_str();
    let placeholder = current == PLACEHOLDER_API_KEY;
    if !current.is_empty() && !placeholder {
        return false;
    }

    let key = fresh_api_key();
    let _writer = crate::cfgfile::lock();
    let Ok(doc) = std::fs::read_to_string(path) else {
        tracing::error!(
            path = %path.display(),
            "cannot read the config to store a generated API key; the API stays closed"
        );
        return false;
    };
    let quoted = crate::tomledit::quote_toml_key(&key);
    let edited = match crate::tomledit::set_toml_value(&doc, "daemon", "api_key", &quoted) {
        Ok(edited) => edited,
        Err(e) => {
            tracing::error!(error = %e, "cannot set daemon.api_key; the API stays closed");
            return false;
        }
    };
    if let Err(e) = crate::cfgfile::write_atomic(path, &edited) {
        tracing::error!(
            error = %e,
            path = %path.display(),
            "cannot persist a generated API key; the API stays closed"
        );
        return false;
    }

    config.daemon.api_key = key;
    if placeholder {
        tracing::warn!(
            path = %path.display(),
            "the configured API key was the published placeholder and has been replaced by a \
             generated one -- clients configured with the old value must be updated; the new \
             key is in the config file, or from POST /api/login with the admin account"
        );
    } else {
        tracing::warn!(
            path = %path.display(),
            "no API key was configured; a new one has been generated and written to the config"
        );
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_tmp(name: &str, body: &str) -> std::path::PathBuf {
        let path =
            std::env::temp_dir().join(format!("hydra-cfgtest-{name}-{}.toml", std::process::id()));
        std::fs::write(&path, body).unwrap();
        path
    }

    /// A section that does not name `max_unknown_infohash_per_ip` limits the
    /// sources that guess info_hashes; an explicit 0 still turns it off.
    #[test]
    fn the_unknown_infohash_limit_is_20_unless_the_config_says_otherwise() {
        let absent: Session = toml::from_str("").unwrap();
        assert_eq!(absent.max_unknown_infohash_per_ip, 20);
        let off: Session = toml::from_str("max_unknown_infohash_per_ip = 0\n").unwrap();
        assert_eq!(off.max_unknown_infohash_per_ip, 0);
        let set: Session = toml::from_str("max_unknown_infohash_per_ip = 7\n").unwrap();
        assert_eq!(set.max_unknown_infohash_per_ip, 7);
    }

    /// The shipped template has `api_key = ""`. Booting on it used to leave the
    /// expected key empty, which `authorised` matched against a caller sending
    /// no key at all -- the whole API, unauthenticated, on a fresh install.
    #[test]
    fn a_fresh_install_generates_and_persists_a_key() {
        let path = write_tmp(
            "fresh",
            "[daemon]\napi_key = \"\"\ndata_dir = \"/config\"\n",
        );
        let mut cfg = Config::load(&path).unwrap();
        assert!(
            ensure_api_key(&mut cfg, &path),
            "an empty key must be filled"
        );
        assert_eq!(cfg.daemon.api_key.len(), 48, "24 random bytes, hex encoded");

        // Persisted, not just in memory: a key that lived only in this process
        // would change at every restart and lock every client out.
        let reloaded = Config::load(&path).unwrap();
        assert_eq!(reloaded.daemon.api_key, cfg.daemon.api_key);
        std::fs::remove_file(&path).ok();
    }

    /// An upgrade keeps the old config file, which has a [race]/[hoard]
    /// section but no `max_dials_per_sec`. serde must fill 50, not 0, or the
    /// upgraded install keeps dialing a whole peer list at once; an explicit 0
    /// still means the historical "unlimited".
    #[test]
    fn a_missing_dial_cap_defaults_to_50_and_explicit_zero_stays_unlimited() {
        let upgraded: Session = toml::from_str("max_connections = 4000\n").unwrap();
        assert_eq!(
            upgraded.max_dials_per_sec, 50.0,
            "absent key must bound to 50"
        );
        let explicit: Session = toml::from_str("max_dials_per_sec = 0.0\n").unwrap();
        assert_eq!(
            explicit.max_dials_per_sec, 0.0,
            "explicit 0 keeps unlimited"
        );
    }

    /// A file with no [race]/[hoard] section at all goes through
    /// `Session::with_defaults`, not serde's field defaults: it must bound too.
    #[test]
    fn a_missing_engine_section_defaults_the_dial_cap_to_50() {
        let cfg: Config = toml::from_str("").unwrap();
        assert_eq!(
            cfg.race.max_dials_per_sec, 50.0,
            "absent [race] must bound to 50"
        );
        assert_eq!(
            cfg.hoard.max_dials_per_sec, 50.0,
            "absent [hoard] must bound to 50"
        );
    }

    /// `trusted_proxies`: addresses and ranges load; one that is neither stops
    /// the load and is named, in a role section and in an extra engine alike.
    #[test]
    fn trusted_proxies_is_checked_when_the_config_loads() {
        let ok = Config::load(&write_tmp(
            "tp-ok",
            "[race]\ntrusted_proxies = [\"192.0.2.1\", \"198.51.100.0/24\", \"2001:db8::/32\"]\n\
             [hoard]\ntrusted_proxies = []\n",
        ))
        .unwrap();
        assert_eq!(ok.race.trusted_proxies.as_ref().unwrap().len(), 3);
        assert_eq!(ok.hoard.trusted_proxies, Some(vec![]));
        let absent = Config::load(&write_tmp("tp-absent", "[race]\nlisten_port = 1\n")).unwrap();
        assert_eq!(absent.race.trusted_proxies, None);
        for bad in [
            "[race]\ntrusted_proxies = [\"not-an-ip\"]\n",
            "[hoard]\ntrusted_proxies = [\"192.0.2.0/33\"]\n",
            "[[engine]]\nname = \"vpn7\"\nrole = \"race\"\n[engine.session]\ntrusted_proxies = [\"192.0.2.0/x\"]\n",
        ] {
            let err = Config::load(&write_tmp("tp-bad", bad))
                .unwrap_err()
                .to_string();
            assert!(err.contains("trusted_proxies"), "{bad}: {err}");
        }
    }

    /// `read_cache_mb`: absent is 256 MiB, 0 is no cache, anything out of
    /// 0 to 65536 is refused at startup with the key and the range.
    #[test]
    fn read_cache_mb_is_bounded_and_defaults_to_256() {
        let absent = Config::load(&write_tmp("rc-absent", "[daemon]\n")).unwrap();
        assert_eq!(absent.daemon.read_cache_bytes(), 256 << 20);
        let off = Config::load(&write_tmp("rc-off", "[daemon]\nread_cache_mb = 0\n")).unwrap();
        assert_eq!(off.daemon.read_cache_bytes(), 0);
        let set = Config::load(&write_tmp("rc-set", "[daemon]\nread_cache_mb = 1024\n")).unwrap();
        assert_eq!(set.daemon.read_cache_bytes(), 1 << 30);
        for bad in ["read_cache_mb = -1", "read_cache_mb = 65537"] {
            let err = Config::load(&write_tmp("rc-bad", &format!("[daemon]\n{bad}\n")))
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("read_cache_mb") && err.contains("0 to 65536"),
                "{bad}: {err}"
            );
        }
    }

    /// The recheck limits: absent is the default, a value in range is kept
    /// (0 for the two per-disk ones: by the kind of disk), anything else is
    /// refused at startup with the key and the range in the message.
    #[test]
    fn a_recheck_limit_out_of_range_is_refused() {
        let absent = Config::load(&write_tmp("rl-absent", "[daemon]\n")).unwrap();
        assert_eq!(absent.daemon.recheck_per_disk, None);
        let set = Config::load(&write_tmp(
            "rl-set",
            "[daemon]\nrecheck_torrents = 8\nrecheck_per_disk = 2\nrecheck_pieces = 16\n",
        ))
        .unwrap();
        assert_eq!(
            set.daemon.recheck_limits().map(|(_, v)| v),
            [Some(8), Some(2), Some(16)]
        );
        let auto = Config::load(&write_tmp(
            "rl-auto",
            "[daemon]\nrecheck_torrents = 0\nrecheck_per_disk = 0\nrecheck_pieces = 0\n",
        ));
        assert!(auto.is_ok(), "0 = no cap, or by the kind of disk: {auto:?}");
        for (bad, range) in [
            ("recheck_torrents = -1", "0 to 64"),
            ("recheck_pieces = 65", "0 to 64"),
            ("recheck_per_disk = -1", "0 to 64"),
        ] {
            let err = Config::load(&write_tmp("rl-bad", &format!("[daemon]\n{bad}\n")))
                .unwrap_err()
                .to_string();
            let key = bad.split(' ').next().unwrap();
            assert!(err.contains(key) && err.contains(range), "{bad}: {err}");
        }
    }

    /// `memory_alert_mb`: absent and 0 are both "off", a positive value is the
    /// ceiling, and a negative one is a mistake the load says so about -- a
    /// silent "off" would leave the operator believing they are watched.
    #[test]
    fn the_memory_alert_is_off_by_default_and_a_negative_value_is_refused() {
        let absent = Config::load(&write_tmp("mem-absent", "[daemon]\n")).unwrap();
        assert_eq!(absent.daemon.memory_alert_bytes(), 0);
        let zero = Config::load(&write_tmp("mem-zero", "[daemon]\nmemory_alert_mb = 0\n")).unwrap();
        assert_eq!(zero.daemon.memory_alert_bytes(), 0);
        let set =
            Config::load(&write_tmp("mem-set", "[daemon]\nmemory_alert_mb = 2048\n")).unwrap();
        assert_eq!(set.daemon.memory_alert_bytes(), 2048 << 20);
        let err = Config::load(&write_tmp("mem-neg", "[daemon]\nmemory_alert_mb = -1\n"))
            .expect_err("a negative ceiling must be refused")
            .to_string();
        assert!(
            err.contains("memory_alert_mb") && err.contains("-1"),
            "{err}"
        );
    }

    /// `node_trusted_networks`: empty by default, addresses and CIDRs are read,
    /// and an entry that is neither stops the load with the setting's name.
    #[test]
    fn node_trusted_networks_default_empty_and_a_bad_entry_is_refused() {
        let absent = Config::load(&write_tmp("ntn-absent", "[daemon]\n")).unwrap();
        assert!(absent.daemon.node_trusted_networks().unwrap().is_empty());
        let ok = Config::load(&write_tmp(
            "ntn-ok",
            "[daemon]\nnode_trusted_networks = [\"198.51.100.0/24\", \"2001:db8::/32\", \"192.0.2.9\"]\n",
        ))
        .unwrap();
        assert_eq!(ok.daemon.node_trusted_networks().unwrap().len(), 3);
        let err = Config::load(&write_tmp(
            "ntn-bad",
            "[daemon]\nnode_trusted_networks = [\"198.51.100.0/24\", \"lan\"]\n",
        ))
        .expect_err("a network that cannot be read must stop the start")
        .to_string();
        assert!(
            err.contains("node_trusted_networks") && err.contains("lan"),
            "{err}"
        );
    }

    /// The placeholder is published in this repository, so it is not a secret.
    #[test]
    fn the_published_placeholder_is_replaced() {
        let path = write_tmp(
            "placeholder",
            &format!("[daemon]\napi_key = \"{PLACEHOLDER_API_KEY}\"\n"),
        );
        let mut cfg = Config::load(&path).unwrap();
        assert!(ensure_api_key(&mut cfg, &path));
        assert_ne!(cfg.daemon.api_key, PLACEHOLDER_API_KEY);
        std::fs::remove_file(&path).ok();
    }

    /// An operator's own key is never touched: rotating it behind their back
    /// would break every client on a restart they did not ask for.
    #[test]
    fn a_configured_key_is_left_alone() {
        let path = write_tmp("configured", "[daemon]\napi_key = \"mine\"\n");
        let mut cfg = Config::load(&path).unwrap();
        assert!(!ensure_api_key(&mut cfg, &path), "nothing to generate");
        assert_eq!(cfg.daemon.api_key, "mine");
        std::fs::remove_file(&path).ok();
    }

    /// Two instances must not come up with the same key.
    #[test]
    fn generated_keys_differ() {
        assert_ne!(fresh_api_key(), fresh_api_key());
    }

    // The capitalised field names are the contract, so a test pins them: this
    // is the kind of detail that breaks the *arr stack silently rather than
    // loudly, and a rename would otherwise pass every other check.

    #[test]
    fn reads_the_announce_sections_of_a_production_config() {
        let toml_text = r#"
[daemon]
api_host = "0.0.0.0"
api_port = 8199
api_key = "secret"

[announce_ip_modes]
"gemini-tracker.org" = "v4"
"#;
        let cfg: Config = toml::from_str(toml_text).unwrap();
        assert_eq!(cfg.daemon.api_port, 8199);
        assert_eq!(cfg.announce_ip_modes["gemini-tracker.org"], "v4");
    }
}

/// One engine this node runs.
#[derive(Debug, Clone)]
pub struct LocalEngine {
    pub id: String,
    pub role: String,
    pub session: Session,
}

impl Config {
    /// The fleet profile for a role.
    pub fn profile_for_role(&self, role: &str) -> Option<&Session> {
        match role {
            "race" => Some(&self.race),
            "hoard" => Some(&self.hoard),
            _ => None,
        }
    }

    /// Every engine this process starts.
    ///
    /// `[race]` and `[hoard]` first, because that is what every install has,
    /// then the `[[agent]]` entries that run here. Additive on purpose: the
    /// older `[[engine]]` blocks REPLACED the two sections the moment one
    /// existed, a rule nothing stated and which silently disabled half a
    /// config. An entry whose id matches one already resolved replaces that
    /// one rather than colliding with it, so a node can override its own race
    /// engine without restating the rest.
    pub fn local_engines(&self) -> Vec<LocalEngine> {
        let mut out = self.local_engines_as_written();
        // A tunnelled engine is pinned to its device and, for a provider that
        // hands the port out by hand, listens there. Before the port check
        // below, so a typed-in port that collides is caught like any other.
        // I2P is a per-engine network, independent of the node's VPN mode.
        for engine in &mut out {
            if !engine.session.i2p_sam.trim().is_empty() {
                let s = &mut engine.session;
                s.wireguard_enabled = Some(false);
                s.wireguard_config.clear();
                s.bind_interface.clear();
                s.socks5_outbound_host.clear();
                s.announce_proxy.clear();
                s.listen_port_proxy_v2 = 0;
                s.gluetun_port_forward = false;
                s.allow_direct = false;
                s.enable_dht = false;
                s.enable_pex = false;
                s.enable_lsd = Some(false);
                s.enable_webseed = false;
            }
        }
        crate::wgtunnel::apply(crate::netmode::current(self), &mut out);
        // A port nobody wrote, or one another engine already has, is given a
        // free one: 4.3 listened on port 0 (a random port no tracker was told
        // about) for a section without `listen_port`, and an extra engine
        // without its own took its role's port and failed to bind it.
        let mut used: std::collections::HashSet<u16> = std::collections::HashSet::new();
        for e in out.iter_mut() {
            let want = if e.session.listen_port != 0 {
                e.session.listen_port
            } else if e.role == "hoard" {
                16172
            } else {
                16171
            };
            let mut port = want;
            while used.contains(&port) {
                port = port.wrapping_add(1).max(1024);
            }
            if port != e.session.listen_port {
                tracing::warn!(engine = %e.id, written = e.session.listen_port, port, "listen_port missing or taken: using a free one");
                e.session.listen_port = port;
            }
            used.insert(port);
        }
        out
    }

    /// Read one folder from the live config without rebuilding engine sessions.
    /// Later local engine blocks win, like `local_engines_as_written`.
    pub fn engine_default_save_path(&self, id: &str) -> &str {
        for entry in self.agent.iter().chain(self.engine.iter()).rev() {
            let entry_id = if entry.engine_id.trim().is_empty() {
                entry.name.trim()
            } else {
                entry.engine_id.trim()
            };
            if entry_id != id || !entry.addr.trim().is_empty() {
                continue;
            }
            let Some(profile) = self.profile_for_role(entry.role.trim()) else {
                continue;
            };
            return entry
                .session
                .get("default_save_path")
                .and_then(toml::Value::as_str)
                .unwrap_or_else(|| {
                    if id == "race" || id == "hoard" {
                        profile.default_save_path.as_str()
                    } else {
                        ""
                    }
                });
        }
        self.profile_for_role(id)
            .map(|p| p.default_save_path.as_str())
            .unwrap_or_default()
    }

    fn local_engines_as_written(&self) -> Vec<LocalEngine> {
        let mut out = vec![
            LocalEngine {
                id: "race".into(),
                role: "race".into(),
                session: self.race.clone(),
            },
            LocalEngine {
                id: "hoard".into(),
                role: "hoard".into(),
                session: self.hoard.clone(),
            },
        ];

        for agent in self.agent.iter().chain(self.engine.iter()) {
            // An addr means the engine lives elsewhere. A missing role means we
            // do not know what it is, and guessing would start a remote node's
            // engine here.
            if !agent.addr.trim().is_empty() || agent.role.trim().is_empty() {
                continue;
            }
            let Some(profile) = self.profile_for_role(agent.role.trim()) else {
                tracing::warn!(
                    agent = %agent.name,
                    role = %agent.role,
                    "unknown role: this agent starts no engine"
                );
                continue;
            };
            let id = agent.local_id().to_string();
            if id.is_empty() {
                tracing::warn!("a local agent has neither engine_id nor name: skipped");
                continue;
            }
            let (mut session, unreadable) = merge_session(profile, &agent.session);
            for key in &unreadable {
                warn_unreadable_key(&id, key);
            }
            // What the block says, a value that cannot be read counting as
            // one that is not there.
            let says =
                |key: &str| agent.session.contains_key(key) && !unreadable.iter().any(|k| k == key);
            // A folder belongs to one engine, not to its race/hoard role.
            // Never send an unconfigured extra engine to the profile's data.
            if id != "race" && id != "hoard" && !says("default_save_path") {
                session.default_save_path.clear();
            }
            // An extra engine inherits its role's way OUT -- the SOCKS5 proxy,
            // the announce proxy -- which any number of engines can share, as
            // 3.x had it. Not the two things that exist once per host: the
            // PROXY v2 listen port (a second bind fails) and the gluetun
            // forwarded port (one port, one engine). Those it gets only by
            // naming them in its own session. A block that REPLACES race or
            // hoard is that engine, not an extra one, and keeps both.
            let extra = id != "race" && id != "hoard";
            if extra && !says("listen_port_proxy_v2") {
                session.listen_port_proxy_v2 = 0;
            }
            if extra && !says("gluetun_port_forward") {
                session.gluetun_port_forward = false;
            }
            // Nor its role's WireGuard tunnel: two engines on one tunnel leave
            // by one address with one forwarded port, which is what a tunnel
            // per engine exists to avoid -- and both would claim one device.
            if extra && !says("wireguard_enabled") {
                session.wireguard_enabled = None;
            }
            // Nor its role's "direct on purpose": an engine added later is
            // unassigned until someone says where it goes, and the kill
            // switch blocks it meanwhile.
            if extra && !says("allow_direct") {
                session.allow_direct = false;
            }
            let engine = LocalEngine {
                id: id.clone(),
                role: agent.role.trim().to_string(),
                session,
            };
            match out.iter().position(|e| e.id == id) {
                Some(i) => out[i] = engine,
                None => out.push(engine),
            }
        }
        out
    }

    /// The keys of the local engines' own blocks whose value has the wrong
    /// type, each said with its engine: `engine "vpn7": peer_timeout`.
    pub fn unreadable_engine_keys(&self) -> Vec<String> {
        self.agent
            .iter()
            .chain(self.engine.iter())
            .filter(|a| a.addr.trim().is_empty())
            .filter_map(|a| Some((a, self.profile_for_role(a.role.trim())?)))
            .flat_map(|(a, profile)| {
                merge_session(profile, &a.session)
                    .1
                    .into_iter()
                    .map(move |key| format!("engine {:?}: {key}", a.local_id()))
            })
            .collect()
    }

    /// The keys that leave engine `id` with [`NO_WAY_OUT`]; none for an engine
    /// whose way out can be read.
    pub fn unreadable_way_out(&self, id: &str) -> Vec<String> {
        self.agent
            .iter()
            .chain(self.engine.iter())
            .filter(|a| a.addr.trim().is_empty() && a.local_id() == id)
            .filter_map(|a| {
                Some(merge_session(
                    self.profile_for_role(a.role.trim())?,
                    &a.session,
                ))
            })
            .filter(|(s, _)| s.bind_interface == NO_WAY_OUT)
            .flat_map(|(_, unreadable)| unreadable)
            .filter(|k| WAY_OUT_KEYS.contains(&k.as_str()))
            .collect()
    }
}

/// Remove `key` from the own block of engine `id`, for a save that did not
/// choose a way out for this engine. While that way cannot be read the block
/// stays whole: without the unreadable key the engine would leave by its
/// role's way or by the default route, and the others go with it.
pub fn drop_engine_key(doc: &str, id: &str, key: &str) -> String {
    if toml::from_str::<Config>(doc).is_ok_and(|c| !c.unreadable_way_out(id).is_empty()) {
        return doc.to_string();
    }
    crate::tomledit::delete_agent_session_key(doc, id, key).unwrap_or_else(|| doc.to_string())
}

impl Agent {
    /// The id its engine has when it runs here.
    fn local_id(&self) -> &str {
        match self.engine_id.trim() {
            "" => self.name.trim(),
            id => id,
        }
    }
}

/// The interface given to an engine whose way out cannot be read. No interface
/// can have this name (the kernel allows no `/` in one, and it is short enough
/// not to be cut), so every socket pinned to it fails: the engine reaches
/// nobody, whatever the kill switch says.
pub const NO_WAY_OUT: &str = "unreadable/key";

/// The keys that decide which address an engine is seen under. One of them
/// unreadable, falling back to the role's value could mean the default route.
const WAY_OUT_KEYS: &[&str] = &[
    "bind_interface",
    "socks5_outbound_host",
    "socks5_outbound_port",
    "socks5_outbound_user",
    "socks5_outbound_pass",
    "announce_proxy",
    "announce_ip",
    "enable_ipv6",
    "allow_direct",
    "wireguard_enabled",
    "wireguard_config",
];

/// Say once per engine and key that its value was not read. The key only,
/// never the value: it can be a password.
fn warn_unreadable_key(engine: &str, key: &str) {
    static SAID: std::sync::Mutex<std::collections::BTreeSet<(String, String)>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    let first = SAID
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert((engine.to_string(), key.to_string()));
    if !first {
        return;
    }
    if WAY_OUT_KEYS.contains(&key) {
        tracing::error!(engine, key, "this key of the engine's block has a value of the wrong type, and it decides how the engine leaves: the engine is kept off the network until it is corrected in the config file");
    } else {
        tracing::error!(engine, key, "this key of the engine's block has a value of the wrong type: ignored, as if it were not written");
    }
}

/// The role profile with an entry's own keys laid over it.
///
/// Through TOML rather than field by field: a sparse override that had to name
/// every key would stop being sparse, and a new session key would silently not
/// be overridable until someone remembered to add it here.
///
/// Returns the keys whose value has the wrong type too. Such a key is left out
/// and the others stay in force: dropping the whole block for one of them
/// dropped the engine's interface with it. When it is one of
/// [`WAY_OUT_KEYS`], the engine gets [`NO_WAY_OUT`] instead of a guess.
fn merge_session(profile: &Session, over: &toml::value::Table) -> (Session, Vec<String>) {
    if over.is_empty() {
        return (profile.clone(), Vec::new());
    }
    let read = |t: &toml::value::Table| toml::Value::Table(t.clone()).try_into::<Session>();
    let mut base = match toml::Value::try_from(profile) {
        Ok(toml::Value::Table(t)) => t,
        _ => Default::default(),
    };
    let mut all = base.clone();
    all.extend(over.iter().map(|(k, v)| (k.clone(), v.clone())));
    if let Ok(s) = read(&all) {
        return (s, Vec::new());
    }
    let mut unreadable = Vec::new();
    for (k, v) in over {
        let role = base.insert(k.clone(), v.clone());
        if read(&base).is_err() {
            match role {
                Some(v) => base.insert(k.clone(), v),
                None => base.remove(k),
            };
            unreadable.push(k.clone());
        }
    }
    let mut s = read(&base).unwrap_or_else(|_| profile.clone());
    // Never drop the network family: an engine meant for I2P stays one, and
    // does not start.
    if unreadable.iter().any(|k| k == "i2p_sam") {
        s.i2p_sam = "invalid".to_string();
    }
    // An I2P engine has no other way out to get wrong.
    if s.i2p_sam.is_empty()
        && unreadable
            .iter()
            .any(|k| WAY_OUT_KEYS.contains(&k.as_str()))
    {
        s.bind_interface = NO_WAY_OUT.to_string();
        // A managed tunnel would replace the interface above.
        s.wireguard_enabled = None;
        s.allow_direct = false;
        // No tracker name is looked up either.
        s.start_paused = true;
    }
    (s, unreadable)
}

#[cfg(test)]
mod agent_tests {
    use super::*;

    fn cfg(toml_text: &str) -> Config {
        toml::from_str(toml_text).expect("config parses")
    }

    #[test]
    fn a_node_with_no_agents_still_runs_race_and_hoard() {
        let c = cfg("[race]\nlisten_port = 1\n\n[hoard]\nlisten_port = 2\n");
        let ids: Vec<String> = c.local_engines().iter().map(|e| e.id.clone()).collect();
        assert_eq!(ids, ["race", "hoard"]);
    }

    /// ⭐ Additive, unlike the [[engine]] blocks it replaces: those took over
    /// the moment one existed, silently disabling the rest of a config.
    #[test]
    fn a_local_agent_adds_an_engine_without_removing_the_others() {
        let c = cfg("[race]\nlisten_port = 1\n\n[hoard]\nlisten_port = 2\n\n\
             [[agent]]\nname = \"vpn7\"\nrole = \"race\"\n[agent.session]\nlisten_port = 26991\n");
        let engines = c.local_engines();
        let ids: Vec<String> = engines.iter().map(|e| e.id.clone()).collect();
        assert_eq!(ids, ["race", "hoard", "vpn7"]);
        assert_eq!(engines[2].session.listen_port, 26991);
    }

    /// The override is sparse: everything it does not say comes from the role
    /// profile. Taking it verbatim would run an engine with every other field
    /// at its zero value -- a configuration nobody wrote.
    #[test]
    fn an_override_keeps_everything_it_does_not_mention() {
        let c = cfg(
            "[race]\nlisten_port = 1\nmax_connections = 500\nenable_dht = true\n\n\
             [hoard]\nlisten_port = 2\n\n\
             [[agent]]\nname = \"vpn7\"\nrole = \"race\"\n[agent.session]\nlisten_port = 26991\n",
        );
        let vpn7 = c
            .local_engines()
            .into_iter()
            .find(|e| e.id == "vpn7")
            .unwrap();
        assert_eq!(vpn7.session.listen_port, 26991, "what the entry says");
        assert_eq!(
            vpn7.session.max_connections, 500,
            "what it does not, from the profile"
        );
        assert!(vpn7.session.enable_dht);
    }

    /// An entry that merely forgot its addr must not be started here: that
    /// turns a remote node into a local one, silently.
    #[test]
    fn a_remote_agent_and_a_roleless_one_start_nothing_here() {
        let c = cfg("[race]\nlisten_port = 1\n\n[hoard]\nlisten_port = 2\n\n\
             [[agent]]\nname = \"far\"\naddr = \"10.0.0.9:7000\"\nrole = \"race\"\n\n\
             [[agent]]\nname = \"nameless\"\n");
        let ids: Vec<String> = c.local_engines().iter().map(|e| e.id.clone()).collect();
        assert_eq!(ids, ["race", "hoard"]);
    }

    /// An extra engine shares its role's proxy (any number of engines can go
    /// out through one SOCKS5) but not its PROXY v2 port or its gluetun
    /// forward, which exist once per host: inheriting them made two engines
    /// bind one relay port, and the second never listened.
    #[test]
    fn an_extra_engine_inherits_the_proxy_but_not_the_one_per_host_ports() {
        let c = cfg(
            "[race]\nlisten_port = 1\nsocks5_outbound_host = \"10.0.0.1\"\nlisten_port_proxy_v2 = 16271\n\
             gluetun_port_forward = true\n\n[hoard]\nlisten_port = 2\n\n\
             [[engine]]\nname = \"vpn7\"\nrole = \"race\"\n[engine.session]\nlisten_port = 26991\n\n\
             [[engine]]\nname = \"vpn8\"\nrole = \"race\"\n[engine.session]\nlisten_port = 26992\nlisten_port_proxy_v2 = 16281\n",
        );
        let e = c.local_engines();
        let vpn7 = e.iter().find(|e| e.id == "vpn7").unwrap();
        assert_eq!(
            vpn7.session.socks5_outbound_host, "10.0.0.1",
            "the way out is shared"
        );
        assert_eq!(
            vpn7.session.listen_port_proxy_v2, 0,
            "the relay port is not"
        );
        assert!(!vpn7.session.gluetun_port_forward, "nor the forwarded port");
        let vpn8 = e.iter().find(|e| e.id == "vpn8").unwrap();
        assert_eq!(
            vpn8.session.listen_port_proxy_v2, 16281,
            "unless the engine names its own"
        );
        let race = e.iter().find(|e| e.id == "race").unwrap();
        assert_eq!(race.session.listen_port_proxy_v2, 16271);
    }

    /// A node overriding its own race engine replaces it rather than ending up
    /// with two engines called race.
    #[test]
    fn an_id_that_already_exists_replaces_it() {
        let c = cfg(
            "[race]\nlisten_port = 1\n\n[hoard]\nlisten_port = 2\n\n\
             [[agent]]\nengine_id = \"race\"\nrole = \"race\"\n[agent.session]\nlisten_port = 9999\n",
        );
        let engines = c.local_engines();
        assert_eq!(engines.len(), 2, "replaced, not added");
        assert_eq!(engines[0].session.listen_port, 9999);
    }
}

#[cfg(test)]
mod mistyped_session_key_tests {
    use super::*;

    const ENGINE: &str = "[race]\nlisten_port = 1\nmax_connections = 500\n\
        default_save_path = \"/downloads/race\"\nallow_direct = true\n\
        [hoard]\nlisten_port = 2\n\
        [[engine]]\nname = \"vpn7\"\nrole = \"race\"\n[engine.session]\n";

    fn vpn7(session: &str) -> LocalEngine {
        let cfg: Config = toml::from_str(&format!("{ENGINE}{session}")).expect("still loads");
        let engines = cfg.local_engines();
        assert_eq!(engines.len(), 3, "the others are untouched");
        assert!(engines[0].session.bind_interface.is_empty());
        engines.into_iter().find(|e| e.id == "vpn7").unwrap()
    }

    /// One key of the wrong type costs that key only: the engine keeps its
    /// interface, its proxy and the rest of what its block says.
    #[test]
    fn a_mistyped_key_leaves_the_others_in_force() {
        for bad in [
            "peer_timeout = -1",
            "max_connections = \"800\"",
            "announce_sort = \"taille\"",
        ] {
            let e = vpn7(&format!(
                "bind_interface = \"wg0\"\n{bad}\nlisten_port = 26991\n\
                 announce_proxy = \"http://192.0.2.1:8080\"\n"
            ));
            assert_eq!(e.session.bind_interface, "wg0", "{bad}");
            assert_eq!(e.session.listen_port, 26991, "{bad}");
            assert_eq!(e.session.announce_proxy, "http://192.0.2.1:8080", "{bad}");
            assert_eq!(e.session.max_connections, 500, "{bad}: the role's");
            assert!(!e.session.start_paused, "{bad}: not a network key");
            assert_eq!(
                e.session.default_save_path, "",
                "{bad}: not the role's folder"
            );
        }
        let e = vpn7("bind_interface = \"wg0\"\ndefault_save_path = 5\n");
        assert_eq!(e.session.default_save_path, "", "not the role's folder");
    }

    /// The key that says how the engine leaves cannot be read: the engine
    /// gets no way out at all, rather than the default route.
    #[test]
    fn an_unreadable_network_key_gives_the_engine_no_way_out() {
        for bad in [
            "bind_interface = 5",
            "bind_interface = [\"wg0\"]",
            "socks5_outbound_host = 5",
            "bind_interface = \"lo\"\nsocks5_outbound_port = \"1080\"",
            "bind_interface = \"lo\"\nannounce_proxy = false",
            "bind_interface = \"lo\"\nenable_ipv6 = \"no\"",
            "allow_direct = \"false\"",
            "wireguard_enabled = \"yes\"\nwireguard_config = \"a.conf\"",
            "wireguard_enabled = true\nwireguard_config = 7",
        ] {
            for mode in ["direct", "wireguard", "socks5"] {
                let cfg: Config = toml::from_str(&format!(
                    "{ENGINE}{bad}\n[network]\nmode = \"{mode}\"\n[daemon]\nkill_switch = false\n"
                ))
                .expect("still loads");
                let s = cfg.local_engines().into_iter().nth(2).unwrap().session;
                assert!(
                    !s.bind_interface.trim().is_empty(),
                    "{bad} ({mode}): the default route"
                );
                assert!(s.start_paused, "{bad} ({mode}): announces are held too");
                assert!(!s.allow_direct, "{bad} ({mode})");
                #[cfg(target_os = "linux")]
                {
                    use std::os::unix::io::AsRawFd;
                    let sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
                    let pin = |device: &str| {
                        typhon_engine::netpin::pin_fd(
                            sock.as_raw_fd(),
                            &typhon_engine::netpin::Egress {
                                device: device.into(),
                                ..Default::default()
                            },
                        )
                    };
                    assert!(
                        pin(&s.bind_interface).is_err(),
                        "{bad} ({mode}): a socket opened on {:?}",
                        s.bind_interface
                    );
                    assert!(pin("lo").is_ok(), "control: an interface that exists");
                }
            }
        }
    }
}

#[cfg(test)]
mod default_tests {
    use super::*;

    /// A config that says nothing about discovery or ports gets what the
    /// template and the documentation promise: DHT, PEX and webseeds on, and
    /// a real port for every engine, none shared.
    #[test]
    fn an_unwritten_key_takes_the_documented_default() {
        let cfg: Config =
            toml::from_str("[race]\n[[agent]]\nname = \"vpn1\"\nrole = \"race\"\n").unwrap();
        assert!(cfg.race.enable_dht && cfg.race.enable_pex && cfg.race.enable_webseed);
        assert!(cfg.hoard.enable_dht, "a missing section too");
        // LSD: race on, hoard off, when the file says nothing (`lsd_on`).
        assert!(cfg.race.lsd_on("race") && !cfg.hoard.lsd_on("hoard"));
        let off: Config =
            toml::from_str("[race]\nenable_lsd = false\n[hoard]\nenable_lsd = true\n").unwrap();
        assert!(
            !off.race.lsd_on("race") && off.hoard.lsd_on("hoard"),
            "a written key wins"
        );
        let engines = cfg.local_engines();
        let ports: Vec<u16> = engines.iter().map(|e| e.session.listen_port).collect();
        assert_eq!(&ports[..2], &[16171, 16172]);
        assert!(!ports.contains(&0));
        let mut unique = ports.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(
            unique.len(),
            ports.len(),
            "no two engines share a port: {ports:?}"
        );
    }
}

#[cfg(test)]
mod announce_sort_tests {
    use super::*;

    #[test]
    fn announce_sort_defaults_and_rejects_unknown_values() {
        assert_eq!(
            toml::from_str::<Session>("").unwrap().announce_sort,
            AnnounceSort::Default
        );
        for (value, expected) in [
            ("default", AnnounceSort::Default),
            ("size", AnnounceSort::Size),
            ("ratio", AnnounceSort::Ratio),
        ] {
            let session: Session = toml::from_str(&format!("announce_sort = \"{value}\"")).unwrap();
            assert_eq!(session.announce_sort, expected);
        }
        assert!(toml::from_str::<Session>("announce_sort = \"unknown\"").is_err());
    }
}

#[cfg(test)]
mod default_add_folder_tests {
    use super::*;

    #[test]
    fn direct_folder_lookup_matches_engine_precedence_and_reads_live_values() {
        let mut cfg: Config = toml::from_str(
            r#"
[race]
default_save_path = "/downloads/race"
[hoard]
default_save_path = "/downloads/hoard"
[[agent]]
name = "vpn"
role = "hoard"
[agent.session]
default_save_path = "/downloads/legacy"
[[engine]]
name = "not-the-id"
engine_id = " vpn "
role = "race"
[engine.session]
default_save_path = "/downloads/vpn"
[[engine]]
name = "spare"
role = "hoard"
[[engine]]
name = " hoard "
role = " race "
[[engine]]
name = "vpn"
addr = "https://node.example"
role = "race"
[engine.session]
default_save_path = "/downloads/remote"
[[engine]]
name = "vpn"
role = "invalid"
[engine.session]
default_save_path = "/downloads/invalid"
"#,
        )
        .unwrap();
        for engine in cfg.local_engines() {
            assert_eq!(
                cfg.engine_default_save_path(&engine.id),
                engine.session.default_save_path
            );
        }
        assert_eq!(cfg.engine_default_save_path("vpn"), "/downloads/vpn");
        assert_eq!(cfg.engine_default_save_path("spare"), "");
        assert_eq!(cfg.engine_default_save_path("hoard"), "/downloads/race");
        assert_eq!(cfg.engine_default_save_path("unknown"), "");
        cfg.engine[0].session.insert(
            "default_save_path".into(),
            toml::Value::String("/downloads/live".into()),
        );
        assert_eq!(cfg.engine_default_save_path("vpn"), "/downloads/live");
    }
}

#[cfg(test)]
mod i2p_normalization_tests {
    use super::*;

    #[test]
    fn i2p_sam_is_trimmed_for_roles_and_local_overrides_at_deserialization() {
        let cfg: Config = toml::from_str(
            r#"
[race]
i2p_sam = " 127.0.0.1:7656 "
[hoard]
i2p_sam = "  "
[[engine]]
name = "blank-override"
role = "race"
[engine.session]
i2p_sam = " \t "
[[agent]]
name = "sam-override"
role = "hoard"
[agent.session]
i2p_sam = " 127.0.0.1:7658 "
"#,
        )
        .unwrap();
        assert_eq!(cfg.race.i2p_sam, "127.0.0.1:7656");
        assert!(cfg.hoard.i2p_sam.is_empty());
        let engines = cfg.local_engines();
        for (id, expected) in [
            ("race", "127.0.0.1:7656"),
            ("hoard", ""),
            ("blank-override", ""),
            ("sam-override", "127.0.0.1:7658"),
        ] {
            assert_eq!(
                engines.iter().find(|e| e.id == id).unwrap().session.i2p_sam,
                expected,
                "{id}"
            );
        }
    }
}

#[cfg(test)]
mod i2p_override_tests {
    #[test]
    fn i2p_invalid_override_keeps_the_network_family() {
        let c: super::Config = toml::from_str("[[engine]]\nname=\"i2p\"\nrole=\"race\"\n[engine.session]\ni2p_sam=\"127.0.0.1:7656\"\nlisten_port=\"invalid\"\n").unwrap();
        let engines = c.local_engines();
        assert_eq!(
            engines
                .iter()
                .find(|e| e.id == "i2p")
                .unwrap()
                .session
                .i2p_sam,
            "127.0.0.1:7656"
        );
    }
}

/// An install with no `i2p_sam` is the install it was before the I2P engines:
/// the I2P block of `local_engines`, the network mode, the kill switch's verdict
/// and the exit probe leave it alone.
#[cfg(test)]
mod i2p_absent_tests {
    use super::*;
    use crate::killswitch::Coverage;

    const SOCKS: &str = "[network]\nmode = \"socks5\"\n[daemon]\nkill_switch = true\n\
        [race]\nlisten_port = 16171\nsocks5_outbound_host = \"10.0.0.1\"\n\
        announce_proxy = \"http://10.0.0.1:8080\"\nenable_dht = true\nenable_pex = true\n\
        enable_lsd = true\nenable_webseed = true\n\
        [hoard]\nlisten_port = 16172\nsocks5_outbound_host = \"10.0.0.1\"\n\
        enable_dht = true\nenable_pex = true\nenable_lsd = true\nenable_webseed = true\n";
    const WIREGUARD: &str = "[network]\nmode = \"wireguard\"\n\
        [race]\nlisten_port = 16171\nwireguard_enabled = true\nwireguard_config = \"a.conf\"\n\
        enable_dht = true\nenable_pex = true\nenable_lsd = true\nenable_webseed = true\n\
        [hoard]\nlisten_port = 16172\nallow_direct = true\n\
        enable_dht = true\nenable_pex = true\nenable_lsd = true\nenable_webseed = true\n";
    const PLAIN: &str = "[daemon]\nkill_switch = true\n\
        [race]\nlisten_port = 16171\nbind_interface = \"eth0\"\nenable_dht = true\n\
        enable_pex = true\nenable_lsd = true\nenable_webseed = true\n\
        [hoard]\nlisten_port = 16172\nallow_direct = true\n\
        enable_dht = true\nenable_pex = true\nenable_lsd = true\nenable_webseed = true\n";

    fn cases() -> Vec<(&'static str, String)> {
        vec![
            ("empty", String::new()),
            (
                "default.toml",
                include_str!("../../../configs/default.toml").to_string(),
            ),
            ("plain", PLAIN.into()),
            ("socks5", SOCKS.into()),
            ("wireguard", WIREGUARD.into()),
        ]
    }

    #[test]
    fn no_i2p_sam_by_default_and_the_i2p_block_does_not_touch_the_engines() {
        for (name, text) in cases() {
            let cfg: Config = toml::from_str(&text).unwrap();
            assert!(cfg.race.i2p_sam.is_empty(), "{name}: race");
            assert!(cfg.hoard.i2p_sam.is_empty(), "{name}: hoard");

            // What `local_engines` made of a file before the I2P block existed:
            // the engines as written, with the tunnel's device applied.
            let mut before = cfg.local_engines_as_written();
            crate::wgtunnel::apply(crate::netmode::current(&cfg), &mut before);
            let after = cfg.local_engines();
            assert_eq!(before.len(), after.len(), "{name}");
            for (b, a) in before.iter().zip(&after) {
                assert!(a.session.i2p_sam.is_empty(), "{name}: {}", a.id);
                let (mut b_json, mut a_json) = (
                    serde_json::to_value(&b.session).unwrap(),
                    serde_json::to_value(&a.session).unwrap(),
                );
                // The only thing resolved after the block: a missing or taken port.
                b_json["listen_port"] = 0.into();
                a_json["listen_port"] = 0.into();
                assert_eq!(b_json, a_json, "{name}: {} is not what was written", a.id);
            }
        }
    }

    #[test]
    fn the_settings_that_the_i2p_block_forces_stay_as_written() {
        let engines = |text: &str| toml::from_str::<Config>(text).unwrap().local_engines();
        // The block would turn all of these off and empty the interface and proxies.
        for text in [PLAIN, SOCKS, WIREGUARD] {
            for e in engines(text) {
                let s = &e.session;
                assert!(s.enable_dht && s.enable_pex && s.enable_webseed, "{}", e.id);
                assert_eq!(s.enable_lsd, Some(true), "{}", e.id);
            }
        }
        let plain = engines(PLAIN);
        assert_eq!(plain[0].session.bind_interface, "eth0");
        assert!(plain[1].session.bind_interface.is_empty());
        assert!(plain
            .iter()
            .all(|e| !e.session.wireguard_enabled.unwrap_or(false)));
        assert!(!plain[0].session.allow_direct && plain[1].session.allow_direct);
        let socks = engines(SOCKS);
        assert!(socks
            .iter()
            .all(|e| e.session.socks5_outbound_host == "10.0.0.1"));
        assert_eq!(socks[0].session.announce_proxy, "http://10.0.0.1:8080");
        let wg = engines(WIREGUARD);
        assert_eq!(wg[0].session.wireguard_enabled, Some(true));
        assert_eq!(wg[0].session.wireguard_config, "a.conf");
        // Pinned to the tunnel's device, not emptied.
        assert_eq!(wg[0].session.bind_interface, "wg-race");
        assert!(wg[1].session.allow_direct);
        assert!(wg[1].session.bind_interface.is_empty());
    }

    #[test]
    fn network_mode_kill_switch_and_exit_probe_are_those_of_an_install_without_i2p() {
        // (config, mode, armed, race, hoard): the values the rules gave
        // before the I2P engines, read from the rules rather than the code.
        // No mode and no kill switch: direct, disarmed, nothing blocked. A
        // proxy or a tunnel in force: covered. A pinned interface: covered.
        // `allow_direct` under an armed switch: the default route on purpose.
        let expected = [
            ("empty", "direct", false, Coverage::Direct, Coverage::Direct),
            (
                "default.toml",
                "direct",
                false,
                Coverage::Direct,
                Coverage::Direct,
            ),
            ("plain", "direct", true, Coverage::Covered, Coverage::Direct),
            (
                "socks5",
                "socks5",
                true,
                Coverage::Covered,
                Coverage::Covered,
            ),
            (
                "wireguard",
                "wireguard",
                true,
                Coverage::Covered,
                Coverage::Direct,
            ),
        ];
        for ((name, text), (n2, mode, armed, race, hoard)) in cases().into_iter().zip(expected) {
            assert_eq!(name, n2);
            let cfg: Config = toml::from_str(&text).unwrap();
            assert_eq!(crate::netmode::current(&cfg), mode, "{name}");
            let plan = crate::killswitch::plan_with(&cfg, &|_| None, Some("eth0"));
            assert_eq!((plan.mode.as_str(), plan.armed), (mode, armed), "{name}");
            let state = |id: &str| plan.verdict(id).unwrap().state.clone();
            assert_eq!(state("race"), race, "{name}: race");
            assert_eq!(state("hoard"), hoard, "{name}: hoard");
            for id in ["race", "hoard"] {
                let v = plan.verdict(id).unwrap();
                assert!(plan.blocked(id).is_none(), "{name}: {id}");
                assert!(!v.how.contains("I2P"), "{name}: {}", v.how);
                assert!(
                    v.exit
                        .route
                        .as_ref()
                        .is_none_or(|r| !r.refusal.contains("I2P")),
                    "{name}"
                );
                assert!(!v.gaps.iter().any(|g| g.contains("SAM")), "{name}");
            }
            assert!(
                crate::killswitch::home_mapping_refusal(
                    mode,
                    &cfg.local_engines()[0].session,
                    false,
                    Some("eth0")
                )
                .is_none_or(|r| !r.contains("I2P")),
                "{name}"
            );
        }
    }

    #[tokio::test]
    async fn the_exit_probe_rows_of_engines_without_sam_are_ordinary_rows() {
        for (name, route_kind) in [("empty", "direct"), ("socks5", "proxy")] {
            let text = cases().into_iter().find(|c| c.0 == name).unwrap().1;
            let cfg: Config = toml::from_str(&text).unwrap();
            let s = crate::api::testing::state_from(&format!("i2p-absent-{name}"), &text);
            // Probe off: no echo request is sent, rows are still produced.
            let mut probe = crate::netprobe::Probe::from_config(&cfg);
            probe.enabled = false;
            let snapshot: crate::netprobe::Snapshot = Default::default();
            let ip: crate::api::PublicIp = Default::default();
            crate::netprobe::measure(&s.state.engines, &snapshot, &ip, &probe).await;
            let rows = snapshot.lock().await.0.clone();
            assert_eq!(rows.len(), 2, "{name}: {rows:?}");
            for r in &rows {
                assert!(
                    r.get("network").is_none() && r.get("i2p_sam").is_none(),
                    "{name}: {r}"
                );
                assert_eq!(r["route_kind"], route_kind, "{name}: {r}");
                assert_ne!(
                    r["detail"], "I2P SAM session; no Internet IP probe",
                    "{name}"
                );
            }
        }
    }
}
