use super::*;

struct Router {
    at: SocketAddr,
    log: Arc<Mutex<Vec<String>>>,
    stop: CancellationToken,
}
impl Drop for Router {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}
async fn router(body: Vec<u8>) -> Router {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let log = Arc::new(Mutex::new(Vec::new()));
    let stop = CancellationToken::new();
    let (events, cancel) = (log.clone(), stop.clone());
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = tokio::select! { _ = cancel.cancelled() => break, v = listener.accept() => v.unwrap() };
            let (events, body, cancel) = (events.clone(), body.clone(), cancel.clone());
            tokio::spawn(async move {
                tokio::select! { _ = cancel.cancelled() => {}, _ = async {
                    assert_eq!(line(&mut socket).await.unwrap(), "HELLO VERSION MIN=3.1 MAX=3.1");
                    socket.write_all(b"HELLO REPLY RESULT=OK VERSION=3.1\n").await.unwrap();
                    let cmd = line(&mut socket).await.unwrap();
                    events.lock().unwrap().push(cmd.clone());
                    if cmd.starts_with("SESSION CREATE ") {
                        socket.write_all(b"SESSION STATUS RESULT=OK DESTINATION=PRIVATE-KEY-NEVER-LOG\n").await.unwrap();
                        assert_eq!(line(&mut socket).await.unwrap(), "NAMING LOOKUP NAME=ME");
                        socket.write_all(format!("NAMING REPLY RESULT=OK NAME=ME VALUE={}\n", "A".repeat(516)).as_bytes()).await.unwrap();
                        while let Ok(query) = line(&mut socket).await {
                            events.lock().unwrap().push(query.clone());
                            assert!(query.starts_with("NAMING LOOKUP "));
                            if query == "NAMING LOOKUP NAME=slow.i2p" {
                                // Split a late reply across the caller deadline.
                                socket.write_all(b"NAMING REPLY RESULT=OK VALUE=").await.unwrap();
                                tokio::time::sleep(TIMEOUT + Duration::from_secs(1)).await;
                                socket.write_all(format!("{}\n", "D".repeat(516)).as_bytes()).await.unwrap();
                            } else {
                                socket.write_all(format!("NAMING REPLY RESULT=OK VALUE={}\n", "B".repeat(516)).as_bytes()).await.unwrap();
                            }
                        }
                        return;
                    }
                    assert!(!cmd.starts_with("NAMING LOOKUP "), "lookup must use the established session");
                    if cmd.starts_with("STREAM ACCEPT ") {
                        // Deliberately coalesced with the peer wire bytes.
                        socket.write_all(format!("STREAM STATUS RESULT=OK\n{}\nwire-first-bytes", "C".repeat(516)).as_bytes()).await.unwrap();
                        let _ = socket.read_u8().await;
                    } else {
                        assert!(cmd.starts_with("STREAM CONNECT "), "{cmd}");
                        if field(&cmd, "DESTINATION=") == Some("H".repeat(516).as_str()) {
                            std::future::pending::<()>().await;
                        }
                        socket.write_all(b"STREAM STATUS RESULT=OK\n").await.unwrap();
                        let mut first = [0; 4];
                        socket.read_exact(&mut first).await.unwrap();
                        if &first == b"GET " {
                            let rest = http_line(&mut socket).await.unwrap();
                            events.lock().unwrap().push(format!("GET {rest}"));
                            while !http_line(&mut socket).await.unwrap().is_empty() {}
                            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len()).as_bytes()).await.unwrap();
                            socket.write_all(&body).await.unwrap();
                        } else {
                            socket.write_all(&first).await.unwrap();
                            let _ = tokio::io::copy_bidirectional(&mut socket, &mut tokio::io::duplex(1).0).await;
                        }
                    }
                } => {} }
            });
        }
    });
    Router { at, log, stop }
}
// SAM line() deliberately refuses CR, while HTTP lines end in CRLF.
async fn http_line(s: &mut TcpStream) -> std::io::Result<String> {
    let mut out = Vec::new();
    loop {
        let b = s.read_u8().await?;
        if b == b'\n' {
            break;
        }
        if b != b'\r' {
            out.push(b);
        }
    }
    String::from_utf8(out).map_err(|_| invalid("HTTP line"))
}
async fn connect_handle(
    s: &Session,
    addr: SocketAddr,
) -> std::io::Result<tokio_socks::tcp::Socks5Stream<TcpStream>> {
    tokio_socks::tcp::Socks5Stream::connect_with_password(
        s.peer_proxy,
        addr,
        "hydranos",
        &s.password,
    )
    .await
    .map_err(std::io::Error::other)
}

