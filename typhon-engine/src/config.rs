use serde::Deserialize;
use std::fs;

/// Binding describes one network identity through which Typhon listens
/// for inbound peer connections AND source-binds outbound peer dials.
/// Each binding presents its own peer_id in the BT handshake — a tracker
/// sees N apparent BitTorrent clients in the swarm, one per binding,
/// each on a different (IP, port). Used to spread the swarm across
/// multiple WireGuard tunnels (Proton multi-tunnel).
///
/// Empty bindings vec = legacy single-binding mode: peer_id is derived
/// from `peer_fingerprint` and listen socket from `listen_interfaces`/
/// `listen_port`. New deployments populate `bindings` directly.
#[derive(Debug, Clone, Deserialize)]
pub struct Binding {
    /// Stable index used for logs and round-robin dial selection.
    #[serde(default)]
    pub id: u32,
    /// 20-char ASCII peer_id (BEP-20). Empty, or not starting with this
    /// client's `peer_fingerprint`, = the engine's own id.
    #[serde(default)]
    pub peer_id: String,
    /// Local IP this binding listens on. Multi-tunnel Proton setup shares
    /// "10.2.0.2" across all bindings; per-tunnel routing is by fwmark.
    pub listen_addr: String,
    /// Listen port on this binding (the *internal* port the WG tunnel
    /// forwards external NAT-PMP-mapped traffic to). Distinct per binding
    /// even when listen_addr is shared.
    pub listen_port: u16,
    /// Publicly-reachable port advertised in the BEP-10 extension handshake
    /// `p` field and used by the Go orchestrator for tracker announces.
    /// Differs from `listen_port` when behind NAT (Proton WG: this is the
    /// NAT-PMP-mapped external port). 0 = "fall back to listen_port"
    /// (legacy single-binding without NAT translation).
    #[serde(default)]
    pub announce_port: u16,
    /// Optional public IP we'd like trackers to advertise for us.
    #[serde(default)]
    pub public_ip: String,
    /// netfilter fwmark for `ip rule fwmark X lookup tableX`. Only the
    /// tracker dial applies it (SO_MARK, refused when it cannot be set):
    /// peer dials do NOT read it, so a binding steered by a mark alone would
    /// send its peer traffic by the default route. Hydranos never passes
    /// `bindings` (see `hydra::engines::engine_config`), so this is always 0
    /// there; the pinning it ships is `bind_device`. 0 = no fwmark.
    #[serde(default)]
    pub fwmark: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct EngineConfig {
    /// Numeric SAM bridge endpoint. Non-empty dedicates this engine to I2P.
    #[serde(default, deserialize_with = "crate::i2p::deserialize_sam")]
    pub i2p_sam: String,
    #[serde(skip)]
    pub i2p_session: Option<std::sync::Arc<crate::i2p::Session>>,
    #[serde(default = "default_data_dir")]
    pub data_dir: String,
    #[serde(default)]
    pub resume_dir: String,
    #[serde(default)]
    pub socket_path: String,
    #[serde(default = "default_listen_port")]
    pub listen_port: u16,
    #[serde(default)]
    pub listen_interfaces: String,
    /// Interface NAME every socket of this engine must leave by ("wg0").
    /// Applied with SO_BINDTODEVICE, which is what actually steers the egress:
    /// see crate::netpin for why the source-address pin it replaces did not.
    #[serde(default)]
    pub bind_device: String,
    /// Optional extra TCP listener that expects HAProxy PROXY protocol v2
    /// header at the start of each connection (real peer IP carried in header).
    /// Bind addr taken from `listen_addr_proxy_v2` (default [::]). None = disabled.
    #[serde(default)]
    pub listen_port_proxy_v2: Option<u16>,
    /// Explicit bind address for the PROXY v2 listener (e.g. "[d12::2]").
    /// Binding explicitly on the v6 global addr exposed to haproxy VPS avoids
    /// the Linux source-selection bug where replies on a wildcard listener
    /// go out with the kernel-preferred src (another addr on the same iface).
    #[serde(default)]
    pub listen_addr_proxy_v2: Option<String>,
    /// Extra IPs whose PROXY v2 headers are trusted (e.g. VPS haproxy v6).
    /// FW must restrict inbound 16271/16272 to these sources only.
    #[serde(default)]
    pub proxy_v2_trusted_sources: Vec<String>,
    /// The only sources whose PROXY v2 headers are believed: addresses or CIDR
    /// ranges, IPv4 and IPv6 (`["192.0.2.10", "198.51.100.0/24", "2001:db8::/32"]`).
    /// Absent (the default): loopback, RFC 1918 and ULA sources plus
    /// `proxy_v2_trusted_sources`. Present: exactly this list, and the other
    /// two no longer count; an empty list trusts no source. An entry that is
    /// not an address or a range is refused when the config is loaded.
    #[serde(default)]
    pub trusted_proxies: Option<Vec<String>>,
    /// SOCKS5 proxy EVERY outbound peer connection of this engine goes
    /// through, v4 and v6 alike. Empty = disabled, peers are dialled directly.
    ///
    /// Fail-closed: with a proxy set, a dial the proxy refuses is a failed
    /// dial, never a direct one, and outbound uTP is off (SOCKS5 without UDP
    /// ASSOCIATE cannot carry it). See `tracker::try_tcp` and `open_peer`.
    #[serde(default)]
    pub socks5_outbound_host: String,
    #[serde(default = "default_socks5_port")]
    pub socks5_outbound_port: u16,
    #[serde(default)]
    pub socks5_outbound_user: String,
    #[serde(default)]
    pub socks5_outbound_pass: String,
    /// Proxy URL for this engine's HTTP traffic that is not a peer: tracker
    /// announces and webseed fetches. Empty = the SOCKS5 proxy above, as a
    /// `socks5h://` URL (see `http_proxy`).
    #[serde(default)]
    pub announce_proxy: String,
    /// Ceiling on live peer sessions for this engine, ours and theirs: at it,
    /// no new dial goes out and an inbound handshake is refused. 0 = none.
    #[serde(default = "default_max_connections")]
    pub max_connections: usize,
    /// Cap on new outbound peer dials, in dials per second. 0 = unlimited
    /// (the historical behaviour). One announce asks for 200 peers and every
    /// one of them is dialed at once, so limiting announces alone still lets
    /// thousands of new flows a second through a VPN tunnel; this is the knob
    /// that actually bounds them. See `tracker::dial_limiter`. Defaults to 50
    /// when the key is absent, so an upgrade that keeps an old config file is
    /// bounded too; write 0 explicitly to keep the old unlimited behaviour.
    #[serde(default = "default_max_dials_per_sec")]
    pub max_dials_per_sec: f64,
    /// Download memory budget, MiB: pieces in flight plus pieces waiting for
    /// their write. Over it no new piece is started. 0 = an eighth of the
    /// memory available, at least 256 MiB (`piece_picker::default_budget`).
    #[serde(default)]
    pub piece_memory_mb: u64,
    /// Run the choker. Off by default, and deliberately: see
    /// `peer::choking::choking_loop` for what it did to a hoard.
    #[serde(default)]
    pub choking: bool,
    /// Unchoke slots per seeding torrent while `choking` is on. 0 = the
    /// default (4), negative = unlimited (the choker then chokes nobody).
    #[serde(default = "default_max_uploads_per_torrent")]
    pub max_uploads_per_torrent: i32,
    /// Cap on the peers unchoked across all seeding torrents of the engine,
    /// read only while `choking` is on. 0 = 4, negative = no cap.
    #[serde(default = "default_max_uploads")]
    pub max_uploads: i32,
    /// Seconds a peer may send nothing useful before it is dropped. Was read
    /// by nobody while every session used a hard-coded 300 s; see
    /// `PeerPolicy::set_idle_timeout_secs` for the floor.
    #[serde(default = "default_peer_timeout")]
    pub peer_timeout: u64,
    /// Peer-wire encryption: `allow` (default: plaintext first, MSE as the
    /// fallback, both accepted), `prefer` (MSE first, plaintext fallback) or
    /// `require` (never plaintext, inbound plaintext refused). See
    /// `peer::extension::Encryption`.
    #[serde(default)]
    pub peer_encryption: String,
    /// `refuse`: a magnet's resolution does not contact an `http://` or `udp://`
    /// tracker whose URL carries a key. Anything else = contact it. The
    /// daemon's `announce_cleartext_passkey`, passed on for the magnets.
    #[serde(default)]
    pub announce_cleartext_passkey: String,
    /// `true`: a magnet's resolution does not contact a tracker whose URL writes
    /// an internal address. The daemon's `tracker_refuse_internal`, passed on.
    /// On when absent.
    #[serde(default = "default_true")]
    pub tracker_refuse_internal: bool,
    /// Inbound handshakes naming an info_hash this engine does not have, per
    /// source IP per minute, before the source is ignored for ten minutes.
    /// 20 by default, 0 = no limit. See `peer::UnknownHashLimiter`.
    #[serde(default = "default_max_unknown_infohash_per_ip")]
    pub max_unknown_infohash_per_ip: u32,
    #[serde(default = "default_peer_timeout")]
    pub inactivity_timeout: u64,
    /// Engine-wide upload cap, BYTES per second. 0 = unlimited. Hydra fills
    /// it from `upload_rate_limit`, in the same unit. See `torrent::ratelimit`.
    #[serde(default)]
    pub upload_limit: u64,
    /// Engine-wide download cap, bytes per second. 0 = unlimited.
    #[serde(default)]
    pub download_limit: u64,
    #[serde(default = "default_file_pool_size")]
    pub file_pool_size: usize,
    /// The `-HY<version>-` fingerprint and the user agent are the client's own
    /// identity, never a setting: `skip` keeps a configuration file from
    /// naming another client here, whatever it contains.
    #[serde(skip, default = "default_peer_fingerprint")]
    pub peer_fingerprint: String,
    #[serde(skip, default = "default_user_agent")]
    pub user_agent: String,
    /// Listen for incoming peers over IPv6 as well, on the same port. Off by
    /// default: the engine binds v4 only, exactly as it always has. On, a
    /// second v6-only listener is added beside the v4 one (see
    /// `ResolvedBinding::only_v6` for why it is not a dual-stack socket), and
    /// the v6 peer sources are enabled (PEX `added6`; the Go orchestrator
    /// reads the tracker `peers6` field).
    #[serde(default)]
    pub enable_ipv6: bool,
    /// Take part in the BEP 5 DHT: bootstrap a node, run a `get_peers` stream
    /// per torrent, and feed what it finds to the dial queue. On by default,
    /// which is how every install has run so far. Off, `dht::start` is never
    /// called, so `dht::handle()` stays None and every `track_torrent` call
    /// site (add, start, boot, magnet) turns into a no-op on its own -- there
    /// is no second place that has to remember this switch exists.
    ///
    /// `private` torrents (BEP 27) are skipped either way.
    #[serde(default = "default_true")]
    pub dht_enabled: bool,
    /// Seconds between the quick resume passes that save the downloads whose
    /// progress moved (`session::spawn_resume_sweeps`). 0 = off: only the
    /// full sweep every five minutes. A kill -9 costs at most this much
    /// progress.
    #[serde(default = "default_resume_fast_secs")]
    pub resume_fast_secs: u64,
    /// Keep a `get_peers` search running for torrents that have finished
    /// downloading. On by default, as it has always been. Off, a finished
    /// torrent does not search (one already searching stops when its lookup
    /// next finds a peer) but is still announced, by one short lookup every
    /// 15 minutes whose peers are not dialed; only torrents still downloading
    /// search the DHT. A torrent that needs pieces again searches again the
    /// next time it is started or resumed. Either way every lookup of a
    /// public torrent announces the engine's port.
    #[serde(default = "default_true")]
    pub dht_follow_seeds: bool,
    /// Take part in BEP 11 peer exchange. On by default. Off, we do not
    /// advertise `ut_pex` in our extended handshake and we ignore any PEX
    /// message that still arrives, so no peer address is learned from, or
    /// disclosed to, the swarm outside the tracker.
    #[serde(default = "default_true")]
    pub pex_enabled: bool,
    /// Local Service Discovery (BEP 14): announce active torrents to the LAN
    /// by multicast and take the peers the LAN announces (`lsd`). Off unless
    /// set: the engine binary has no role to choose a default from; Hydra
    /// passes its per-role decision (`Session::lsd_on`). Off behind the SOCKS5
    /// proxy whatever this says (`dht::lsd_policy`); `private` torrents are
    /// never announced either way.
    #[serde(default)]
    pub lsd_enabled: bool,
    /// Announce torrents that are no longer downloading (seeds with peers) by
    /// LSD. On by default, as it has always been. Off, only torrents still
    /// downloading are announced; a seed still dials the LAN peers that
    /// announce a hash it holds.
    #[serde(default = "default_true")]
    pub lsd_announce_seeds: bool,
    /// Fetch from the BEP 19 `url-list` HTTP mirrors a torrent names.
    /// On by default: a torrent that ships webseeds and has no seeder --
    /// every Internet Archive item is one -- cannot complete any other
    /// way, and sits at 0% with no error to explain it.
    #[serde(default = "default_true")]
    pub enable_webseed: bool,
    /// Let a `private` torrent (BEP 27) fetch from the `url-list` mirrors its
    /// .torrent names. On by default, as it has always been. Off, a private
    /// torrent never contacts a webseed; public torrents are unaffected.
    #[serde(default = "default_true")]
    pub webseed_private: bool,
    /// Let a webseed mirror be an internal address: loopback, private,
    /// link-local, unique-local, CGNAT, written as an address or reached by a
    /// name that resolves to one. Off by default: the `url-list` comes from
    /// the .torrent, not from the operator, so a torrent cannot point this
    /// engine's requests at the machine itself or its network. Turn it on for
    /// a mirror you run on your own network. Behind a proxy (configured, from
    /// the environment, or the SOCKS5 one) the proxy resolves the names, so
    /// only mirrors and redirects written as an address are judged; a name
    /// that resolves to an internal address on the proxy's side is not caught
    /// when the proxy is remote. When the proxy itself is on a local address
    /// (loopback, private, a name with no dot), a mirror or redirect given by
    /// a name is not followed at all.
    #[serde(default)]
    pub webseed_allow_internal: bool,
    /// Open the peer listening port (TCP, uTP and the PROXY v2 relay) while
    /// `socks5_outbound_host` is set. On by default: the proxy carries what
    /// this engine dials, and the port is what incoming peers reach, which a
    /// forwarded port seeds through. Off: nothing is bound for listening
    /// behind the proxy, so no inbound peer reaches the host's own address.
    #[serde(default = "default_true")]
    pub listen_when_proxied: bool,
    /// How many webseed fetches may be in flight for the whole engine.
    /// A fixed pool, not a task per torrent: the HTTP origin bounds
    /// throughput long before the size of the catalogue does.
    #[serde(default = "default_webseed_concurrency")]
    pub webseed_max_concurrent: usize,
    /// Per-tunnel network bindings. Empty = legacy single-binding derived
    /// from `listen_port`/`listen_interfaces`/`peer_fingerprint`. Non-empty
    /// = each binding owns one TCP listener and one source-bound dial path
    /// with its own peer_id. See `Binding` doc above for design context.
    #[serde(default)]
    pub bindings: Vec<Binding>,
    /// The peer id this engine presents, drawn once and then kept.
    ///
    /// `peer_id()` used to draw a fresh random tail on every call, and it is
    /// called from several places at startup -- the listener, the PROXY v2
    /// listener, the announcer. A tracker was therefore told one peer id and
    /// every peer handshake carried another, so "the peer the tracker lists"
    /// and "the peer that connects" could never be matched up. One engine, one
    /// identity: drawn on first use, identical for every caller after that.
    #[serde(skip)]
    session_peer_id: std::sync::OnceLock<[u8; 20]>,
}

fn default_true() -> bool {
    true
}
fn default_webseed_concurrency() -> usize {
    48
}
fn default_resume_fast_secs() -> u64 {
    crate::session::RESUME_FAST_SECS
}
fn default_data_dir() -> String {
    "/configs".into()
}
fn default_listen_port() -> u16 {
    16172
}
fn default_max_connections() -> usize {
    12000
}
fn default_max_dials_per_sec() -> f64 {
    50.0
}
fn default_max_uploads_per_torrent() -> i32 {
    -1
}
fn default_max_unknown_infohash_per_ip() -> u32 {
    20
}
fn default_max_uploads() -> i32 {
    -1
}
fn default_peer_timeout() -> u64 {
    300
}
fn default_file_pool_size() -> usize {
    5000
}
fn default_socks5_port() -> u16 {
    1080
}

/// Percent-encode a SOCKS5 user name or password for a URL's userinfo. A
/// password holding `@`, `:` or `/` would otherwise be cut at that character
/// and the proxy would refuse every announce with an authentication error
/// that names nothing.
pub fn userinfo_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}
/// The fallback fingerprint, used only when nothing supplies a real one.
///
/// It says 2.4.3.0 and has done since the first public commit, on a daemon  // leak-ok: a version
/// that is now 4.x: the four digits of an Azureus-style peer id ARE the
/// version, and every client that decodes them -- including ours -- read a
/// number that was never true. `peer_fingerprint_for` derives the real one;
/// this remains only so a config that predates it still parses.
/// The running version, set once by the binary at startup.
///
/// `HYDRANOS_VERSION` lives in `hydra/api.rs` because CI pins it there (it checks
/// the changelog against it), and this crate is below that module. Rather than
/// keep a second copy that would drift, the binary hands it down.
static VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Called once, before any config is parsed.
pub fn set_version(version: &str) {
    let _ = VERSION.set(version.to_string());
}

