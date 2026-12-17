//! Calls to a node enrolled with the fingerprint of its certificate: a real
//! TLS server on loopback, with a self-signed certificate made for the run.

use super::*;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::rustls;

/// A node answering over https with a certificate of its own. Dropped, it stops
/// listening, so the next one can take the same address.
pub(crate) struct TlsNode {
    pub addr: std::net::SocketAddr,
    /// SHA-256 of its certificate, the way an enrolment states it.
    pub fingerprint: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for TlsNode {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl TlsNode {
    pub fn url(&self) -> String {
        format!("https://{}", self.addr)
    }
}

/// Start a node on `bind` (`127.0.0.1:0`, or a fixed address to replace an
/// earlier one), with a freshly generated certificate.
pub(crate) async fn tls_node(bind: &str) -> TlsNode {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    let made = rcgen::generate_simple_self_signed(vec!["node.example".into()]).unwrap();
    let der = made.cert.der().to_vec();
    let fingerprint = fingerprint_of_der(&der);
    let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(made.key_pair.serialize_der()));
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![CertificateDer::from(der)], key)
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    // An earlier node on this address is stopped by `Drop`, which takes a
    // moment to reach its task: wait for the address to come free.
    let mut tries = 0;
    let listener = loop {
        match tokio::net::TcpListener::bind(bind).await {
            Ok(l) => break l,
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && tries < 100 => {
                tries += 1;
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            Err(e) => panic!("bind {bind}: {e}"),
        }
    };
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 2048];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match tls.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                }
                let path = String::from_utf8_lossy(&buf)
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1).map(String::from))
                    .unwrap_or_default();
                let body = if path.starts_with("/api/status") {
                    r#"{"version":"4.27.0","engines":[{"id":"race"}],"race":{"torrents":3}}"#
                } else {
                    "{}"
                };
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = tls.write_all(reply.as_bytes()).await;
                let _ = tls.shutdown().await;
            });
        }
    });
    TlsNode {
        addr,
        fingerprint,
        task,
    }
}

/// ⭐ A node enrolled with a fingerprint is called with the certificate that
/// has it, and with no other: not another self-signed one on the same address,
/// and not a certificate the public roots would accept either.
#[tokio::test]
async fn a_pinned_node_answers_with_its_certificate_and_with_no_other() {
    let first = tls_node("127.0.0.1:0").await;
    let url = first.url();
    // Without a pin the self-signed certificate is not trusted: the plain case.
    assert!(!probe(&url, "k").await.online);
    set_pin(&url, &first.fingerprint);
    let h = probe(&url, "k").await;
    assert!(h.online, "{}", h.error);
    let (status, _, _) = forward(&url, "k", reqwest::Method::GET, "/api/status", vec![])
        .await
        .unwrap();
    assert_eq!(status, reqwest::StatusCode::OK);

    // Another self-signed certificate takes the same address.
    let addr = first.addr.to_string();
    drop(first);
    let second = tls_node(&addr).await;
    assert_ne!(second.fingerprint, pin_for(&url).unwrap());
    let h = probe(&url, "k").await;
    assert!(
        !h.online,
        "a certificate that is not the pinned one answered"
    );
    assert!(h.error.contains("epingle"), "{}", h.error);
    let e = forward(&url, "k", reqwest::Method::GET, "/api/status", vec![])
        .await
        .unwrap_err();
    assert!(!e.is_empty());
    match add_magnet(&url, "k", "magnet:?xt=urn:btih:ab", &add_opts()).await {
        RemoteOutcome::Refused(_) => {}
        _ => panic!("a magnet reached a node that does not hold the pinned certificate"),
    }
    // Pinned to the new certificate (a re-pin), it answers again.
    let h = probe_pinned(&url, "k", Some(&second.fingerprint)).await;
    assert!(h.online, "{}", h.error);
}

fn add_opts() -> RemoteAdd<'static> {
    RemoteAdd {
        category: "",
        engine: "",
        paused: false,
        seed_mode: false,
        seed_only: false,
        tags: "",
        save_path: "",
    }
}

/// A pinned node is never called over plain http://, even on a network the
/// operator lists as trusted.
#[tokio::test]
async fn a_pinned_node_is_never_called_over_http() {
    use typhon_engine::peer::proxy_protocol::Cidr;
    let fp = "ab".repeat(32);
    set_pin("https://203.0.113.40:8199", &fp);
    let http = "http://203.0.113.40:8199";
    let why = refusal_pinned(http, pin_for(http).as_deref()).unwrap_or_default();
    assert!(why.contains("pinned"), "{why}");
    let nets = vec![Cidr::parse("203.0.113.0/24").unwrap()];
    assert!(cleartext_refusal(http, &nets).is_none(), "trusted network");
    let h = probe(http, "k").await;
    assert!(!h.online && h.error.contains("pinned"), "{}", h.error);
    set_pin("https://203.0.113.40:8199", "");
    assert!(pin_for(http).is_none());
}

/// A fingerprint is 64 hexadecimal digits; colons and case do not matter.
#[test]
fn a_fingerprint_is_sixty_four_hex_digits() {
    let fp = "0123456789abcdef".repeat(4);
    assert_eq!(normalize_fingerprint(&fp).as_deref(), Some(fp.as_str()));
    let colons: Vec<String> = fp
        .as_bytes()
        .chunks(2)
        .map(|c| String::from_utf8_lossy(c).to_uppercase())
        .collect();
    assert_eq!(
        normalize_fingerprint(&colons.join(":")).as_deref(),
        Some(fp.as_str())
    );
    for bad in [
        "",
        "abc",
        &fp[..63],
        &format!("{fp}0"),
        &fp.replace('a', "g"),
    ] {
        assert!(normalize_fingerprint(bad).is_none(), "{bad}");
    }
}
