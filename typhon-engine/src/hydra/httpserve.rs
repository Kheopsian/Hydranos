//! The API's HTTP server: what accepts a connection and hands its requests to
//! the router.

use std::future::Future;
use std::time::Duration;

/// How long a connection may take to send a request's headers, and how many
/// connections the API serves at once.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub header_timeout: Duration,
    pub max_connections: usize,
    /// How long a request body may stay silent between two reads.
    pub body_idle_timeout: Duration,
    /// Grace before a body must have started keeping up the minimum rate.
    pub body_grace: Duration,
    /// Minimum average bytes/second a body must sustain; below it, it is cut.
    /// No fixed total, so a large body uploads for as long as it keeps up.
    pub body_min_rate: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            header_timeout: Duration::from_secs(30),
            max_connections: 1024,
            // A body may stay silent up to a minute between reads, and must
            // otherwise keep up at least 1 KiB/s on average. No fixed total:
            // a route that raises the body limit to gigabytes (the Transmission
            // config import, 4 GiB) uploads for as long as it keeps sending,
            // even over a slow link, while a drip under the rate is still cut.
            body_idle_timeout: Duration::from_secs(60),
            body_grace: Duration::from_secs(60),
            body_min_rate: 1024,
        }
    }
}

/// The body of a request, ended with an error once it has been silent for
/// `idle`, or has taken `total` in all: a client that declares a body and
/// withholds or drips it would otherwise hold its connection slot for good.
fn timed_body(
    body: hyper::body::Incoming,
    idle: Duration,
    grace: Duration,
    min_rate: u64,
) -> axum::body::Body {
    use futures::StreamExt;
    let stream = axum::body::Body::new(body).into_data_stream();
    let started = tokio::time::Instant::now();
    let rate = min_rate.max(1);
    // State: the stream, and how many body bytes have arrived so far.
    let timed = futures::stream::unfold((stream, 0u64), move |(mut st, received)| async move {
        // The budget grows with the bytes already received: a body that keeps
        // up `min_rate` on average is never cut, however large it is, while a
        // body that drips below the rate runs out of budget and is cut. No
        // fixed ceiling, so a multi-gigabyte upload over a slow link succeeds.
        let budget = grace + Duration::from_secs(received / rate);
        let wait = idle.min(budget.saturating_sub(started.elapsed()));
        match tokio::time::timeout(wait, st.next()).await {
            Ok(None) => None,
            Ok(Some(Ok(bytes))) => {
                let n = bytes.len() as u64;
                Some((Ok(bytes), (st, received.saturating_add(n))))
            }
            Ok(Some(Err(e))) => Some((Err(std::io::Error::other(e)), (st, received))),
            Err(_) => Some((
                Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "request body timed out",
                )),
                // Nothing follows an error: end the stream there.
                (st, received),
            )),
        }
    });
    // Stop after the first error.
    let mut failed = false;
    axum::body::Body::from_stream(timed.take_while(move |r| {
        let keep = !failed;
        failed = r.is_err();
        std::future::ready(keep)
    }))
}

/// Serve `app` on `listener` until `shutdown` resolves, then let the open
/// connections finish. Each request carries `ConnectInfo<SocketAddr>`.
///
/// Not `axum::serve`, which sets neither of `limits`: a connection that sent
/// nothing, or headers that never end, held its task and its file descriptor
/// for good, and the descriptors are the same pool the peer connections draw
/// from. Here a request has `header_timeout` to finish its headers (an idle
/// keep-alive connection included), and past `max_connections` the next
/// connection waits in the kernel's backlog until one closes. HTTP/1 only, as
/// axum::serve was built here.
#[cfg(test)]
pub async fn serve(
    listener: tokio::net::TcpListener,
    app: axum::Router,
    limits: Limits,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    serve_tls(listener, app, limits, None, shutdown).await
}