/// How this client names itself: the HTTP `User-Agent` of an announce and the
/// BEP 10 `v` string a peer is told.
///
/// Derived from the same version the peer id is, and that is the point. All
/// three were written out by hand, all three were stale, and none of them
/// agreed: `Hydra/2.4.3-typhon` while the peer id said 4.27. A tracker that
/// cross-checks the two -- and the strict ones do -- sees a client that cannot
/// keep its own story straight, which is the one thing it can verify without
/// taking our word for anything.
pub fn user_agent() -> String {
    format!(
        "Hydranos/{}",
        VERSION.get().map(String::as_str).unwrap_or("0.0.0")
    )
}

fn default_peer_fingerprint() -> String {
    peer_fingerprint_for(VERSION.get().map(String::as_str).unwrap_or("0.0.0"))
}

/// `-HY<version>-`, in the Azureus convention: two letters for the client and
/// FOUR characters for major, minor, patch and build, one each.
///
/// One character per component means base 36, not decimal: qBittorrent writes
/// 5.2.2 as `-qB5220-`, which works while every component stays below ten and
/// silently breaks above it. Hydranos is at minor 25, so decimal would need
/// five characters and stop being a peer id. 25 is `P` in base 36, giving
/// `-HY4P00-` for 4.25.0 -- unusual to read, but the only encoding that keeps
/// the field the right width AND the version true.
pub fn peer_fingerprint_for(version: &str) -> String {
    fn b36(n: u32) -> char {
        char::from_digit(n.min(35), 36)
            .unwrap_or('0')
            .to_ascii_uppercase()
    }
    let mut parts = version.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    let major = parts.next().unwrap_or(0);
    let minor = parts.next().unwrap_or(0);
    let patch = parts.next().unwrap_or(0);
    let build = parts.next().unwrap_or(0);
    format!(
        "-HY{}{}{}{}-",
        b36(major),
        b36(minor),
        b36(patch),
        b36(build)
    )
}

