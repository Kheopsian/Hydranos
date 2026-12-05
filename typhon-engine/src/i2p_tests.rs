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
                            socket.write_all(format!("NAMING REPLY RESULT=OK VALUE={}\n", "B".repeat(516)).as_bytes()).await.unwrap();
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
    tokio_socks::tcp::Socks5Stream::connect_with_password(s.proxy, addr, "hydranos", &s.password)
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
    assert_eq!(
        response.peer_id,
        cfg.peer_id(),
        "the tracker must announce the ID returned by the listener"
    );
    let _ = std::fs::remove_dir_all(root);
}