#[tokio::test]
async fn i2p_trackers_and_peer_streams_use_the_same_sam_session() {
    let mut body = b"d8:intervali1800e5:peers32:".to_vec();
    body.extend_from_slice(&[7; 32]);
    body.push(b'e');
    let router = router(body).await;
    let session = Session::start(&router.at.to_string()).await.unwrap();
    let result = crate::tracker::http::announce_on(
        "http://tracker.i2p/announce",
        &[255; 20],
        b"-HY0001-abcdefghijkl",
        1234,
        0,
        0,
        10,
        "started",
        "",
        &session.proxy_url(),
    )
    .await
    .unwrap();
    assert_eq!(result.peers.len(), 1);
    let mut peer = connect_handle(&session, result.peers[0]).await.unwrap();
    peer.write_all(b"ping").await.unwrap();
    let mut reply = [0; 4];
    peer.read_exact(&mut reply).await.unwrap();
    assert_eq!(&reply, b"ping");
    let log = router.log.lock().unwrap();
    let id = log
        .iter()
        .find(|s| s.starts_with("SESSION CREATE "))
        .and_then(|s| field(s, "ID="))
        .unwrap();
    assert_eq!(
        log.iter()
            .filter(|s| s.starts_with("STREAM CONNECT ") && field(s, "ID=") == Some(id))
            .count(),
        2
    );
    let get = log.iter().find(|s| s.starts_with("GET ")).unwrap();
    assert!(get.contains("info_hash=%FF%FF"), "binary hash preserved");
    assert!(get.contains("port=6881"));
    assert!(!get.contains("port=1234"));
    assert!(get.contains(&format!("ip={}.i2p", session.destination)));
}

#[tokio::test]
async fn i2p_refuses_clearnet_and_unknown_peer_handles_without_contacting_sam() {
    let router = router(Vec::new()).await;
    let session = Session::start(&router.at.to_string()).await.unwrap();
    assert!(crate::tracker::http::send_announce_on(
        "http://127.0.0.1:1/announce",
        "test",
        crate::tracker::http::IpMode::Auto,
        "",
        &session.proxy_url()
    )
    .await
    .is_err());
    let direct = tokio_socks::tcp::Socks5Stream::connect_with_password(
        session.proxy,
        ("example.com", 80),
        "hydranos",
        &session.password,
    )
    .await;
    assert!(direct.is_err());
    assert!(connect_handle(&session, "127.0.0.1:80".parse().unwrap())
        .await
        .is_err());
    assert!(connect_handle(&session, "[fd00::1]:6881".parse().unwrap())
        .await
        .is_err());
    assert!(!router
        .log
        .lock()
        .unwrap()
        .iter()
        .any(|s| s.starts_with("STREAM CONNECT")));
}

#[tokio::test]
async fn i2p_inbound_does_not_consume_the_first_wire_bytes() {
    let router = router(Vec::new()).await;
    let session = Session::start(&router.at.to_string()).await.unwrap();
    let listening = std::sync::atomic::AtomicBool::new(false);
    let (mut stream, addr) = session.accept(&listening).await.unwrap();
    assert!(listening.load(std::sync::atomic::Ordering::Relaxed));
    assert!(addr.is_ipv6());
    let mut bytes = [0; 16];
    stream.read_exact(&mut bytes).await.unwrap();
    assert_eq!(&bytes, b"wire-first-bytes");
}