#[cfg(test)]
mod peer_id_tests {
    use super::EngineConfig;

    fn config() -> EngineConfig {
        serde_json::from_str("{}").expect("an empty config deserialises")
    }

    /// ⭐ The tracker and the swarm must see the SAME peer id. `peer_id()` was
    /// a fresh draw per call, and the listener and the announcer each made
    /// their own call, so the id a tracker listed was never the one that
    /// connected.
    #[test]
    fn every_caller_gets_the_same_peer_id() {
        let c = config();
        let first = c.peer_id();
        assert_eq!(c.peer_id(), first, "a second call must not draw again");
        assert_eq!(
            c.clone().peer_id(),
            first,
            "a clone carries the identity with it"
        );
        let legacy = c.resolved_bindings();
        assert!(!legacy.is_empty());
        for b in &legacy {
            assert_eq!(b.peer_id, first, "every listener presents the announced id");
        }
    }

    /// Two engines in one process are two peers: the self-connection guard
    /// and the trackers both tell them apart by the random tail.
    #[test]
    fn two_engines_have_two_identities() {
        assert_ne!(config().peer_id(), config().peer_id());
    }

    /// BEP 20 shape: the eight-byte fingerprint, then twelve printable bytes.
    #[test]
    fn the_peer_id_is_the_fingerprint_then_twelve_alphanumerics() {
        let c = config();
        let id = c.peer_id();
        assert_eq!(&id[..8], c.peer_fingerprint.as_bytes());
        assert!(
            id[8..].iter().all(|b| b.is_ascii_alphanumeric()),
            "{:?}",
            &id[8..]
        );
    }

