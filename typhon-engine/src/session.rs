//! Bringing one engine up on the network.
//!
//! Extracted from the engine binary so the two callers cannot drift: the
//! standalone `typhon-engine` process and Hydra 4, which runs race and hoard as
//! two of these inside one process. Everything this touches is per-engine
//! state reached through the manager -- there is no global left here to let one
//! engine decide for the other.

use std::sync::Arc;
use tracing::{error, info, warn};

use crate::config::EngineConfig;
use crate::disk::DiskManager;
use crate::torrent::TorrentManager;

/// Start listening, announcing and discovering for one engine.
///
/// Returns once everything is spawned; the tasks outlive the call.
// A one-off shape; naming it would add an alias that nothing else uses.
#[allow(clippy::type_complexity)]
pub async fn start(
    mgr: Arc<TorrentManager>,
    disk: Arc<DiskManager>,
    config: &EngineConfig,
    listening: Arc<std::sync::atomic::AtomicBool>,
) {
    // Defense in depth for library callers too: an I2P engine cannot start
    // without SAM, or re-enable a direct discovery/listening path by config.
    // Initialize before cloning: OnceLock::clone on an empty cell would draw
    // a second peer ID, separating the listener from the tracker's identity.
    let _ = config.peer_id();
    let mut effective = config.clone();
    if !effective.i2p_sam.is_empty() {
        if effective.i2p_session.is_none() {
            error!("I2P session missing: engine stays offline");
            return;
        }
        effective.dht_enabled = false;
        effective.lsd_enabled = false;
        effective.pex_enabled = false;
        effective.enable_webseed = false;
        effective.enable_ipv6 = true;
        effective.peer_encryption = "allow".into();
        mgr.policy().set_block_mse(true);
        effective.bind_device.clear();
        effective.bindings.clear();
        effective.listen_interfaces.clear();
    }
    let config = &effective;
    // DHT (BEP 5) and PEX (BEP 11) are the two ways this engine finds peers
    // without a tracker. Both default to on and both already skip `private`
    // torrents, but an operator who wants to talk to nothing but their
    // trackers can switch either off per engine.
    // Per engine, not per process: the manager hands this to every torrent it
    // owns, so two engines in one process keep opposite settings.
    mgr.policy().set_pex(config.pex_enabled);
    mgr.policy().set_ipv6(config.enable_ipv6);
    mgr.policy().set_idle_timeout_secs(config.peer_timeout);
    mgr.policy().set_encryption(&config.peer_encryption);
    mgr.policy()
        .set_unknown_hash_limit(config.max_unknown_infohash_per_ip);
    // Engine-wide byte-rate caps, bytes/s (0 = none). Read by nobody until
    // 4.4; the RPC and the binary move them live afterwards.
    mgr.rates().engine.up.set_rate(config.upload_limit);
    mgr.rates().engine.down.set_rate(config.download_limit);
    if !config.pex_enabled {
        info!("[engine] PEX disabled by config: ut_pex is not advertised, and an incoming PEX message is ignored");
    }
    // `bind_interface` where no socket can be pinned (anything but Linux):
    // the engine stays off the network rather than half of it following the
    // tunnel. Its listener, peer dials and announces refuse on their own
    // (`netpin::pin_fd`, `tracker::http::pin_builder`); DHT, LSD and uTP are
    // simply not opened.
    let unpinnable = !crate::netpin::DEVICE_PIN_SUPPORTED && !config.bind_device.trim().is_empty();
    if unpinnable {
        error!(
            "[engine] {} — bind_interface = {:?}: this engine accepts no peer, dials none and announces nothing",
            crate::netpin::UNSUPPORTED,
            config.bind_device.trim()
        );
    }

    // Bootstrap DHT (BEP 5). Non-private torrents will get a get_peers stream
    // that funnels discovered peers into the dial queue.
    //
    // Skipping start() is the whole switch: DHT.get() then stays None, so the
    // track_torrent calls that fire later on add/start/magnet return early by
    // themselves. Nothing else in the engine has to test this flag.
    //
    // Off behind a SOCKS5 proxy whatever `dht_enabled` says (see
    // `dht::dht_policy`); pinned to the engine's device otherwise, so an
    // engine in a tunnel runs its DHT through that tunnel.
    match crate::dht::dht_policy(config) {
        _ if unpinnable => {}
        crate::dht::Discovery::On => {
            let device = Some(config.bind_device.trim()).filter(|d| !d.is_empty());
            if let Some(session) = crate::dht::DhtSession::start(device).await {
                session.set_follow_seeds(config.dht_follow_seeds);
                // Announce where the outside reaches us (the NAT-PMP external
                // port, else the listener), asked again at every lookup and
                // every `PORT_CHECK`. Weak: the manager owns this session.
                let weak = Arc::downgrade(&mgr);
                let configured = config.listen_port;
                session.set_announce_port(move || {
                    weak.upgrade()
                        .and_then(|m| crate::dht::engine_port(&m, configured))
                });
                mgr.set_dht(session);
            }
            for t in mgr.all().iter() {
                // Stopped torrents stay off the DHT until they are started again;
                // tracking them here would resurrect the very tasks stop_torrent kills.
                if t.is_paused.load(std::sync::atomic::Ordering::Relaxed) {
                    continue;
                }
                mgr.track_in_dht(t.clone());
            }
        }
        crate::dht::Discovery::Off(why) if why == crate::dht::OFF_BY_CONFIG => {
            info!("[engine] DHT disabled by config: no bootstrap, no get_peers, no peer discovery outside the trackers");
        }
        crate::dht::Discovery::Off(why) => {
            warn!(
                "[engine] DHT {}; PEX stays on (it rides the proxied peer connections)",
                why
            );
        }
    }
    // Local Service Discovery (BEP 14), only if `dht::lsd_policy` says so: it
    // is UDP multicast, which no SOCKS5 proxy carries. Pinned to the engine's
    // device like the DHT; a socket that cannot join leaves LSD off, nothing
    // else.
    if !unpinnable {
        crate::lsd::start(mgr.clone(), config).await;
    }

    // BEP 19 webseed. Started after the resume load so the very first scan
    // already sees the whole catalogue.
    crate::webseed::start(mgr.clone(), config);

    // One uTP socket on the same UDP port as TCP listen_port (qBittorrent
    // default), for outgoing (dial fallback) and incoming (its accept loop).
    let listen_port = config.listen_port;
    // Before ANY socket is opened: every one of them is pinned to this device.
    // The device travels inside each binding's Egress rather than a global, so
    // a process carrying two engines pins each one to its own tunnel.
    let egress = crate::netpin::Egress {
        fwmark: 0,
        device: config.bind_device.clone(),
        socks5: None,
    };
    if let Some(dev) = egress.device() {
        info!("[engine] every socket is pinned to device {}", dev);
    }
    // Said once, at startup, because the consequences are not visible
    // anywhere else: a peer the proxy cannot reach is simply never dialled.
    if !config.socks5_outbound_host.trim().is_empty() {
        info!(
            "[engine] every outbound peer connection goes through SOCKS5 {}:{}; a dial the proxy refuses is dropped, never retried directly",
            config.socks5_outbound_host, config.socks5_outbound_port
        );
        info!("[engine] outbound uTP is OFF for this engine: SOCKS5 without UDP ASSOCIATE cannot carry it (incoming uTP still accepted)");
    }
    let http_proxy = config.http_proxy();
    if !http_proxy.is_empty() {
        info!("[engine] tracker announces and webseed fetches go through {}; udp:// trackers are skipped (the proxy carries TCP only)", crate::tracker::http::redact_proxy(&http_proxy));
    }

    // The PROXY v2 allowlist belongs to the engine: set here, where both the
    // standalone binary and Hydra bring an engine up, so neither can forget
    // it. Hydra did: its listener never started, and had it started it would
    // have trusted nothing but the built-in private ranges.
    let trusted: Vec<std::net::IpAddr> = config
        .proxy_v2_trusted_sources
        .iter()
        .filter_map(|s| {
            match s
                .trim()
                .trim_start_matches('[')
                .trim_end_matches(']')
                .parse()
            {
                Ok(ip) => Some(ip),
                Err(_) => {
                    warn!(
                        "[engine] proxy_v2_trusted_sources: {:?} is not an IP address, ignored",
                        s
                    );
                    None
                }
            }
        })
        .collect();
    if !trusted.is_empty() {
        info!(
            "[engine] trusting {} extra PROXY v2 source(s): {:?}",
            trusted.len(),
            trusted
        );
        mgr.set_trusted_proxy_sources(trusted);
    }
    // `trusted_proxies`, when present, replaces the built-in rule. The Hydra
    // config refuses a bad entry at load; the standalone engine is told here,
    // and then trusts no one rather than the private ranges.
    if let Some(list) = &config.trusted_proxies {
        match crate::peer::proxy_protocol::parse_trusted_proxies(list) {
            Ok(cidrs) => {
                info!(
                    "[engine] PROXY v2 headers are believed from {} listed source(s) only",
                    cidrs.len()
                );
                mgr.set_trusted_proxies(cidrs);
            }
            Err(e) => {
                warn!("[engine] {e}: no PROXY v2 source is trusted");
                mgr.set_trusted_proxies(Vec::new());
            }
        }
    }
    // TYPHON_DISABLE_UTP=1 skips uTP entirely, incoming included. An engine
    // with a SOCKS5 proxy no longer needs it to stay hidden: its OUTBOUND uTP
    // is refused in `tracker::open_peer` whatever this says. What is left is
    // incoming uTP, which only answers a peer that already found us.
    // The socket sits in a handle a listen-port rebind replaces
    // (`peer::UtpHandle`), so the port moves for uTP as it does for TCP.
    let no_listen = !config.listens();
    if let Some(i2p) = &config.i2p_session {
        i2p.listen(
            mgr.clone(),
            disk.clone(),
            config.peer_id(),
            listening.clone(),
        );
    }
    if no_listen && !config.i2p_sam.is_empty() {
        info!("[engine] I2P-only: SAM accepts the peers; no TCP, uTP or PROXY v2 peer port is opened on the host");
    } else if no_listen {
        info!("[engine] listen_when_proxied = false: behind the SOCKS5 proxy no port is opened for incoming peers (TCP, uTP, PROXY v2)");
    }
    let utp = if std::env::var("TYPHON_DISABLE_UTP")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
    {
        info!("[engine] uTP disabled via TYPHON_DISABLE_UTP — TCP-only dial+listen");
        crate::peer::UtpHandle::off()
    } else if unpinnable || no_listen {
        crate::peer::UtpHandle::off()
    } else {
        match crate::peer::UtpHandle::bind(listen_port, egress.device()).await {
            Ok(h) => {
                info!("[engine] uTP socket bound on 0.0.0.0:{}", listen_port);
                h
            }
            // The message always said "refusing to open it"; 4.3 then opened
            // it anyway with no device, so an interface missing at startup (a
            // tunnel not up yet) sent every uTP dial out by the default route.
            // Refused for real now: TCP-only until a restart finds the device.
            Err(e) => {
                error!("[engine] {} — uTP disabled rather than leak the default route; restart once the interface is up", e);
                crate::peer::UtpHandle::off()
            }
        }
    };
    let utp_socket = utp.get();

    // Start TCP listener for incoming peers (+ uTP accept loop if socket bound)
    // Multi-binding: each binding has its own peer_id and (addr, port); for a
    // torrent only its fingerprint is used, the tail being the torrent's
    // (`TorrentState::peer_id_or`), so a torrent is one peer on all. Empty
    // `bindings` in config falls back to legacy single-binding from
    // listen_interfaces / listen_port / peer_fingerprint.
    let resolved_bindings = config.resolved_bindings();
    if resolved_bindings.is_empty() {
        error!("[engine] no resolvable bindings — engine cannot accept peers");
    } else {
        info!(
            "[engine] resolved {} binding(s) for peer listeners",
            resolved_bindings.len()
        );
    }
    let tm = mgr.clone();
    let dm = disk.clone();
    let utp_for_listen = utp.clone();
    let bindings_for_listen = resolved_bindings.clone();
    let listening_for_listen = listening.clone();
    if !no_listen {
        tokio::spawn(async move {
            let flag = listening_for_listen.clone();
            if let Err(e) = crate::peer::listen(
                bindings_for_listen,
                listen_port,
                tm,
                dm,
                utp_for_listen,
                flag,
            )
            .await
            {
                // Lower it again: the engine is up, holds its catalogue and answers
                // the API, and accepts no peer at all. That state has a name now
                // instead of being a line of ERROR under two lines of INFO saying
                // the opposite.
                listening_for_listen.store(false, std::sync::atomic::Ordering::Relaxed);
                error!("[engine] peer listener failed: {}", e);
            }
        });
    }

    // Optional PROXY v2 listener: a relay (haproxy on a VPS, say) forwards
    // incoming peers here with their real address in a PROXY v2 header.
    // It presents the FIRST binding's peer id and leaves by its egress: the
    // peer reached us through the same engine the tracker lists, so it must
    // see the same identity, and the replies must take the same tunnel.
    // `config.peer_id()` was right only for an engine without bindings.
    if let (false, Some(pv2_port), Some(first)) = (
        no_listen,
        config.listen_port_proxy_v2.filter(|p| *p != 0),
        resolved_bindings.first(),
    ) {
        let tm = mgr.clone();
        let dm = disk.clone();
        let pid = first.peer_id;
        let pv2_egress = first.egress.clone();
        let u = utp_socket.clone();
        let bind_addr = config.listen_addr_proxy_v2.clone().unwrap_or_default();
        tokio::spawn(async move {
            if let Err(e) =
                crate::peer::listen_proxy_v2(bind_addr, pv2_port, tm, dm, pid, pv2_egress, u).await
            {
                error!("[engine] proxy-v2 listener failed: {}", e);
            }
        });
    }

    // Start the outbound dial queue consumer (with uTP socket for outgoing
    // fallback). Announces themselves belong to the Go control plane.
    // Multi-binding: dial queue consumer hashes peer addr → picks one binding,
    // source-binds outbound TcpSocket on that binding's listen_addr. Single
    // binding collapses to the legacy single-source-IP behavior.
    let dm2 = disk.clone();
    // Connection ceiling: honoured from here on. This key has been in the
    // config (and echoed by get_config) since long before anything read it,
    // so an existing install may already carry a value that has never taken
    // effect -- it starts biting at this upgrade.
    mgr.limiter().set_max_connections(config.max_connections);
    mgr.limiter()
        .set_max_dials_per_sec(config.max_dials_per_sec);
    let budget = match config.piece_memory_mb {
        0 => crate::torrent::piece_picker::default_budget(),
        // Saturating: a figure past what a u64 of bytes holds is "as much as
        // there is", not the few bits a plain shift would leave of it.
        mb => mb.saturating_mul(1 << 20),
    };
    mgr.piece_mem().set_budget(budget);
    tracing::info!(budget_mb = budget >> 20, "download memory budget");
    crate::tracker::start_announce_loop(
        dm2,
        resolved_bindings.clone(),
        utp.clone(),
        config.max_dials_per_sec,
        mgr.limiter().clone(),
        mgr.clone(),
    );

    // The choker: spawned always, OFF unless `choking = true`. It was removed
    // outright in 2.4.13-typhon -- ticking every 10 s and choking all but the
    // top four peers of every seeding torrent (~13k on the hoard) churned the
    // peers into a ~300 ceiling instead of ~11k sustained -- and is back as
    // an opt-in, read live each tick (see `choking::choking_loop`).
    mgr.policy().set_choking(config.choking);
    mgr.policy()
        .set_unchoke_slots(config.max_uploads_per_torrent as i64);
    mgr.policy().set_max_uploads(config.max_uploads as i64);
    tokio::spawn(crate::peer::choking::choking_loop(mgr.clone()));

    info!(
        "[engine] session started, listen={}, upload_limit={} B/s, download_limit={} B/s, peer_timeout={}s, resume_dir={}",
        config.listen_addr(),
        config.upload_limit,
        config.download_limit,
        mgr.policy().idle_timeout().as_secs(),
        config.resume_dir,
    );

    // Rate tracking tick, once a second: the page pushes a status frame every
    // second, and a 2 s tick left every other frame repeating the last figure,
    // so the speeds on screen moved at half the rate of everything around them.
    let tm_rate = mgr.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            tm_rate.update_rates();
            crate::torrent::piece_bytes::trim_spare_blocks();
        }
    });

    // Push-based stats snapshot emitter (every 1s, delta-filtered).
    // Replaces Go's `list_torrents` polling every 2s — cuts ~4-8% CPU spent
    // on 13k-torrent JSON serialization (see crate::rpc::events docs).
    let tm_stats = mgr.clone();
    tokio::spawn(async move {
        use std::collections::HashMap;
        use std::sync::atomic::Ordering;
        // The last stamp is the tick the torrent was last seen on: a removed
        // torrent stops being seen, and its entry goes at the next purge
        // instead of staying for the life of the process.
        let mut last: HashMap<[u8; 20], (u64, u64, u8, usize, usize, u64, u64, bool)> =
            HashMap::new();
        let mut tick: u64 = 0;
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            // Skip the whole scan when nobody listens — saves 13k atomic loads
            // per second on a system with no subscribers.
            if tm_stats.bus().receiver_count() == 0 {
                continue;
            }
            tick += 1;
            let mut changed: Vec<crate::rpc::events::TorrentStatsMini> = Vec::new();
            for t in tm_stats.all().iter() {
                let ih = t.info_hash;
                let ul = t.total_uploaded.load(Ordering::Relaxed);
                let dl = t.total_downloaded.load(Ordering::Relaxed);
                // As the listing words it: a torrent that lacks only its
                // skipped files seeds.
                let st = if t.is_partial_seed() {
                    crate::torrent::meta::TorrentStatus::Seeding as u8
                } else {
                    t.status.load(Ordering::Relaxed)
                };
                let peers = t.peers_connected.load(Ordering::Relaxed);
                let interested = t.peers_interested.load(Ordering::Relaxed);
                // A check moves the figure the list shows: sent when it does,
                // and once more when the check ends (the figure goes to null).
                let checking = crate::rpc::dispatch::checking_progress(t);
                let check_queued = checking.is_some() && t.waiting_for_check();
                let ck = match checking {
                    Some(_) => {
                        1 + (u64::from(check_queued) << 1)
                            + (u64::from(t.recheck_done.load(Ordering::Relaxed)) << 2)
                    }
                    None => 0,
                };
                let urate = t.upload_rate.get();
                let drate = t.download_rate.get();
                let moving = urate > 0 || drate > 0;
                let moved = match last.get_mut(&ih) {
                    Some(prev) => {
                        prev.5 = tick;
                        let (pul, pdl, pst, pp, pi, _, pck, pmoving) = *prev;
                        ul != pul
                            || dl != pdl
                            || st != pst
                            || peers != pp
                            || interested != pi
                            || ck != pck
                            // The rate drops to zero a tick after the counters
                            // stop, so nothing else would say so: the row kept
                            // its last non-zero rate until a refetch.
                            || moving != pmoving
                    }
                    None => true, // first-time entry always sent
                };
                if moved {
                    // Live progress so the UI's progress column streams (0..1);
                    // seeders / seed-mode (no picker) are complete by definition.
                    let progress: f32 = if st == crate::torrent::meta::TorrentStatus::Seeding as u8
                    {
                        1.0
                    } else if let Some(pk) = t.picker.get() {
                        let (held, all) = pk.lock().unwrap().wanted_progress();
                        if all > 0 {
                            held as f32 / all as f32
                        } else {
                            0.0
                        }
                    } else {
                        1.0
                    };
                    changed.push(crate::rpc::events::TorrentStatsMini {
                        info_hash: crate::torrent::hex_encode(&ih),
                        status: st,
                        total_uploaded: ul,
                        total_downloaded: dl,
                        upload_rate: urate,
                        download_rate: drate,
                        peers_connected: peers as u32,
                        peers_interested: interested as u32,
                        progress,
                        checking_progress: checking.map(|c| c as f32),
                        check_queued,
                    });
                    last.insert(ih, (ul, dl, st, peers, interested, tick, ck, moving));
                }
            }
            if tick.is_multiple_of(300) {
                last.retain(|_, e| e.5 == tick);
            }
            if !changed.is_empty() {
                tm_stats
                    .bus()
                    .publish(crate::rpc::events::Event::StatsSnapshot { torrents: changed });
            }
        }
    });

    // Unseeded peers count (every 30s — O(N) scan too expensive for tight loop)
    let tm_unseeded = mgr.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            tm_unseeded.update_unseeded_count();
        }
    });

    // Persist completions as they happen, not on the next sweep.
    // Taken before the spawn, not inside it: the receiver exists once per
    // engine, and a task spawned only to find it already taken would sit there
    // for the life of the process doing nothing.
    if let Some(mut rx) = mgr.take_completion_receiver() {
        let tm_done = mgr.clone();
        tokio::spawn(async move {
            while let Some(ih) = rx.recv().await {
                // An fsync and a SQLite write: off the async workers.
                let tm = tm_done.clone();
                let _ = tokio::task::spawn_blocking(move || tm.on_completed(&ih)).await;
            }
        });
    }

    spawn_resume_sweeps(mgr.clone(), config.resume_fast_secs);
}