/// The certificate and key `[daemon] tls_cert` and `tls_key` name, ready to
/// serve with; `None` when neither is set (plain http, as always). One set
/// without the other, an unreadable or empty file, a key that does not match
/// the certificate: an error that says which, so the daemon refuses to start
/// rather than serve http where https was asked for.
pub fn load_tls(cert: &str, key: &str) -> Result<Option<tokio_rustls::TlsAcceptor>, String> {
    use tokio_rustls::rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
    use tokio_rustls::rustls::{self, crypto::ring};
    let (cert, key) = (cert.trim(), key.trim());
    match (cert.is_empty(), key.is_empty()) {
        (true, true) => return Ok(None),
        (false, true) => return Err("[daemon] tls_cert is set but tls_key is not".into()),
        (true, false) => return Err("[daemon] tls_key is set but tls_cert is not".into()),
        (false, false) => {}
    }
    let cert_pem = std::fs::read(cert)
        .map_err(|e| format!("[daemon] tls_cert {cert}: cannot read the file: {e}"))?;
    let key_pem = std::fs::read(key)
        .map_err(|e| format!("[daemon] tls_key {key}: cannot read the file: {e}"))?;
    let chain = CertificateDer::pem_slice_iter(&cert_pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("[daemon] tls_cert {cert}: not a PEM certificate: {e}"))?;
    if chain.is_empty() {
        return Err(format!(
            "[daemon] tls_cert {cert}: no certificate in the file"
        ));
    }
    let key = PrivateKeyDer::from_pem_slice(&key_pem)
        .map_err(|e| format!("[daemon] tls_key {key}: not a PEM private key: {e}"))?;
    let mut config =
        rustls::ServerConfig::builder_with_provider(std::sync::Arc::new(ring::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("tls: {e}"))?
            .with_no_client_auth()
            .with_single_cert(chain, key)
            .map_err(|e| format!("[daemon] tls_cert / tls_key: {e}"))?;
    // The server speaks HTTP/1 only.
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Some(tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(
        config,
    ))))
}