    /// The engine presents its own identity and nobody else's: a configuration
    /// that names another client in `peer_fingerprint` or `user_agent` is read
    /// without error, and neither value reaches the wire.
    #[test]
    fn the_engine_does_not_read_peer_fingerprint_and_user_agent_from_a_config() {
        let c: EngineConfig =
            toml::from_str("peer_fingerprint = \"-qB5220-\"\nuser_agent = \"qBittorrent/5.2.2\"\n")
                .expect("a config naming another client still loads");
        assert!(
            c.peer_id().starts_with(b"-HY"),
            "peer id {:?}",
            String::from_utf8_lossy(&c.peer_id())
        );
        assert_eq!(c.user_agent, super::user_agent());
    }

    /// A binding may carry its own peer id, but only under the client's own
    /// fingerprint: one naming another client is replaced by the engine's id.
    #[test]
    fn a_binding_cannot_present_another_clients_peer_id() {
        let c: EngineConfig = toml::from_str(
            "[[bindings]]\nlisten_addr = \"127.0.0.1\"\nlisten_port = 6881\n\
             peer_id = \"-qB5220-abcdefghijkl\"\n\
             [[bindings]]\nlisten_addr = \"127.0.0.1\"\nlisten_port = 6882\n",
        )
        .expect("a config naming another client still loads");
        let own = c.peer_id();
        let bound = c.resolved_bindings();
        assert_eq!(bound.len(), 2);
        for b in &bound {
            assert_eq!(
                b.peer_id,
                own,
                "binding {} presents {:?}",
                b.id,
                String::from_utf8_lossy(&b.peer_id)
            );
        }
    }