#[tokio::test]
async fn i2p_sessions_are_isolated_and_disconnect_fails_closed() {
    let router = router(Vec::new()).await;
    let a = Session::start(&router.at.to_string()).await.unwrap();
    let b = Session::start(&router.at.to_string()).await.unwrap();
    assert_ne!(a.id, b.id);
    assert_ne!(a.proxy_url(), b.proxy_url());
    let peer = a
        .register(&format!("{}.b32.i2p", base32(&[3; 32])))
        .unwrap();
    assert!(connect_handle(&b, peer).await.is_err());
    router.stop.cancel();
    tokio::time::timeout(Duration::from_secs(2), async {
        while !a.stopped() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(announce_url(&a.proxy_url(), "http://tracker.i2p/announce").is_err());
    assert!(connect_handle(&a, peer).await.is_err());
}

#[tokio::test]
async fn i2p_compact_and_noncompact_peers_never_become_ip_endpoints() {
    let router = router(Vec::new()).await;
    let s = Session::start(&router.at.to_string()).await.unwrap();
    let proxy = s.proxy_url();
    assert!(peers(b"d5:peers6:123456e", &proxy).is_err());
    let dest = "D".repeat(516);
    let body = format!("d5:peersld2:ip520:{dest}.i2ped2:ip9:127.0.0.14:porti80eeee");
    assert_eq!(peers(body.as_bytes(), &proxy).unwrap().unwrap().len(), 1);
    assert!(peers(b"d5:peers0:e", &proxy).unwrap().unwrap().is_empty());
    assert!(peers(b"d5:peers0:e", "socks5h://127.0.0.1:9999")
        .unwrap()
        .is_none());
    assert_eq!(base32(&[0; 32]), "a".repeat(52));
}

#[test]
fn i2p_endpoint_validation_rejects_host_dns_and_bad_ports() {
    assert!(endpoint("127.0.0.1:7656").is_ok());
    assert!(endpoint("[::1]:7656").is_ok());
    for input in [
        "router:7656",
        "127.0.0.1:0",
        "0.0.0.0:7656",
        "127.0.0.1:7656\\nINJECT",
    ] {
        assert!(endpoint(input).is_err());
    }
}

#[tokio::test]
async fn i2p_wire_handshake_disables_ip_based_fast_extension() {
    use crate::peer::{handshake, transport::PeerTransport};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (a, b) = tokio::join!(
        TcpStream::connect(listener.local_addr().unwrap()),
        listener.accept()
    );
    let mut a = PeerTransport::I2p(a.unwrap());
    let mut b = PeerTransport::I2p(b.unwrap().0);
    let (out, inc) = tokio::join!(
        handshake::outgoing(&mut a, &[9; 20], b"-HY0001-abcdefghijkl"),
        handshake::incoming(&mut b, b"-HY0001-ABCDEFGHIJKL", |ih| *ih == [9; 20])
    );
    let (out, inc) = (out.unwrap(), inc.unwrap());
    assert!(!out.fast_extension && !inc.fast_extension);
    assert!(out.extended_protocol && inc.extended_protocol);
    a.write_all(b"data").await.unwrap();
    let mut got = [0; 4];
    b.read_exact(&mut got).await.unwrap();
    assert_eq!(&got, b"data");
}

#[tokio::test]
async fn i2p_sam_error_does_not_echo_private_keys_and_lines_are_bounded() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        let _ = line(&mut s).await;
        s.write_all(b"HELLO REPLY RESULT=I2P_ERROR DESTINATION=PRIVATE-KEY\n")
            .await
            .unwrap();
    });
    let error = Session::start(&at.to_string()).await.unwrap_err();
    assert!(!error.contains("PRIVATE-KEY"));
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        let _ = line(&mut s).await;
        let _ = s.write_all(&vec![b'A'; MAX_LINE + 1]).await;
    });
    assert!(Session::start(&at.to_string())
        .await
        .unwrap_err()
        .contains("limit"));
}