/// `serve`, over TLS when `tls` is given: the handshake has `header_timeout`
/// like a request's headers, and a client that fails it is dropped.
pub async fn serve_tls(
    listener: tokio::net::TcpListener,
    app: axum::Router,
    limits: Limits,
    tls: Option<tokio_rustls::TlsAcceptor>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    use hyper_util::rt::{TokioIo, TokioTimer};
    use std::sync::Arc;
    use tower::ServiceExt;

    let slots = Arc::new(tokio::sync::Semaphore::new(limits.max_connections.max(1)));
    let graceful = hyper_util::server::graceful::GracefulShutdown::new();
    let mut builder = hyper::server::conn::http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(limits.header_timeout);
    tokio::pin!(shutdown);

    loop {
        let permit = tokio::select! {
            p = slots.clone().acquire_owned() => p.expect("the semaphore is never closed"),
            _ = &mut shutdown => break,
        };
        let (stream, peer) = tokio::select! {
            r = listener.accept() => match r {
                Ok(v) => v,
                // A connection reset before it was accepted: nothing to do.
                Err(e) if matches!(
                    e.kind(),
                    std::io::ErrorKind::ConnectionRefused
                        | std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::ConnectionReset
                ) => continue,
                // Most likely a full descriptor table. Waiting a second, as
                // axum::serve did, gives the process a chance to close some.
                Err(e) => {
                    tracing::error!(error = %e, "api: accept failed");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
            },
            _ = &mut shutdown => break,
        };
        let svc = app
            .clone()
            .layer(axum::Extension(axum::extract::ConnectInfo(peer)));
        let svc = hyper::service::service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
            let (parts, body) = req.into_parts();
            let body = timed_body(
                body,
                limits.body_idle_timeout,
                limits.body_grace,
                limits.body_min_rate,
            );
            svc.clone().oneshot(hyper::Request::from_parts(parts, body))
        });
        // The headers and the request body are timed; the response is not: the
        // event stream and the log tail run for as long as a tab is open.
        match tls.clone() {
            None => {
                let conn = graceful.watch(builder.serve_connection(TokioIo::new(stream), svc));
                tokio::spawn(async move {
                    let _ = conn.await;
                    drop(permit);
                });
            }
            Some(acceptor) => {
                let watcher = graceful.watcher();
                let builder = builder.clone();
                tokio::spawn(async move {
                    let handshake =
                        tokio::time::timeout(limits.header_timeout, acceptor.accept(stream)).await;
                    if let Ok(Ok(stream)) = handshake {
                        let conn =
                            watcher.watch(builder.serve_connection(TokioIo::new(stream), svc));
                        let _ = conn.await;
                    }
                    drop(permit);
                });
            }
        }
    }
    drop(listener);
    graceful.shutdown().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    /// A server with a 1 s header timeout and `max` connections, answering
    /// "ok" with the caller's address.
    async fn server(max: usize) -> (SocketAddr, tokio::sync::oneshot::Sender<()>) {
        use axum::extract::ConnectInfo;
        let app = axum::Router::new().route(
            "/",
            axum::routing::get(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move {
                format!("ok {}", peer.ip())
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let limits = Limits {
            header_timeout: Duration::from_secs(1),
            max_connections: max,
            ..Limits::default()
        };
        tokio::spawn(serve(listener, app, limits, async move {
            let _ = rx.await;
        }));
        (addr, tx)
    }

    /// Reads until the server closes the connection, or `within` runs out.
    async fn closed_within(s: &mut TcpStream, within: Duration) -> bool {
        let mut buf = [0u8; 1024];
        tokio::time::timeout(within, async {
            loop {
                match s.read(&mut buf).await {
                    Ok(0) | Err(_) => return,
                    Ok(_) => continue,
                }
            }
        })
        .await
        .is_ok()
    }

    async fn get(addr: SocketAddr) -> String {
        let mut s = TcpStream::connect(addr).await.unwrap();
        s.write_all(b"GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut out = String::new();
        tokio::time::timeout(Duration::from_secs(5), s.read_to_string(&mut out))
            .await
            .unwrap()
            .unwrap();
        out
    }

    #[tokio::test]
    async fn a_request_is_served_with_its_caller_address() {
        let (addr, _stop) = server(4).await;
        let out = get(addr).await;
        assert!(out.starts_with("HTTP/1.1 200"), "{out}");
        assert!(out.ends_with("ok 127.0.0.1"), "{out}");
    }

    /// The timeout is on the headers only: a response that streams for longer,
    /// like the event stream, runs to its end.
    #[tokio::test]
    async fn a_long_response_is_not_cut_by_the_header_timeout() {
        let app = axum::Router::new().route(
            "/slow",
            axum::routing::get(|| async {
                let chunks = futures::stream::unfold(0u8, |n| async move {
                    if n == 5 {
                        return None;
                    }
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    Some((
                        Ok::<_, std::convert::Infallible>(format!("chunk{n};")),
                        n + 1,
                    ))
                });
                axum::body::Body::from_stream(chunks)
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let limits = Limits {
            header_timeout: Duration::from_secs(1),
            max_connections: 4,
            ..Limits::default()
        };
        tokio::spawn(serve(listener, app, limits, std::future::pending()));
        let mut s = TcpStream::connect(addr).await.unwrap();
        s.write_all(b"GET /slow HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut out = Vec::new();
        tokio::time::timeout(Duration::from_secs(6), s.read_to_end(&mut out))
            .await
            .unwrap()
            .unwrap();
        let out = String::from_utf8_lossy(&out);
        assert!(out.contains("chunk4;"), "the 2.5 s response was cut: {out}");
    }

    /// A request that declares a body and withholds it is cut at the body
    /// timeout and gives its slot back, instead of holding it for good.
    #[tokio::test]
    async fn a_stalled_request_body_frees_its_slot() {
        let app = axum::Router::new()
            .route(
                "/up",
                axum::routing::post(|body: String| async move { body }),
            )
            .route("/", axum::routing::get(|| async { "ok" }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let limits = Limits {
            header_timeout: Duration::from_secs(1),
            max_connections: 1,
            body_idle_timeout: Duration::from_millis(500),
            ..Limits::default()
        };
        tokio::spawn(serve(listener, app, limits, std::future::pending()));
        let mut stalled = TcpStream::connect(addr).await.unwrap();
        stalled
            .write_all(b"POST /up HTTP/1.1\r\nHost: x\r\nContent-Length: 100\r\n\r\nab")
            .await
            .unwrap();
        assert!(
            closed_within(&mut stalled, Duration::from_secs(4)).await,
            "a body that never arrived kept its connection open"
        );
        let out = get(addr).await;
        assert!(out.starts_with("HTTP/1.1 200"), "{out}");
    }

    /// A body that keeps arriving is not cut while it is within the total.
    #[tokio::test]
    async fn a_body_that_keeps_arriving_is_served() {
        let app = axum::Router::new().route(
            "/up",
            axum::routing::post(|body: String| async move { body }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let limits = Limits {
            body_idle_timeout: Duration::from_millis(800),
            ..Limits::default()
        };
        tokio::spawn(serve(listener, app, limits, std::future::pending()));
        let mut s = TcpStream::connect(addr).await.unwrap();
        s.write_all(
            b"POST /up HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: 4\r\n\r\n",
        )
        .await
        .unwrap();
        for c in [b"a", b"b", b"c", b"d"] {
            tokio::time::sleep(Duration::from_millis(400)).await;
            s.write_all(c).await.unwrap();
        }
        let mut out = String::new();
        tokio::time::timeout(Duration::from_secs(5), s.read_to_string(&mut out))
            .await
            .unwrap()
            .unwrap();
        assert!(
            out.starts_with("HTTP/1.1 200") && out.ends_with("abcd"),
            "{out}"
        );
    }

    /// A body that keeps up the minimum rate is served however long it takes,
    /// with no fixed total: the budget grows with the bytes received. (A 4 GiB
    /// Transmission import over a slow link used to be cut at the old 600 s.)
    #[tokio::test]
    async fn a_steady_body_is_served_past_the_grace() {
        let app = axum::Router::new().route(
            "/up",
            axum::routing::post(|body: String| async move { body }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // Grace far shorter than the upload: a fixed total would cut it.
        let limits = Limits {
            body_idle_timeout: Duration::from_secs(2),
            body_grace: Duration::from_millis(300),
            body_min_rate: 1,
            ..Limits::default()
        };
        tokio::spawn(serve(listener, app, limits, std::future::pending()));
        let mut s = TcpStream::connect(addr).await.unwrap();
        s.write_all(
            b"POST /up HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: 8\r\n\r\n",
        )
        .await
        .unwrap();
        for c in [b"a", b"b", b"c", b"d", b"e", b"f", b"g", b"h"] {
            tokio::time::sleep(Duration::from_millis(200)).await;
            s.write_all(c).await.unwrap();
        }
        let mut out = String::new();
        tokio::time::timeout(Duration::from_secs(5), s.read_to_string(&mut out))
            .await
            .unwrap()
            .unwrap();
        assert!(
            out.starts_with("HTTP/1.1 200") && out.ends_with("abcdefgh"),
            "a steady body past the grace was cut: {out}"
        );
    }

    /// A body that drips below the minimum rate is cut even when it never
    /// stays silent long enough to hit the idle timeout.
    #[tokio::test]
    async fn a_body_below_the_minimum_rate_is_cut() {
        let app = axum::Router::new()
            .route(
                "/up",
                axum::routing::post(|body: String| async move { body }),
            )
            .route("/", axum::routing::get(|| async { "ok" }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // Idle is generous (2 s) so a 200 ms drip never idles; the rate floor
        // (1 MiB/s) is what cuts it.
        let limits = Limits {
            header_timeout: Duration::from_secs(1),
            max_connections: 1,
            body_idle_timeout: Duration::from_secs(2),
            body_grace: Duration::from_millis(300),
            body_min_rate: 1 << 20,
        };
        tokio::spawn(serve(listener, app, limits, std::future::pending()));
        let mut dripping = TcpStream::connect(addr).await.unwrap();
        dripping
            .write_all(b"POST /up HTTP/1.1\r\nHost: x\r\nContent-Length: 100\r\n\r\n")
            .await
            .unwrap();
        for _ in 0..5 {
            tokio::time::sleep(Duration::from_millis(200)).await;
            let _ = dripping.write_all(b"x").await;
        }
        assert!(
            closed_within(&mut dripping, Duration::from_secs(2)).await,
            "a body dripping below the rate floor was not cut"
        );
        let out = get(addr).await;
        assert!(out.starts_with("HTTP/1.1 200"), "{out}");
    }

    #[tokio::test]
    async fn a_connection_that_sends_nothing_is_closed() {
        let (addr, _stop) = server(4).await;
        let mut s = TcpStream::connect(addr).await.unwrap();
        assert!(
            closed_within(&mut s, Duration::from_secs(4)).await,
            "an idle connection stayed open"
        );
    }

    #[tokio::test]
    async fn headers_that_never_end_are_cut_off() {
        let (addr, _stop) = server(4).await;
        let mut s = TcpStream::connect(addr).await.unwrap();
        s.write_all(b"GET / HTTP/1.1\r\nHost: x\r\n").await.unwrap();
        for _ in 0..3 {
            tokio::time::sleep(Duration::from_millis(300)).await;
            let _ = s.write_all(b"X-Slow: 1\r\n").await;
        }
        assert!(
            closed_within(&mut s, Duration::from_secs(4)).await,
            "a request that never finished its headers stayed open"
        );
    }

    #[tokio::test]
    async fn connections_beyond_the_limit_wait_for_a_free_slot() {
        let (addr, _stop) = server(2).await;
        // Two connections that hold their slot (headers started, not finished).
        let mut held = Vec::new();
        for _ in 0..2 {
            let mut s = TcpStream::connect(addr).await.unwrap();
            s.write_all(b"GET / HTTP/1.1\r\n").await.unwrap();
            held.push(s);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        // A third is accepted by the kernel but not served while both are held.
        let mut third = TcpStream::connect(addr).await.unwrap();
        third
            .write_all(b"GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut buf = [0u8; 64];
        let early = tokio::time::timeout(Duration::from_millis(300), third.read(&mut buf)).await;
        assert!(
            early.is_err(),
            "the third connection was served while the limit was reached"
        );
        // The held ones time out (1 s), which frees the slots.
        let mut out = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), third.read_to_end(&mut out))
            .await
            .unwrap()
            .unwrap();
        assert!(String::from_utf8_lossy(&out).starts_with("HTTP/1.1 200"));
    }

    fn b64(data: &[u8]) -> String {
        const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for c in data.chunks(3) {
            let n = (c[0] as u32) << 16
                | (*c.get(1).unwrap_or(&0) as u32) << 8
                | *c.get(2).unwrap_or(&0) as u32;
            for k in 0..4 {
                if k <= c.len() {
                    out.push(T[(n >> (18 - 6 * k) & 63) as usize] as char);
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    fn pem(label: &str, der: &[u8]) -> String {
        let body = b64(der)
            .as_bytes()
            .chunks(64)
            .map(|l| std::str::from_utf8(l).unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        format!("-----BEGIN {label}-----\n{body}\n-----END {label}-----\n")
    }

    /// A self-signed certificate for `localhost` made for this run, written as
    /// PEM files under a directory of its own: (dir, cert path, key path, DER).
    fn pem_files(tag: &str) -> (std::path::PathBuf, String, String, Vec<u8>) {
        let made = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let dir = std::env::temp_dir().join(format!("hydra-tls-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (c, k) = (dir.join("cert.pem"), dir.join("key.pem"));
        std::fs::write(&c, pem("CERTIFICATE", made.cert.der())).unwrap();
        std::fs::write(&k, pem("PRIVATE KEY", &made.key_pair.serialize_der())).unwrap();
        (
            dir,
            c.display().to_string(),
            k.display().to_string(),
            made.cert.der().to_vec(),
        )
    }

    /// `tls_cert` and `tls_key` absent: no acceptor, http as always. Present
    /// and usable: an acceptor. One without the other, a missing file, a file
    /// that holds no certificate or no key, a key that is not the
    /// certificate's: a refusal that names the setting.
    #[test]
    fn tls_files_are_loaded_or_refused_with_a_reason() {
        assert!(load_tls("", "").unwrap().is_none());
        assert!(load_tls("  ", "").unwrap().is_none());
        let (dir, cert, key, _) = pem_files("load");
        assert!(load_tls(&cert, &key).unwrap().is_some());
        let e = load_tls(&cert, "").err().unwrap();
        assert!(e.contains("tls_key"), "{e}");
        let e = load_tls("", &key).err().unwrap();
        assert!(e.contains("tls_cert"), "{e}");
        let e = load_tls(&format!("{cert}.absent"), &key).err().unwrap();
        assert!(e.contains("tls_cert") && e.contains("cannot read"), "{e}");
        let e = load_tls(&cert, &format!("{key}.absent")).err().unwrap();
        assert!(e.contains("tls_key") && e.contains("cannot read"), "{e}");
        // A key where the certificate should be, and the reverse.
        assert!(load_tls(&key, &key).err().unwrap().contains("tls_cert"));
        assert!(load_tls(&cert, &cert).err().unwrap().contains("tls_key"));
        // Another certificate's key.
        let (dir2, _, other_key, _) = pem_files("other");
        let e = load_tls(&cert, &other_key).err().unwrap();
        assert!(e.contains("tls_cert / tls_key"), "{e}");
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(dir2);
    }

    /// With a certificate the port speaks https: a client that trusts it is
    /// served, and a plain-text request gets no HTTP answer.
    #[tokio::test]
    async fn the_api_answers_https_when_a_certificate_is_given() {
        use tokio_rustls::rustls;
        let (dir, cert, key, der) = pem_files("serve");
        let acceptor = load_tls(&cert, &key).unwrap().unwrap();
        let app = axum::Router::new().route("/", axum::routing::get(|| async { "secure" }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let limits = Limits {
            header_timeout: Duration::from_secs(2),
            ..Limits::default()
        };
        tokio::spawn(serve_tls(
            listener,
            app,
            limits,
            Some(acceptor),
            async move {
                let _ = rx.await;
            },
        ));

        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(rustls::pki_types::CertificateDer::from(der))
            .unwrap();
        let client = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
        let connector = tokio_rustls::TlsConnector::from(std::sync::Arc::new(client));
        let tcp = TcpStream::connect(addr).await.unwrap();
        let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
        let mut tls = connector.connect(name, tcp).await.expect("the handshake");
        tls.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut got = Vec::new();
        let _ = tls.read_to_end(&mut got).await;
        let got = String::from_utf8_lossy(&got).into_owned();
        assert!(
            got.starts_with("HTTP/1.1 200") && got.ends_with("secure"),
            "{got}"
        );

        // Plain http on the same port is not answered.
        let mut plain = TcpStream::connect(addr).await.unwrap();
        plain
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut got = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(5), plain.read_to_end(&mut got)).await;
        assert!(
            !String::from_utf8_lossy(&got).contains("HTTP/1.1 200"),
            "{}",
            String::from_utf8_lossy(&got)
        );
        let _ = tx.send(());
        let _ = std::fs::remove_dir_all(dir);
    }
}