    /// A per-binding id under the client's own fingerprint is still honoured.
    #[test]
    fn a_binding_keeps_its_own_peer_id_under_the_clients_fingerprint() {
        let c: EngineConfig = serde_json::from_str("{}").expect("empty config");
        let id = format!("{}abcdefghijkl", c.peer_fingerprint);
        let c: EngineConfig = toml::from_str(&format!(
            "[[bindings]]\nlisten_addr = \"127.0.0.1\"\nlisten_port = 6881\npeer_id = \"{id}\"\n"
        ))
        .expect("config");
        assert_eq!(c.resolved_bindings()[0].peer_id, id.as_bytes());
    }
}

#[cfg(test)]
mod fingerprint_tests {
    use super::peer_fingerprint_for;

    /// The whole point: the digits are the version, so they must BE the
    /// version. A fingerprint frozen at 2430 on a 4.25 daemon told every peer
    /// and every tracker a number that was never true.
    #[test]
    fn the_fingerprint_carries_the_real_version() {
        assert_eq!(peer_fingerprint_for("4.25.0"), "-HY4P00-");
        assert_eq!(peer_fingerprint_for("1.2.3"), "-HY1230-");
    }

    /// Always eight bytes, whatever the version: a peer id is 20 bytes with
    /// the first eight spoken for, and a short prefix shifts the random tail
    /// into the client field of whoever reads it.
    #[test]
    fn it_is_always_eight_bytes() {
        for v in ["0.0.0", "4.25.0", "10.0.0", "99.99.99", "", "nonsense"] {
            assert_eq!(peer_fingerprint_for(v).len(), 8, "version {v:?}");
        }
    }