/// Default of `resume_fast_secs`: seconds between the quick resume passes
/// over the downloads that moved (0 = off: only the full sweep, every 5 min). A kill -9 costs at most this
/// much progress instead of five minutes of it.
pub const RESUME_FAST_SECS: u64 = 60;

/// The two resume sweeps: the full one every 5 min, and (if `fast_secs` > 0)
/// a quick one over the downloads that have moved.
pub fn spawn_resume_sweeps(mgr: Arc<TorrentManager>, fast_secs: u64) {
    // The quick pass: only the downloads whose progress moved since their
    // last save. Costs the incomplete index, not the catalogue.
    if fast_secs > 0 {
        let tm = mgr.clone();
        tokio::spawn(async move {
            loop {
                if !crate::stop::global()
                    .sleep(std::time::Duration::from_secs(fast_secs))
                    .await
                {
                    return;
                }
                let tm = tm.clone();
                let _ = tokio::task::spawn_blocking(move || tm.save_downloading_resume()).await;
            }
        });
    }
    let tm3 = mgr;
    tokio::spawn(async move {
        loop {
            // A sweep that has started runs to its end; none starts once the
            // stop has begun, so the final flush is the only writer.
            if !crate::stop::global()
                .sleep(std::time::Duration::from_secs(300))
                .await
            {
                return;
            }
            // Syncs the files written since the last sweep, then commits:
            // blocking work, kept off the async workers.
            let tm = tm3.clone();
            let _ = tokio::task::spawn_blocking(move || tm.save_all_resume()).await;
        }
    });
}