#[tokio::test]
async fn i2p_engine_start_never_opens_classic_listeners_or_discovery() {
    let router = router(Vec::new()).await;
    let session = Session::start(&router.at.to_string()).await.unwrap();
    let root = std::env::temp_dir().join(format!(
        "hydranos-i2p-engine-{:016x}",
        rand::random::<u64>()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let disk = Arc::new(crate::disk::DiskManager::new(8));
    let manager = Arc::new(crate::torrent::TorrentManager::new(
        root.to_string_lossy().into(),
        root.join("resume").to_string_lossy().into(),
        disk.clone(),
    ));
    let held = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut cfg:crate::config::EngineConfig=serde_json::from_value(serde_json::json!({"i2p_sam":router.at.to_string(),"listen_port":held.local_addr().unwrap().port(),"dht_enabled":true,"pex_enabled":true,"lsd_enabled":true,"enable_webseed":true,"peer_encryption":"require"})).unwrap();
    cfg.i2p_session = Some(session.clone());
    let listening = Arc::new(std::sync::atomic::AtomicBool::new(false));
    crate::session::start(manager.clone(), disk, &cfg, listening.clone()).await;
    assert!(manager.dht().is_none());
    assert!(!manager.policy().pex());
    assert!(manager.policy().block_mse());
    assert_eq!(
        manager.policy().encryption(),
        crate::peer::extension::Encryption::Allow
    );
    assert!(manager
        .rebind_listener(held.local_addr().unwrap().port())
        .await
        .is_err());
    tokio::time::timeout(Duration::from_secs(2), async {
        while !listening.load(std::sync::atomic::Ordering::Relaxed) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    session.close();
    tokio::time::timeout(Duration::from_secs(2), async {
        while listening.load(std::sync::atomic::Ordering::Relaxed) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn session_config_clone_keeps_the_listener_and_announce_peer_id_identical() {
    let root =
        std::env::temp_dir().join(format!("hydranos-peer-id-{:016x}", rand::random::<u64>()));
    std::fs::create_dir_all(&root).unwrap();
    let disk = Arc::new(crate::disk::DiskManager::new(8));
    let manager = Arc::new(crate::torrent::TorrentManager::new(
        root.to_string_lossy().into(),
        root.join("resume").to_string_lossy().into(),
        disk.clone(),
    ));
    let bytes =
        b"d4:infod6:lengthi1e4:name1:x12:piece lengthi16384e6:pieces20:AAAAAAAAAAAAAAAAAAAAee";
    let (ih, _) = manager
        .add_torrent_bytes(bytes, root.to_str().unwrap(), false, true)
        .unwrap();
    let torrent = manager.get(&ih).unwrap();
    let held = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = held.local_addr().unwrap().port();
    drop(held);
    let cfg:crate::config::EngineConfig=serde_json::from_value(serde_json::json!({"listen_port":port,"listen_interfaces":format!("127.0.0.1:{port}"),"dht_enabled":false,"lsd_enabled":false,"pex_enabled":false,"enable_webseed":false})).unwrap();
    let listening = Arc::new(std::sync::atomic::AtomicBool::new(false));
    crate::session::start(manager, disk, &cfg, listening.clone()).await;
    tokio::time::timeout(Duration::from_secs(2), async {
        while !listening.load(std::sync::atomic::Ordering::Relaxed) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let mut peer = crate::peer::transport::PeerTransport::Tcp(
        TcpStream::connect(("127.0.0.1", port)).await.unwrap(),
    );
    let response = crate::peer::handshake::outgoing(&mut peer, &ih, b"-HY0001-abcdefghijkl")
        .await
        .unwrap();
    // The torrent's own id under the engine's: what its trackers are told
    // (`TorrentState::peer_id_or`, the announce runner's `torrent_peer_id`).
    assert_eq!(
        response.peer_id,
        torrent.peer_id_or(cfg.peer_id()),
        "the tracker must announce the ID returned by the listener"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn i2p_lookup_timeout_preserves_session_and_drains_a_partial_late_reply() {
    let router = router(Vec::new()).await;
    let session = Session::start(&router.at.to_string()).await.unwrap();
    // Keep an established stream open across the failed lookup.
    let mut existing = session.connect(&"C".repeat(516)).await.unwrap();
    tokio::time::pause();
    let s = session.clone();
    let slow = tokio::spawn(async move { s.connect("slow.i2p").await });
    while !router
        .log
        .lock()
        .unwrap()
        .iter()
        .any(|q| q == "NAMING LOOKUP NAME=slow.i2p")
    {
        tokio::task::yield_now().await;
    }
    tokio::time::advance(TIMEOUT + Duration::from_millis(100)).await;
    assert!(slow
        .await
        .unwrap()
        .unwrap_err()
        .to_string()
        .contains("timed out"));
    assert!(
        !session.stopped(),
        "a lookup timeout must not cancel the identity"
    );
    existing.write_all(b"ping").await.unwrap();
    let mut echoed = [0; 4];
    existing.read_exact(&mut echoed).await.unwrap();
    assert_eq!(&echoed, b"ping");
    tokio::time::advance(Duration::from_secs(2)).await;
    tokio::time::resume();
    let mut next = session.connect("next.i2p").await.unwrap();
    next.write_all(b"pong").await.unwrap();
    next.read_exact(&mut echoed).await.unwrap();
    assert_eq!(&echoed, b"pong");
    let events = router.log.lock().unwrap();
    let connect = events
        .iter()
        .rev()
        .find(|q| q.starts_with("STREAM CONNECT "))
        .unwrap();
    assert_eq!(
        field(connect, "DESTINATION="),
        Some("B".repeat(516).as_str()),
        "the late reply must not satisfy the next lookup"
    );
    assert_eq!(
        events
            .iter()
            .filter(|q| q.starts_with("SESSION CREATE "))
            .count(),
        1
    );
}

#[test]
fn i2p_sam_is_normalized_when_engine_config_is_deserialized() {
    for (raw, expected) in [(" \t ", ""), (" 127.0.0.1:7656 ", "127.0.0.1:7656")] {
        let config: crate::config::EngineConfig =
            serde_json::from_value(serde_json::json!({"i2p_sam":raw})).unwrap();
        assert_eq!(config.i2p_sam, expected);
        assert_eq!(config.listens(), expected.is_empty());
        let config: crate::config::EngineConfig =
            toml::from_str(&format!("i2p_sam = {raw:?}\n")).unwrap();
        assert_eq!(config.i2p_sam, expected);
    }
}

#[tokio::test]
async fn i2p_silent_sam_hello_fails_within_five_seconds() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let (seen, waiting) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        assert!(line(&mut socket).await.unwrap().starts_with("HELLO "));
        let _ = seen.send(());
        std::future::pending::<()>().await;
    });
    let startup = tokio::spawn(async move { Session::start(&at.to_string()).await });
    waiting.await.unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(6)).await;
    let error = startup.await.unwrap().unwrap_err();
    assert!(error.contains("SAM hello timed out"), "{error}");
    server.abort();
}

#[tokio::test]
async fn i2p_adapter_retries_accept_errors_and_stays_cancellable() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let cancel = CancellationToken::new();
    let mut fail = true;
    let accepted = accept_adapter(
        &mut || {
            let inject = std::mem::take(&mut fail);
            let listener = &listener;
            async move {
                if inject {
                    Err(std::io::Error::other("injected transient accept error"))
                } else {
                    listener.accept().await
                }
            }
        },
        &cancel,
    )
    .await;
    assert!(
        accepted.is_some(),
        "a transient error must not kill the listener"
    );
    drop(client);
    cancel.cancel();
    assert!(accept_adapter(&mut || listener.accept(), &cancel)
        .await
        .is_none());
}

#[tokio::test]
async fn i2p_dead_peers_cannot_consume_reserved_tracker_slots() {
    let router = router(b"d8:intervali1800e5:peers0:e".to_vec()).await;
    let session = Session::start(&router.at.to_string()).await.unwrap();
    assert_ne!(session.proxy, session.peer_proxy);
    let target = session.register(&"H".repeat(516)).unwrap();
    let mut pending = tokio::task::JoinSet::new();
    for _ in 0..128 {
        let s = session.clone();
        pending.spawn(async move { connect_handle(&s, target).await });
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let count = router
                .log
                .lock()
                .unwrap()
                .iter()
                .filter(|s| s.starts_with("STREAM CONNECT "))
                .count();
            if count == PEER_SLOTS {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("peer slots must actually be occupied by stalled SAM handshakes");
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        crate::tracker::http::announce_on(
            "http://tracker.i2p/announce",
            &[7; 20],
            b"-HY0001-abcdefghijkl",
            6881,
            0,
            0,
            1,
            "started",
            "",
            &session.proxy_url(),
        ),
    )
    .await
    .expect("trackers retain admission while every peer slot is busy")
    .unwrap();
    assert!(result.peers.is_empty());
    assert!(
        for_socks(&session.socks()).is_some(),
        "peer endpoint still identifies its SAM session"
    );
    session.close();
    pending.abort_all();
}

#[tokio::test]
async fn i2p_destination_encodings_share_one_handle() {
    let router = router(vec![]).await;
    let session = Session::start(&router.at.to_string()).await.unwrap();
    let full = "A".repeat(516);
    let name = format!("{}.b32.i2p", base32(&Sha256::digest(vec![0; 387])));
    assert_eq!(
        session.register(&full).unwrap(),
        session.register(&name).unwrap()
    );
    session.close();
}

#[tokio::test]
async fn i2p_standard_trackers_are_refused_before_dns_including_scrape() {
    for url in [
        "http://private.i2p/announce",
        "http://PRIVATE.I2P./announce",
    ] {
        assert!(validate_tracker(url, false).is_err());
        assert!(crate::tracker::http::announce_on(
            url,
            &[1; 20],
            b"-HY0001-abcdefghijkl",
            1,
            0,
            0,
            1,
            "",
            "",
            ""
        )
        .await
        .unwrap_err()
        .contains("network"));
        assert!(
            crate::tracker::scrape::http_scrape_on(url, &[[1; 20]], "test", "", "")
                .await
                .unwrap_err()
                .contains("network")
        );
    }
    assert!(validate_tracker("udp://private.i2p:6969/announce", false).is_err());
}

#[tokio::test]
async fn i2p_full_tracker_slots_wait_instead_of_refusing() {
    let router = router(b"d8:intervali1800e5:peers0:e".to_vec()).await;
    let session = Session::start(&router.at.to_string()).await.unwrap();
    let mut held = Vec::new();
    for _ in 0..TRACKER_SLOTS {
        let mut socket = TcpStream::connect(session.proxy).await.unwrap();
        socket.write_all(&[5, 1, 2]).await.unwrap();
        let mut reply = [0; 2];
        socket.read_exact(&mut reply).await.unwrap();
        assert_eq!(reply, [5, 2]);
        held.push(socket);
    }
    let s = session.clone();
    let pending = tokio::spawn(async move {
        crate::tracker::http::announce_on(
            "http://tracker.i2p/announce",
            &[1; 20],
            b"-HY0001-abcdefghijkl",
            1,
            0,
            0,
            1,
            "",
            "",
            &s.proxy_url(),
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!pending.is_finished(), "local saturation must wait");
    drop(held);
    tokio::time::timeout(Duration::from_secs(2), pending)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    session.close();
}

#[test]
fn i2p_unavailable_tracker_is_refused_explicitly() {
    let error = announce_url("", "i2p://unavailable").unwrap_err();
    assert!(error.contains("I2P tracker unavailable"));
}
#[test]
fn standard_proxy_can_route_i2p_names_without_a_sam_session() {
    let proxy = "http://127.0.0.1:4444";
    assert!(validate_tracker_on("http://private.i2p/announce", proxy).is_ok());
    assert!(validate_tracker_on("not a URL", proxy).is_err());
    assert!(announce_url(proxy, "i2p://unavailable").is_err());
    assert_eq!(
        announce_url(proxy, "http://private.i2p/announce").unwrap(),
        "http://private.i2p/announce"
    );
}

#[tokio::test]
async fn standard_i2p_tracker_announces_and_scrapes_use_the_configured_http_proxy() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let mut requests = Vec::new();
        for _ in 0..2 {
            let (mut socket, _) = listener.accept().await.unwrap();
            requests.push(http_line(&mut socket).await.unwrap());
            while !http_line(&mut socket).await.unwrap().is_empty() {}
            let body = b"d8:intervali1800e5:peers0:5:filesdee";
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            socket.write_all(body).await.unwrap();
        }
        requests
    });
    crate::tracker::http::announce_on(
        "http://private.i2p/announce",
        &[1; 20],
        b"-HY0001-abcdefghijkl",
        1,
        0,
        0,
        1,
        "",
        "",
        &proxy,
    )
    .await
    .unwrap();
    crate::tracker::scrape::http_scrape_on(
        "http://private.i2p/scrape",
        &[[1; 20]],
        "test",
        "",
        &proxy,
    )
    .await
    .unwrap();
    let requests = server.await.unwrap();
    assert!(requests[0].starts_with("GET http://private.i2p/announce?"));
    assert!(requests[1].starts_with("GET http://private.i2p/scrape?"));
}

#[tokio::test]
async fn i2p_extension_port_is_virtual_while_tcp_keeps_its_port() {
    use crate::{crypto::stream::CryptoStream, peer::transport::PeerTransport};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let first = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (second, _) = listener.accept().await.unwrap();
    assert_eq!(
        CryptoStream::plain(PeerTransport::I2p(first)).advertised_port(54321),
        6881
    );
    assert_eq!(
        CryptoStream::plain(PeerTransport::Tcp(second)).advertised_port(54321),
        54321
    );
}
#[tokio::test]
async fn i2p_inbound_and_outbound_sessions_at_one_virtual_address_keep_one_live_peer() {
    use crate::{
        crypto::stream::CryptoStream,
        peer::{handshake, transport::PeerTransport},
    };
    use std::sync::atomic::Ordering;
    use tokio_util::codec::Framed;
    let router = router(vec![]).await;
    let sam = Session::start(&router.at.to_string()).await.unwrap();
    let inbound = sam.register(&"A".repeat(516)).unwrap();
    let outbound = sam
        .register(&format!(
            "{}.b32.i2p",
            base32(&Sha256::digest(vec![0; 387]))
        ))
        .unwrap();
    assert_eq!(inbound, outbound);
    assert_eq!(inbound.port(), 6881);
    for first_outbound in [true, false] {
        for local in [1u8, 9] {
            let root = std::env::temp_dir().join(format!(
                "hydranos-i2p-duplicates-{:016x}",
                rand::random::<u64>()
            ));
            std::fs::create_dir_all(&root).unwrap();
            let disk = Arc::new(crate::disk::DiskManager::new(8));
            let manager = Arc::new(crate::torrent::TorrentManager::new(
                root.display().to_string(),
                root.join("resume").display().to_string(),
                disk.clone(),
            ));
            let bytes = b"d4:infod6:lengthi1e4:name1:x12:piece lengthi16384e6:pieces20:AAAAAAAAAAAAAAAAAAAAee";
            let (hash, _) = manager
                .add_torrent_bytes(bytes, root.to_str().unwrap(), true, false)
                .unwrap();
            let torrent = manager.get(&hash).unwrap();
            std::fs::write(root.join("x"), b"x").unwrap();
            torrent.is_paused.store(false, Ordering::Relaxed);
            torrent.status.store(
                crate::torrent::meta::TorrentStatus::Downloading as u8,
                Ordering::Relaxed,
            );
            let local_id = [local; 20];
            let remote_id = [3; 20];
            let mut tasks = tokio::task::JoinSet::new();
            let mut remote_streams = Vec::new();
            for is_outbound in [first_outbound, !first_outbound] {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let ours = TcpStream::connect(listener.local_addr().unwrap())
                    .await
                    .unwrap();
                let (remote, _) = listener.accept().await.unwrap();
                let mut ours = PeerTransport::I2p(ours);
                let mut remote = PeerTransport::I2p(remote);
                if is_outbound {
                    let (our_handshake, their_handshake) = tokio::join!(
                        handshake::outgoing(&mut ours, &hash, &local_id),
                        handshake::incoming(&mut remote, &remote_id, |h| *h == hash)
                    );
                    our_handshake.unwrap();
                    their_handshake.unwrap();
                    let (t, d) = (torrent.clone(), disk.clone());
                    tasks.spawn(async move {
                        crate::peer::session::run(
                            Framed::new(
                                CryptoStream::plain(ours),
                                crate::wire::codec::BtCodec::new(),
                            ),
                            outbound,
                            t,
                            d,
                            local_id,
                            remote_id,
                            false,
                            false,
                            true,
                            None,
                            54321,
                            true,
                        )
                        .await;
                    });
                } else {
                    let (m, d) = (manager.clone(), disk.clone());
                    tasks.spawn(async move {
                        crate::peer::handle_incoming(ours, inbound, m, d, local_id, None, 54321)
                            .await;
                    });
                    handshake::outgoing(&mut remote, &hash, &remote_id)
                        .await
                        .unwrap();
                }
                remote_streams.push(remote);
                if tasks.len() == 1 {
                    tokio::time::timeout(Duration::from_secs(2), async {
                        while torrent.peers_connected.load(Ordering::Relaxed) != 1 {
                            tokio::task::yield_now().await;
                        }
                    })
                    .await
                    .unwrap();
                }
            }
            tokio::time::timeout(Duration::from_secs(2), tasks.join_next())
                .await
                .expect("the losing I2P session must end, not remain as a ghost")
                .unwrap()
                .unwrap();
            assert_eq!(torrent.peers.len(), 1);
            assert_eq!(torrent.peers_connected.load(Ordering::Relaxed), 1);
            assert_eq!(torrent.peers.snapshot()[0].outbound, local_id > remote_id);
            drop(remote_streams);
            tasks.abort_all();
            while tasks.join_next().await.is_some() {}
            assert_eq!(torrent.peers_connected.load(Ordering::Relaxed), 0);
            let _ = std::fs::remove_dir_all(root);
        }
    }
    sam.close();
}