    /// Base 36 runs out at 35. Past that the component is pinned rather than
    /// overflowing into the next character and corrupting the whole field.
    #[test]
    fn a_component_past_base36_is_pinned() {
        assert_eq!(peer_fingerprint_for("40.0.0"), "-HYZ000-");
    }

    /// A version string that is not one must not produce a malformed id.
    #[test]
    fn nonsense_still_yields_a_valid_prefix() {
        let fp = peer_fingerprint_for("not.a.version");
        assert_eq!(fp, "-HY0000-");
    }
}
fn default_user_agent() -> String {
    user_agent()
}

impl EngineConfig {
    /// Whether this engine opens a peer listening port at all.
    pub fn listens(&self) -> bool {
        self.i2p_sam.is_empty()
            && (self.listen_when_proxied || self.socks5_outbound_host.trim().is_empty())
    }

    pub fn load(path: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let data = fs::read_to_string(path)?;
        let mut config: Self = serde_json::from_str(&data)?;
        if config.resume_dir.is_empty() {
            config.resume_dir = format!("{}/resume", config.data_dir);
        }
        fs::create_dir_all(&config.resume_dir).ok();
        Ok(config)
    }

    /// This engine's peer id: the fingerprint, then twelve random characters
    /// drawn once per process. Every caller gets the same twenty bytes.
    pub fn peer_id(&self) -> [u8; 20] {
        *self.session_peer_id.get_or_init(|| self.draw_peer_id())
    }

    fn draw_peer_id(&self) -> [u8; 20] {
        let prefix = self.peer_fingerprint.as_bytes();
        let mut id = [0u8; 20];
        let copy_len = prefix.len().min(8);
        id[..copy_len].copy_from_slice(&prefix[..copy_len]);
        use rand::Rng;
        let mut rng = rand::thread_rng();
        for b in &mut id[copy_len..] {
            *b = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz"
                [rng.gen_range(0..62)];
        }
        id
    }

    pub fn listen_addr(&self) -> String {
        if self.listen_interfaces.is_empty() {
            format!("0.0.0.0:{}", self.listen_port)
        } else {
            self.listen_interfaces.clone()
        }
    }

    /// Where this engine's announces and webseed fetches go, as a proxy URL.
    /// Empty = nowhere in particular: the transport then applies the
    /// process-wide `TYPHON_ANNOUNCE_PROXY` fallback, or goes direct.
    ///
    /// `announce_proxy` when written, otherwise the peer SOCKS5 proxy. The
    /// default matters: an operator who proxies the peers and forgets the
    /// announces has the tracker publish this host's address next to a swarm
    /// connection that carefully hides it, which defeats the proxy entirely.
    /// `socks5h`, not `socks5`: the tracker's name is resolved by the proxy,
    /// so not even the DNS query leaves from here.
    pub fn http_proxy(&self) -> String {
        if !self.i2p_sam.is_empty() {
            return self
                .i2p_session
                .as_ref()
                .map(|s| s.proxy_url())
                .unwrap_or_else(|| "i2p://unavailable".into());
        }
        let explicit = self.announce_proxy.trim();
        if !explicit.is_empty() {
            return explicit.to_string();
        }
        self.socks5_url()
    }

    /// The peer SOCKS5 proxy as a `socks5h://` URL, credentials escaped.
    /// Empty when the engine dials its peers directly.
    pub fn socks5_url(&self) -> String {
        let host = self.socks5_outbound_host.trim();
        if host.is_empty() {
            return String::new();
        }
        let auth = if self.socks5_outbound_user.is_empty() {
            String::new()
        } else {
            format!(
                "{}:{}@",
                userinfo_escape(&self.socks5_outbound_user),
                userinfo_escape(&self.socks5_outbound_pass)
            )
        };
        // A bare v6 literal needs brackets to be a URL authority.
        let host = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.to_string()
        };
        format!("socks5h://{auth}{host}:{}", self.socks5_outbound_port)
    }

    /// The outbound SOCKS5 this engine dials every peer through, if configured.
    fn socks5_outbound(&self) -> Option<std::sync::Arc<crate::peer::Socks5Config>> {
        if !self.i2p_sam.is_empty() {
            // No runtime is a refused loopback port, never direct networking.
            return Some(
                self.i2p_session
                    .as_ref()
                    .map(|s| s.socks())
                    .unwrap_or_else(|| std::sync::Arc::new(("127.0.0.1".into(), 0, None))),
            );
        }
        if self.socks5_outbound_host.trim().is_empty() {
            return None;
        }
        let auth = if self.socks5_outbound_user.is_empty() {
            None
        } else {
            Some((
                self.socks5_outbound_user.clone(),
                self.socks5_outbound_pass.clone(),
            ))
        };
        Some(std::sync::Arc::new((
            self.socks5_outbound_host.clone(),
            self.socks5_outbound_port,
            auth,
        )))
    }

    /// Bindings as configured, plus the `[::]` listener when `enable_ipv6` is
    /// on. The v6 listener is added rather than substituted: the v4 one keeps
    /// every v4 peer, so no address changes shape (see `only_v6`). If a v6
    /// binding was configured by hand we add nothing, the operator already
    /// said what they wanted.
    pub fn resolved_bindings(&self) -> Vec<ResolvedBinding> {
        let mut out = self.configured_bindings();
        if !self.enable_ipv6 || out.iter().any(|b| b.addr.is_ipv6()) {
            return out;
        }
        let port = out
            .first()
            .map(|b| b.addr.port())
            .unwrap_or(self.listen_port);
        let advertised = out.first().map(|b| b.advertised_port).unwrap_or(port);
        let addr = std::net::SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, port));
        let next_id = out.iter().map(|b| b.id).max().map(|m| m + 1).unwrap_or(0);
        out.push(ResolvedBinding {
            id: next_id,
            addr,
            // Same peer_id as the v4 listener: one engine, one identity. The
            // CSV multi-interface path already shares it the same way.
            peer_id: out
                .first()
                .map(|b| b.peer_id)
                .unwrap_or_else(|| self.peer_id()),
            egress: out.first().map(|b| b.egress.clone()).unwrap_or_default(),
            advertised_port: advertised,
            only_v6: true,
        });
        out
    }

    /// Resolve the configured bindings to a concrete list of (SocketAddr, peer_id)
    /// pairs ready for `peer::listen()`. Non-empty `self.bindings` is the source
    /// of truth; otherwise we synthesize one binding per `listen_interfaces` entry
    /// (legacy CSV path) sharing the global `peer_fingerprint`-derived peer_id.
    fn configured_bindings(&self) -> Vec<ResolvedBinding> {
        // New path: explicit bindings.
        if !self.bindings.is_empty() {
            let mut out = Vec::with_capacity(self.bindings.len());
            for b in &self.bindings {
                let addr_str = format!("{}:{}", b.listen_addr, b.listen_port);
                let addr: std::net::SocketAddr = match addr_str.parse() {
                    Ok(a) => a,
                    Err(_) => {
                        // Skip malformed bindings — log handled by caller.
                        continue;
                    }
                };
                // A binding's own id must carry this client's fingerprint: one
                // naming another client gets the engine's id instead, the way
                // `peer_fingerprint` itself is never read from a config. This
                // is also what keeps a torrent one peer across bindings: a
                // torrent presents its own tail under its binding's first
                // eight bytes (`TorrentState::peer_id_or`), the same on all.
                let pid = if b.peer_id.is_empty()
                    || !b.peer_id.starts_with(self.peer_fingerprint.as_str())
                {
                    self.peer_id()
                } else {
                    let mut p = [0u8; 20];
                    let bytes = b.peer_id.as_bytes();
                    let n = bytes.len().min(20);
                    p[..n].copy_from_slice(&bytes[..n]);
                    p
                };
                let advertised = if b.announce_port != 0 {
                    b.announce_port
                } else {
                    b.listen_port
                };
                out.push(ResolvedBinding {
                    id: b.id,
                    addr,
                    peer_id: pid,
                    egress: crate::netpin::Egress {
                        fwmark: b.fwmark,
                        device: self.bind_device.clone(),
                        socks5: self.socks5_outbound(),
                    },
                    advertised_port: advertised,
                    only_v6: false,
                });
            }
            return out;
        }
        // Legacy path: derive bindings from listen_interfaces / listen_port.
        let global_pid = self.peer_id();
        let mut out = Vec::new();
        if self.listen_interfaces.is_empty() {
            if let Ok(addr) =
                format!("0.0.0.0:{}", self.listen_port).parse::<std::net::SocketAddr>()
            {
                let port = addr.port();
                out.push(ResolvedBinding {
                    id: 0,
                    addr,
                    peer_id: global_pid,
                    egress: crate::netpin::Egress {
                        fwmark: 0,
                        device: self.bind_device.clone(),
                        socks5: self.socks5_outbound(),
                    },
                    advertised_port: port,
                    only_v6: false,
                });
            }
        } else {
            for (i, part) in self.listen_interfaces.split(',').enumerate() {
                let s = part.trim();
                if s.is_empty() {
                    continue;
                }
                if let Ok(addr) = s.parse::<std::net::SocketAddr>() {
                    let port = addr.port();
                    out.push(ResolvedBinding {
                        id: i as u32,
                        addr,
                        peer_id: global_pid,
                        egress: crate::netpin::Egress {
                            fwmark: 0,
                            device: self.bind_device.clone(),
                            socks5: self.socks5_outbound(),
                        },
                        advertised_port: port,
                        only_v6: false,
                    });
                }
            }
        }
        out
    }
}

/// Resolved binding: ready-to-use config for one network tunnel. `addr` is
/// the listen socket address; `fwmark` is applied via SO_MARK on tracker
/// dials only (see `Binding::fwmark`).
/// `advertised_port` is the port we tell remote peers about in the BEP-10
/// extension handshake (NAT-PMP external port for Proton WG, equal to
/// addr.port() in the legacy direct-listen case).
#[derive(Debug, Clone)]
pub struct ResolvedBinding {
    pub id: u32,
    pub addr: std::net::SocketAddr,
    pub peer_id: [u8; 20],
    /// Where sockets for this binding must leave by: routing mark and
    /// interface, chosen together. Was a bare fwmark plus a process-wide
    /// device, which stopped working the day one process carried two engines.
    pub egress: crate::netpin::Egress,
    pub advertised_port: u16,
    /// Set IPV6_V6ONLY on the listener. True only for the `[::]` listener we
    /// add for `enable_ipv6`, which sits *beside* the v4 one. Without it the
    /// wildcard v6 socket also accepts v4, and every v4 peer would then show
    /// up as `::ffff:a.b.c.d` — silently breaking every address comparison
    /// downstream (dedup, allowlists, stats). Bindings configured explicitly
    /// keep the previous dual-stack behaviour.
    pub only_v6: bool,
}

#[cfg(test)]
mod proxy_tests {
    use super::EngineConfig;

    fn config(json: &str) -> EngineConfig {
        serde_json::from_str(json).expect("config parses")
    }

    /// ⭐ Announces follow the peers by default. Proxying the swarm and
    /// announcing directly is the setup where the tracker publishes the very
    /// address the proxy hides; `socks5h` so the tracker's name is resolved
    /// by the proxy as well.
    #[test]
    fn announces_default_to_the_peer_proxy_as_socks5h() {
        let c = config(r#"{"socks5_outbound_host":"10.0.0.1","socks5_outbound_port":1080}"#);
        assert_eq!(c.http_proxy(), "socks5h://10.0.0.1:1080");
        assert!(config("{}").http_proxy().is_empty(), "no proxy, no URL");
    }

    #[test]
    fn an_explicit_announce_proxy_wins() {
        let c = config(
            r#"{"socks5_outbound_host":"10.0.0.1","announce_proxy":"socks5h://10.9.9.9:9050"}"#,
        );
        assert_eq!(c.http_proxy(), "socks5h://10.9.9.9:9050");
        assert_eq!(
            c.socks5_url(),
            "socks5h://10.0.0.1:1080",
            "the peers keep theirs"
        );
    }

    /// A password with URL syntax in it must survive the trip into a URL, or
    /// the proxy refuses every announce with an error that names nothing.
    #[test]
    fn credentials_are_escaped_and_v6_hosts_bracketed() {
        let c = config(
            r#"{"socks5_outbound_host":"fd00::1","socks5_outbound_port":1081,
            "socks5_outbound_user":"me","socks5_outbound_pass":"p@ss:w/rd"}"#,
        );
        assert_eq!(
            c.http_proxy(),
            "socks5h://me:p%40ss%3Aw%2Frd@[fd00::1]:1081"
        );
        assert!(
            reqwest::Proxy::all(c.http_proxy()).is_ok(),
            "reqwest accepts it"
        );
    }

    /// Every binding carries the proxy: there is no "v6 only" any more.
    #[test]
    fn every_binding_dials_through_the_proxy() {
        let c = config(r#"{"socks5_outbound_host":"10.0.0.1","enable_ipv6":true}"#);
        let b = c.resolved_bindings();
        assert_eq!(b.len(), 2, "v4 and the added v6 listener");
        assert!(b.iter().all(|b| b.egress.socks5.is_some()));
    }
}
