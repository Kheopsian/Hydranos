//! The fleet: other Hydra instances, reached over their own HTTP API.
//!
//! There is no agent protocol here, and that is the design. A node is a whole
//! Hydra, and every capability the fleet needs is a route this build already
//! serves to its own UI. A remote feature therefore cannot rot separately from
//! the local one -- which is exactly what happened to the 42-method gRPC agent
//! surface, where ten handlers ended up answering a plausible error and doing
//! nothing.
//!
//! Two ways in, on purpose:
//!
//!   * `probe` and the aggregating handlers call the remote SERVER-SIDE, so the
//!     remote's key never leaves this process.
//!   * the browser is handed the key only when the operator asks to open a
//!     node's own front, and then it lands in that origin's localStorage --
//!     the same place it would sit had they typed it in by hand.

use std::time::Duration;

/// What a node answered when we last asked.
///
/// `online: false` carries the reason rather than dropping it: a node that is
/// unreachable and a node whose key we have wrong are the same picture in the
/// UI otherwise, and they need opposite fixes.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Health {
    pub online: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub version: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub engines: Vec<String>,
    pub torrents: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
}

/// A short timeout on purpose: the nodes list is rendered on demand and a dead
/// node must not hold the page. Long enough for a LAN round trip and a
/// catalogue-sized status, short enough that six dead nodes cost six seconds.
const PROBE_TIMEOUT: Duration = Duration::from_secs(4);

/// The client of a call to the node at `url`: the certificate pinned for it
/// when it has one, else the public roots.
fn client(url: &str) -> reqwest::Client {
    client_with(url, PROBE_TIMEOUT)
}

/// The most redirects a node answer may chain, same host throughout.
const MAX_NODE_REDIRECTS: usize = 10;

/// Redirect policy of every call to a node: follow a redirect only when it
/// stays on the same host (a node moving to HTTPS, or to another path, is
/// still that node) and never when it would leave TLS for cleartext. Anything
/// else stops, and the 3xx comes back as the answer: the node's key travels
/// in a header that reqwest does not strip across hosts, so a redirect to
/// another host would hand it over.
fn node_redirects() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= MAX_NODE_REDIRECTS {
            return attempt.error("too many redirects");
        }
        let same_host = attempt.previous().last().is_some_and(|from| {
            let to = attempt.url();
            from.host_str() == to.host_str()
                && matches!(to.scheme(), "http" | "https")
                && !(from.scheme() == "https" && to.scheme() == "http")
        });
        if same_host {
            attempt.follow()
        } else {
            attempt.stop()
        }
    })
}

/// A client for the node routes at `url`, with `timeout` and the node redirect
/// policy, pinned to the certificate enrolled for that node if there is one.
fn client_with(url: &str, timeout: Duration) -> reqwest::Client {
    client_pinned(pin_for(url).as_deref(), timeout)
}

/// A client for the node routes that accepts, over https, only the certificate
/// whose SHA-256 is `pin` (and no public certificate) when `pin` is given.
fn client_pinned(pin: Option<&str>, timeout: Duration) -> reqwest::Client {
    let builder = reqwest::Client::builder()
        .timeout(timeout)
        .redirect(node_redirects());
    match pin {
        None => builder.build().unwrap_or_default(),
        // Never the default client on a failure: it would trust the public
        // roots, which a pinned node does not.
        Some(pin) => builder
            .use_preconfigured_tls(pinned_tls(pin))
            .build()
            .unwrap_or_else(|_| {
                reqwest::Client::builder()
                    .use_preconfigured_tls(pinned_tls(""))
                    .build()
                    .unwrap_or_default()
            }),
    }
}

/// Lowercase hex SHA-256 of a DER certificate: the fingerprint a node is
/// enrolled with, as `openssl x509 -outform DER | sha256sum` prints it. The
/// script computes it on the node; the tests compute it for their servers.
#[cfg(test)]
pub fn fingerprint_of_der(der: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    typhon_engine::torrent::hex_encode_bytes(&Sha256::digest(der))
}

/// A fingerprint as written by a person or a script: 64 hex digits, colons
/// and case ignored. Anything else is not one.
pub fn normalize_fingerprint(text: &str) -> Option<String> {
    let hex: String = text
        .trim()
        .chars()
        .filter(|c| *c != ':')
        .map(|c| c.to_ascii_lowercase())
        .collect();
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hex)
}

/// Accepts a server whose certificate is the pinned one, whatever its name,
/// issuer or dates: the pin is the whole of the trust. The handshake signature
/// is still checked, so the peer must hold the key of that certificate.
#[derive(Debug)]
struct PinnedCert {
    sha256: Vec<u8>,
    algs: tokio_rustls::rustls::crypto::WebPkiSupportedAlgorithms,
}

impl tokio_rustls::rustls::client::danger::ServerCertVerifier for PinnedCert {
    fn verify_server_cert(
        &self,
        end_entity: &tokio_rustls::rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[tokio_rustls::rustls::pki_types::CertificateDer<'_>],
        _server_name: &tokio_rustls::rustls::pki_types::ServerName<'_>,
        _ocsp: &[u8],
        _now: tokio_rustls::rustls::pki_types::UnixTime,
    ) -> Result<tokio_rustls::rustls::client::danger::ServerCertVerified, tokio_rustls::rustls::Error>
    {
        use sha2::{Digest, Sha256};
        if Sha256::digest(end_entity.as_ref()).as_slice() == self.sha256.as_slice() {
            Ok(tokio_rustls::rustls::client::danger::ServerCertVerified::assertion())
        } else {
            Err(tokio_rustls::rustls::Error::General(
                "the node's certificate is not the one pinned for it".into(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &tokio_rustls::rustls::pki_types::CertificateDer<'_>,
        dss: &tokio_rustls::rustls::DigitallySignedStruct,
    ) -> Result<
        tokio_rustls::rustls::client::danger::HandshakeSignatureValid,
        tokio_rustls::rustls::Error,
    > {
        tokio_rustls::rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algs)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &tokio_rustls::rustls::pki_types::CertificateDer<'_>,
        dss: &tokio_rustls::rustls::DigitallySignedStruct,
    ) -> Result<
        tokio_rustls::rustls::client::danger::HandshakeSignatureValid,
        tokio_rustls::rustls::Error,
    > {
        tokio_rustls::rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<tokio_rustls::rustls::SignatureScheme> {
        self.algs.supported_schemes()
    }
}

/// The TLS client configuration that trusts the one certificate `pin` names.
/// A pin that is not a fingerprint matches no certificate: it fails closed.
fn pinned_tls(pin: &str) -> tokio_rustls::rustls::ClientConfig {
    use tokio_rustls::rustls;
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let sha256 = normalize_fingerprint(pin)
        .and_then(|h| unhex_bytes(&h))
        .unwrap_or_default();
    let verifier = PinnedCert {
        sha256,
        algs: provider.signature_verification_algorithms,
    };
    rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("the ring provider supports the default protocol versions")
        .dangerous()
        .with_custom_certificate_verifier(std::sync::Arc::new(verifier))
        .with_no_client_auth()
}

fn unhex_bytes(h: &str) -> Option<Vec<u8>> {
    (0..h.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(h.get(i..i + 2)?, 16).ok())
        .collect()
}

/// The certificate fingerprint each node origin (`host:port`) is pinned to,
/// filled from the store whenever nodes are read or written: every call to a
/// node reads its url from there first.
static PINS: std::sync::OnceLock<std::sync::RwLock<std::collections::HashMap<String, String>>> =
    std::sync::OnceLock::new();

fn pins() -> &'static std::sync::RwLock<std::collections::HashMap<String, String>> {
    PINS.get_or_init(Default::default)
}

/// `host:port` of a node url, lowercase, the port defaulted by the scheme.
pub fn origin_of(url: &str) -> Option<String> {
    let u = reqwest::Url::parse(url).ok()?;
    let host = u.host_str()?.trim_matches(|c| c == '[' || c == ']');
    Some(format!(
        "{}:{}",
        host.to_ascii_lowercase(),
        u.port_or_known_default()?
    ))
}

/// Whether `url` is an `https://` address.
pub fn is_https(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|u| u.scheme() == "https")
}

/// Pin the node at `url` to the certificate `fingerprint` (empty: unpin).
pub fn set_pin(url: &str, fingerprint: &str) {
    let Some(origin) = origin_of(url) else { return };
    let mut pins = pins().write().unwrap_or_else(|e| e.into_inner());
    match normalize_fingerprint(fingerprint) {
        Some(fp) => pins.insert(origin, fp),
        None => pins.remove(&origin),
    };
}

/// The fingerprint the node at `url` is pinned to, if it has one.
pub fn pin_for(url: &str) -> Option<String> {
    let origin = origin_of(url)?;
    pins()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&origin)
        .cloned()
}

/// Most bytes of a JSON answer from a node (status, engine list, a page of
/// rows, a proof). Generous: the largest is a page of rows, far below this.
const MAX_NODE_JSON: usize = 16 << 20;
/// Most bytes of a node's selection list (`fields=hash`), the one answer that
/// grows with its catalogue: about 120 bytes a torrent, so two million of them.
/// Read by `selection_of`, which keeps info hashes and labels only.
const MAX_NODE_SELECTION: usize = 256 << 20;
/// Most bytes of a .torrent fetched from a node.
const MAX_NODE_METAINFO: usize = 128 << 20;

/// Why a node's answer was not read.
enum NodeBodyError {
    /// Past the cap: said as such, never silently cut.
    TooLarge(usize),
    /// Cut short, or not what was expected.
    Unreadable,
}

impl NodeBodyError {
    /// The operator's wording for an answer that is too big.
    fn message(max: usize) -> String {
        format!("the node's answer is larger than {} MiB", max >> 20)
    }
}

/// A node's answer body, at most `max` bytes: the other end is whatever sits
/// at the declared address, and nothing past the cap is held.
async fn body_of(res: reqwest::Response, max: usize) -> Result<Vec<u8>, NodeBodyError> {
    crate::importer::body_within(res, max)
        .await
        .map_err(|e| match e {
            crate::importer::BodyError::TooLarge(m) => NodeBodyError::TooLarge(m),
            crate::importer::BodyError::Network(_) => NodeBodyError::Unreadable,
        })
}

/// A node's JSON answer, read within `MAX_NODE_JSON`.
async fn json_of(res: reqwest::Response) -> Result<serde_json::Value, NodeBodyError> {
    let body = body_of(res, MAX_NODE_JSON).await?;
    serde_json::from_slice(&body).map_err(|_| NodeBodyError::Unreadable)
}

/// The host of `url` when it is plain `http://` toward a host that is neither
/// loopback nor inside one of the `managed` WireGuard networks. The control
/// plane carries the node's API key and the torrents sent to it, so on a path
/// nobody encrypts they are readable (and the answers replaceable) by whoever
/// sits on it.
fn cleartext_host(
    url: &str,
    managed: &[typhon_engine::peer::proxy_protocol::Cidr],
) -> Option<String> {
    let u = reqwest::Url::parse(url).ok()?;
    if u.scheme() != "http" {
        return None;
    }
    let host = u.host_str()?.trim_matches(|c| c == '[' || c == ']');
    if host.eq_ignore_ascii_case("localhost") {
        return None;
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        // Canonical form: an IPv6 spelling of an IPv4 address is judged as
        // that address, like the loopback guard of the routes.
        let ip = ip.to_canonical();
        if ip.is_loopback() || managed.iter().any(|n| n.contains(ip)) {
            return None;
        }
    }
    Some(host.to_string())
}

/// Nodes declared over cleartext `http://` outside loopback and the managed
/// WireGuard networks, as `(name, host)`.
pub fn cleartext_nodes(
    nodes: &[(String, String)],
    managed: &[typhon_engine::peer::proxy_protocol::Cidr],
) -> Vec<(String, String)> {
    nodes
        .iter()
        .filter_map(|(name, url)| Some((name.clone(), cleartext_host(url, managed)?)))
        .collect()
}

/// Why a node at `url` is not used, when it is declared over cleartext
/// `http://` outside loopback and the managed WireGuard networks: nothing is
/// sent to it, no key, token or .torrent, and no answer from it is trusted.
pub fn cleartext_refusal(
    url: &str,
    managed: &[typhon_engine::peer::proxy_protocol::Cidr],
) -> Option<String> {
    let host = cleartext_host(url, managed)?;
    Some(format!(
        "{host} is declared over cleartext http://: its API key and the torrents sent to it would cross the network readable, and its answers could be forged. Declare it over https://, reach it through a WireGuard network, or list its network in node_trusted_networks"
    ))
}

/// Where the WireGuard config files live, set at start: the networks they put
/// this host on are the second kind of path a node may be declared over.
static CONF_DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// Tell the node calls where the WireGuard files are (`<data_dir>/wireguard`).
pub fn set_conf_dir(dir: std::path::PathBuf) {
    let _ = CONF_DIR.set(dir);
}

/// `[daemon] node_trusted_networks`, as read at start: networks the operator
/// vouches for (their own WireGuard or Tailscale, a LAN they control).
static TRUSTED: std::sync::RwLock<Vec<typhon_engine::peer::proxy_protocol::Cidr>> =
    std::sync::RwLock::new(Vec::new());

/// Set the networks a node may be declared over plain `http://` on.
pub fn set_trusted_networks(list: Vec<typhon_engine::peer::proxy_protocol::Cidr>) {
    *TRUSTED.write().unwrap_or_else(|e| e.into_inner()) = list;
}

/// The networks a plain `http://` node is allowed on: the WireGuard ones
/// Hydranos manages, then `node_trusted_networks`.
pub fn clear_networks() -> Vec<typhon_engine::peer::proxy_protocol::Cidr> {
    let mut nets = match CONF_DIR.get() {
        Some(dir) => crate::wgtunnel::managed_networks(dir),
        None => Vec::new(),
    };
    nets.extend(TRUSTED.read().unwrap_or_else(|e| e.into_inner()).iter());
    nets
}

/// `cleartext_refusal` against the WireGuard networks as they are now and the
/// trusted networks of the settings.
pub fn refusal_for(url: &str) -> Option<String> {
    refusal_pinned(url, pin_for(url).as_deref())
}

/// `refusal_for` for a node whose pin is `pin`: one pinned to a certificate is
/// reached over https only, whatever networks are trusted.
fn refusal_pinned(url: &str, pin: Option<&str>) -> Option<String> {
    if pin.is_some() && !is_https(url) {
        return Some(
            "this node is enrolled over https with a pinned certificate and is never called over plain http://".into(),
        );
    }
    cleartext_refusal(url, &clear_networks())
}

/// Log a warning for each node `cleartext_nodes` finds: from now on it is
/// refused, whatever is asked of it.
pub fn warn_cleartext(
    nodes: &[(String, String)],
    managed: &[typhon_engine::peer::proxy_protocol::Cidr],
) {
    for (name, host) in cleartext_nodes(nodes, managed) {
        tracing::warn!(
            node = %name,
            host = %host,
            "fleet node is declared over cleartext http:// and is refused: nothing is sent to it. \
             Declare it over https://, reach it through a WireGuard network, or list its network in node_trusted_networks"
        );
    }
}

/// Whether a failed request was refused by the pin: the node answered with a
/// certificate other than the one enrolled for it.
fn pin_mismatch(e: &reqwest::Error) -> bool {
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(e);
    while let Some(err) = cur {
        if err.to_string().contains("not the one pinned") {
            return true;
        }
        cur = err.source();
    }
    false
}

/// Ask a node what it is. Never fails: an error IS the answer.
pub async fn probe(url: &str, api_key: &str) -> Health {
    probe_pinned(url, api_key, pin_for(url).as_deref()).await
}

/// `probe` against the certificate `pin` rather than the one stored for the
/// node: to check a new fingerprint before it is saved.
pub async fn probe_pinned(url: &str, api_key: &str, pin: Option<&str>) -> Health {
    if let Some(why) = refusal_pinned(url, pin) {
        return Health {
            online: false,
            error: why,
            ..Default::default()
        };
    }
    let target = format!("{}/api/status", url.trim_end_matches('/'));
    let res = client_pinned(pin, PROBE_TIMEOUT)
        .get(&target)
        .header("X-API-Key", api_key)
        .send()
        .await;
    let res = match res {
        Ok(r) => r,
        Err(e) => {
            return Health {
                online: false,
                // The reqwest Display carries the URL, and the URL is where a
                // passkey would be on other endpoints. Status has none, but the
                // habit is worth keeping: report the class, not the string.
                error: if e.is_timeout() {
                    "timeout".into()
                } else if pin_mismatch(&e) {
                    "certificat different de celui epingle a l'enrolement".into()
                } else if e.is_connect() {
                    "connexion refusee".into()
                } else {
                    "injoignable".into()
                },
                ..Default::default()
            };
        }
    };
    if res.status() == reqwest::StatusCode::UNAUTHORIZED
        || res.status() == reqwest::StatusCode::FORBIDDEN
    {
        return Health {
            online: false,
            error: "cle API refusee".into(),
            ..Default::default()
        };
    }
    if !res.status().is_success() {
        return Health {
            online: false,
            error: format!("HTTP {}", res.status().as_u16()),
            ..Default::default()
        };
    }
    let body: serde_json::Value = match json_of(res).await {
        Ok(v) => v,
        Err(NodeBodyError::TooLarge(_)) => {
            return Health {
                online: false,
                error: "reponse trop grosse".into(),
                ..Default::default()
            };
        }
        Err(NodeBodyError::Unreadable) => {
            // A 200 that is not our JSON means something else is on that port.
            return Health {
                online: false,
                error: "reponse non-Hydra".into(),
                ..Default::default()
            };
        }
    };

    // The engine list comes from /api/engines, which names every engine the
    // node hosts. /api/status only ever carries `race` and `hoard` -- its shape
    // is frozen for 3.x compatibility -- so a third engine is invisible there.
    let mut engines: Vec<String> = Vec::new();
    if let Ok(r) = client(url)
        .get(format!("{}/api/engines", url.trim_end_matches('/')))
        .header("X-API-Key", api_key)
        .send()
        .await
    {
        if let Ok(list) = json_of(r).await {
            if let Some(arr) = list.as_array() {
                engines = arr
                    .iter()
                    .filter_map(|e| e.get("id").and_then(|v| v.as_str()))
                    .map(|s| s.to_string())
                    .collect();
            }
        }
    }

    // Totals still come from status, and so does the engine list when the node
    // is old enough to answer `[]` there: falling back keeps a 4.12 node
    // legible instead of reporting it as hosting nothing.
    let mut torrents = 0i64;
    let mut shape_engines = Vec::new();
    if let Some(map) = body.as_object() {
        for (k, v) in map {
            let Some(obj) = v.as_object() else { continue };
            // An engine section is one that counts torrents. Discovered rather
            // than hardcoded to race and hoard: a node may host neither, or six.
            let n = obj
                .get("total_torrents")
                .or_else(|| obj.get("torrents"))
                .and_then(|x| x.as_i64());
            if let Some(n) = n {
                shape_engines.push(k.clone());
                torrents += n;
            }
        }
    }
    if engines.is_empty() {
        engines = shape_engines;
    }
    engines.sort();

    Health {
        online: true,
        version: body
            .get("version")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        engines,
        torrents,
        error: String::new(),
    }
}

/// Forward one request to a node, injecting its key.
///
/// Used for aggregation, where the answer is consumed by this process, and
/// decoded: it is held to `MAX_NODE_JSON`, like every other JSON answer. It is
/// NOT how the operator browses a remote UI: the front asks for absolute paths
/// (`/static/app.js`, `/api/hoard/page`), so serving it under a `/node/<name>/`
/// prefix would send those to the wrong Hydra. Opening a node's own origin is
/// handled by `open`, below.
pub async fn forward(
    url: &str,
    api_key: &str,
    method: reqwest::Method,
    path_and_query: &str,
    body: Vec<u8>,
) -> Result<(reqwest::StatusCode, Vec<u8>, String), String> {
    forward_within(url, api_key, method, path_and_query, body, MAX_NODE_JSON).await
}

/// `forward`, with the answer held to `max` bytes.
async fn forward_within(
    url: &str,
    api_key: &str,
    method: reqwest::Method,
    path_and_query: &str,
    body: Vec<u8>,
    max: usize,
) -> Result<(reqwest::StatusCode, Vec<u8>, String), String> {
    if let Some(why) = refusal_for(url) {
        return Err(why);
    }
    let target = format!(
        "{}/{}",
        url.trim_end_matches('/'),
        path_and_query.trim_start_matches('/')
    );
    let mut req = client(url)
        .request(method, &target)
        .header("X-API-Key", api_key);
    if !body.is_empty() {
        // Declared as JSON: a relayed body that arrives without a content type
        // is parsed as nothing and the far side sees an empty request.
        req = req
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body);
    }
    let res = req.send().await.map_err(|e| {
        if e.is_timeout() {
            "timeout".to_string()
        } else {
            "injoignable".to_string()
        }
    })?;
    let status = res.status();
    let ctype = res
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/json")
        .to_string();
    let bytes = body_of(res, max).await.map_err(|e| match e {
        NodeBodyError::TooLarge(m) => NodeBodyError::message(m),
        NodeBodyError::Unreadable => "corps illisible".to_string(),
    })?;
    Ok((status, bytes, ctype))
}

/// A node, over one connection kept for a whole transfer: a handshake per piece
/// would cost more than many a piece.
pub struct Wire {
    client: reqwest::Client,
    base: String,
    key: String,
}

/// What a `Wire` says of a node that is not there.
pub const UNREACHABLE: &str = "the node cannot be reached";

/// Long enough for a piece of 128 MiB on a slow line, and for the check of an
/// add on a busy disk.
const WIRE_TIMEOUT: Duration = Duration::from_secs(600);

impl Wire {
    pub fn to(url: &str, key: &str) -> Result<Self, String> {
        if let Some(why) = refusal_for(url) {
            return Err(why);
        }
        Ok(Wire {
            client: client_with(url, WIRE_TIMEOUT),
            base: url.trim_end_matches('/').to_string(),
            key: key.to_string(),
        })
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, format!("{}{path}", self.base))
            .header("X-API-Key", &self.key)
    }

    async fn send(req: reqwest::RequestBuilder, max: usize) -> Result<(u16, Vec<u8>), String> {
        let res = req.send().await.map_err(|e| {
            if e.is_timeout() {
                "the node took too long to answer".to_string()
            } else {
                UNREACHABLE.to_string()
            }
        })?;
        let status = res.status().as_u16();
        let body = body_of(res, max).await.map_err(|e| match e {
            NodeBodyError::TooLarge(m) => NodeBodyError::message(m),
            NodeBodyError::Unreadable => "the node's answer was cut short".to_string(),
        })?;
        Ok((status, body))
    }

    /// One call with a JSON answer. `Err`: no answer, so nobody knows what the
    /// node did with it.
    pub async fn json(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<(u16, serde_json::Value), String> {
        let mut req = self.request(method, path);
        if let Some(b) = body {
            req = req
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(b.to_string());
        }
        let (status, body) = Self::send(req, MAX_NODE_JSON).await?;
        Ok((status, serde_json::from_slice(&body).unwrap_or_default()))
    }

    /// Ask the node to receive a torrent.
    pub async fn prepare(
        &self,
        request: &serde_json::Value,
        torrent: Vec<u8>,
    ) -> Result<(u16, serde_json::Value), String> {
        let form = reqwest::multipart::Form::new()
            .text("request", request.to_string())
            .part("torrent", reqwest::multipart::Part::bytes(torrent));
        let req = self
            .request(reqwest::Method::POST, "/api/transfers")
            .multipart(form);
        let (status, body) = Self::send(req, MAX_NODE_JSON).await?;
        Ok((status, serde_json::from_slice(&body).unwrap_or_default()))
    }

    pub async fn put(&self, path: &str, data: Vec<u8>) -> Result<(u16, serde_json::Value), String> {
        let req = self
            .request(reqwest::Method::PUT, path)
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .body(data);
        let (status, body) = Self::send(req, MAX_NODE_JSON).await?;
        Ok((status, serde_json::from_slice(&body).unwrap_or_default()))
    }

    pub async fn get(&self, path: &str, max: usize) -> Result<(u16, Vec<u8>), String> {
        // An error comes as JSON, whatever was asked for.
        let max = max.max(64 << 10);
        Self::send(self.request(reqwest::Method::GET, path), max).await
    }
}

/// What a node's selection list names: every copy a filter matches.
pub struct NodeSelection {
    pub total: i64,
    pub filtered: i64,
    /// The hash of each copy and the node's own label for its engine; `None`
    /// from a node too old to say which engine.
    pub copies: Vec<(String, Option<String>)>,
}

/// Ask a node for its selection list. `None` when it does not answer with one.
///
/// Decoded straight into hashes and labels, never into a JSON tree: the size
/// allowed is that of a large catalogue, and a tree of small values takes many
/// times the bytes it came from.
pub async fn selection_of(url: &str, api_key: &str, path_and_query: &str) -> Option<NodeSelection> {
    let answer = forward_within(
        url,
        api_key,
        reqwest::Method::GET,
        path_and_query,
        Vec::new(),
        MAX_NODE_SELECTION,
    )
    .await;
    // Said in the log: a node left out of a selection is a "select all" that
    // does not select all.
    let left_out = |why: String| {
        let node = origin_of(url).unwrap_or_default();
        tracing::warn!(
            node = %node,
            why = %why,
            "the node's torrents are left out of the selection"
        );
    };
    match answer {
        Ok((status, body, _)) if status.is_success() => {
            let set = parse_selection(&body);
            if set.is_none() {
                left_out("its answer is not a selection".into());
            }
            set
        }
        Ok((status, ..)) => {
            left_out(format!("HTTP {}", status.as_u16()));
            None
        }
        Err(why) => {
            left_out(why);
            None
        }
    }
}

/// `None` for a body that is not a selection. An entry that is no info hash is
/// dropped as it is read, never held: every byte read is worth about one byte
/// kept, and one bad row does not hide the node's others.
fn parse_selection(body: &[u8]) -> Option<NodeSelection> {
    use serde::de::{SeqAccess, Visitor};
    use serde::{Deserialize, Deserializer};

    /// The entries of a list that `T` reads as a copy.
    struct Kept<T>(Vec<(String, Option<String>)>, std::marker::PhantomData<T>);
    impl<T> Default for Kept<T> {
        fn default() -> Self {
            Kept(Vec::new(), std::marker::PhantomData)
        }
    }
    impl<'de, T: Deserialize<'de> + Into<(String, Option<String>)>> Deserialize<'de> for Kept<T> {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct List<T>(std::marker::PhantomData<T>);
            impl<'de, T: Deserialize<'de> + Into<(String, Option<String>)>> Visitor<'de> for List<T> {
                type Value = Kept<T>;
                fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                    f.write_str("a list of copies")
                }
                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Kept<T>, A::Error> {
                    let mut kept = Kept::default();
                    while let Some(entry) = seq.next_element::<T>()? {
                        let (h, agent) = entry.into();
                        if matches!(h.len(), 40 | 64) && h.bytes().all(|b| b.is_ascii_hexdigit()) {
                            kept.0.push((h, agent));
                        }
                    }
                    Ok(kept)
                }
            }
            d.deserialize_seq(List(std::marker::PhantomData))
        }
    }
    #[derive(Deserialize)]
    struct Hash(String);
    impl From<Hash> for (String, Option<String>) {
        fn from(h: Hash) -> Self {
            (h.0, None)
        }
    }
    #[derive(Deserialize)]
    struct Row {
        hash: String,
        agent: Option<String>,
    }
    impl From<Row> for (String, Option<String>) {
        fn from(r: Row) -> Self {
            (r.hash, Some(r.agent.unwrap_or_else(|| "local".into())))
        }
    }
    #[derive(Deserialize)]
    struct Wire {
        #[serde(default)]
        total: i64,
        #[serde(default)]
        filtered: i64,
        #[serde(default)]
        hashes: Kept<Hash>,
        copies: Option<Kept<Row>>,
    }
    let w: Wire = serde_json::from_slice(body).ok()?;
    let copies = match w.copies {
        Some(list) => list.0,
        None => w.hashes.0,
    };
    Some(NodeSelection {
        total: w.total,
        filtered: w.filtered,
        copies,
    })
}

#[cfg(test)]
mod tests {
    /// The engine sections are found by shape, not by name.
    ///
    /// `/api/status` puts race and hoard beside `baseline`, `day_uploaded` and
    /// friends. Picking sections that count torrents is what lets a node with a
    /// `vpn1` engine report it without this file knowing the name -- the very
    /// case the old code got wrong by matching on "race" and "hoard".
    #[test]
    fn engine_sections_are_recognised_by_shape() {
        let body: serde_json::Value = serde_json::from_str(
            r#"{"version":"4.12.1",
                "day_uploaded":123,
                "baseline":{"global_uploaded":5},
                "hoard":{"total_torrents":300000,"running":true},
                "race":{"torrents":486},
                "vpn1":{"total_torrents":12}}"#,
        )
        .unwrap();

        let mut engines = Vec::new();
        let mut torrents = 0i64;
        for (k, v) in body.as_object().unwrap() {
            let Some(obj) = v.as_object() else { continue };
            if let Some(n) = obj
                .get("total_torrents")
                .or_else(|| obj.get("torrents"))
                .and_then(|x| x.as_i64())
            {
                engines.push(k.clone());
                torrents += n;
            }
        }
        engines.sort();
        assert_eq!(engines, vec!["hoard", "race", "vpn1"]);
        assert_eq!(torrents, 300_498);
        // `baseline` counts bytes, not torrents, and must not be an engine.
        assert!(!engines.contains(&"baseline".to_string()));
    }
}

/// Hand a torrent to another node, and let BitTorrent move the bytes.
///
/// The metainfo goes over HTTP because it must arrive before anything else can
/// happen; the DATA does not. The receiving node is told the sender holds it,
/// and pulls it over the protocol both ends already speak -- parallel,
/// resumable, throttled by the same knobs as any other transfer, and
/// hash-checked piece by piece because that is what BitTorrent does.
///
/// The alternative, which 3.x used, was `read_piece` on one side and
/// `write_piece` on the other: every byte relayed through the control plane,
/// twice over the wire, with a correctness argument to make from scratch.
///
/// `from` is supplied by the caller and not inferred. This node cannot know
/// which of its addresses the target can reach -- it may sit behind a tunnel,
/// a NAT, or several interfaces with different fates -- and guessing would
/// produce a handoff that transfers nothing while reporting success.
///
/// `carried`: what is set on the torrent, which the node gives its copy before
/// it starts.
// Every argument is a distinct input the caller already holds; a parameter struct would only move the list.
#[allow(clippy::too_many_arguments)]
pub async fn handoff(
    url: &str,
    api_key: &str,
    info_hash: &str,
    torrent: Vec<u8>,
    from: &str,
    category: &str,
    engine: &str,
    carried: &crate::carried::Carried,
) -> Result<serde_json::Value, String> {
    if let Some(why) = refusal_for(url) {
        return Err(why);
    }
    let base = url.trim_end_matches('/');

    // Cross-node I2P peering is unsupported. Verify the destination before
    // uploading metadata or starting any announce on the other network.
    let engines: serde_json::Value = json_of(
        client(url)
            .get(format!("{base}/api/engines"))
            .header("X-API-Key", api_key)
            .send()
            .await
            .map_err(|_| "cannot verify remote engine networks")?
            .error_for_status()
            .map_err(|_| "cannot verify remote engine networks")?,
    )
    .await
    .map_err(|e| match e {
        NodeBodyError::TooLarge(m) => NodeBodyError::message(m),
        NodeBodyError::Unreadable => "invalid remote engine list".to_string(),
    })?;
    let list = engines.as_array().ok_or("invalid remote engine list")?;
    let is_i2p = |e: &serde_json::Value| {
        e["network"] == "i2p" || e["i2p_sam"].as_str().is_some_and(|s| !s.trim().is_empty())
    };
    if engine.is_empty() {
        if list.iter().any(is_i2p) {
            return Err("name an explicit standard engine for node handoff".into());
        }
    } else {
        let target = list.iter().find(|e| e["id"] == engine);
        if target.is_none() && list.iter().any(is_i2p) {
            return Err("unknown remote engine on an I2P-capable node".into());
        }
        if target.is_some_and(is_i2p) {
            return Err("I2P node handoff is unsupported".into());
        }
    }

    // 0. Does the far side know this category?
    //
    // It routes incoming torrents BY category, and one it does not know is not
    // a detail: the shim answers a bare `HTTP 400`, which reaches the operator
    // as "the node refused the torrent" with nothing to act on. Worse, on some
    // paths an unknown category lands the torrent in RACE, so a hoard torrent
    // would quietly change tier on arrival.
    //
    // Checked here so the refusal can name the category and list the ones that
    // would work. Creating it on the far side would need its save path, which
    // is that node's decision, not this one's.
    if !category.is_empty() {
        if let Ok(r) = client(url)
            .get(format!("{base}/api/categories"))
            .header("X-API-Key", api_key)
            .send()
            .await
        {
            if let Ok(list) = json_of(r).await {
                if let Some(arr) = list.as_array() {
                    let names: Vec<&str> = arr
                        .iter()
                        .filter_map(|c| c.get("name").and_then(|n| n.as_str()))
                        .collect();
                    if !names.is_empty() && !names.contains(&category) {
                        return Err(format!(
                            "the node has no category {category}. Create it there, or send with one of: {}",
                            names.join(", ")
                        ));
                    }
                }
            }
        }
    }

    // 1. The metainfo. Through the qBit shim: the native upload route is one of
    //    the handlers the port left refusing everything.
    let part = reqwest::multipart::Part::bytes(torrent)
        .file_name(format!("{info_hash}.torrent"))
        .mime_str("application/x-bittorrent")
        .map_err(|e| e.to_string())?;
    let mut form = reqwest::multipart::Form::new().part("torrents", part);
    if !category.is_empty() {
        form = form.text("category", category.to_string());
    }
    // A named engine only travels on the NATIVE route: the qBit shim places by
    // category, and a category carries a mode -- "hoard" or "race" -- which
    // cannot name the third engine of a multi-tunnel node.
    if !engine.is_empty() {
        form = form.text("engine", engine.to_string());
    }
    if !carried.tags.is_empty() {
        form = form.text("tags", carried.tags.join(","));
    }
    let after_add = carried.after_add();
    if after_add {
        form = form.text("paused", "true");
    }
    let res = client(url)
        .post(format!("{base}/api/torrents/upload"))
        .header("X-API-Key", api_key)
        .multipart(form)
        .send()
        .await
        .map_err(|_| "the node did not accept the metainfo".to_string())?;
    if !res.status().is_success() {
        return Err(format!(
            "the node refused the torrent: HTTP {}",
            res.status().as_u16()
        ));
    }

    // What was set on it, before it starts. The node says which engine took it.
    let mut left = Vec::new();
    if after_add {
        let added: serde_json::Value = json_of(res).await.unwrap_or_default();
        if let Some(other) = added["node"].as_str() {
            return Err(format!(
                "the node sent the torrent on to {other}, where it is stopped without its settings: name an engine of this node"
            ));
        }
        let engine = added["engine"].as_str().ok_or(
            "the node took the torrent but did not say in which engine; it is stopped there",
        )?;
        let at = crate::carried::At::Node { url, key: api_key };
        left = carried.give(&at, engine, info_hash).await?;
    }

    // 2. Where to fetch it from. Without this the torrent sits there knowing
    //    nobody, since nothing else will tell it about us.
    let res = client(url)
        .post(format!("{base}/api/torrents/{info_hash}/peers"))
        .header("X-API-Key", api_key)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(serde_json::json!({ "peers": [from] }).to_string())
        .send()
        .await
        .map_err(|_| "the node took the torrent but not the peer".to_string())?;
    let queued: serde_json::Value = json_of(res).await.unwrap_or(serde_json::Value::Null);

    Ok(serde_json::json!({
        "status": "ok",
        "info_hash": info_hash,
        "from": from,
        "peer": queued,
        "left_behind": left,
    }))
}

/// What an add sent to a node asks of it. The node applies its own category
/// (its folder, its defaults): only what the operator or the client chose
/// travels.
pub struct RemoteAdd<'a> {
    pub category: &'a str,
    pub engine: &'a str,
    pub paused: bool,
    pub seed_mode: bool,
    /// Born seed-only on the node (its own category may ask for it as well).
    pub seed_only: bool,
    pub tags: &'a str,
    /// Empty = the node's own category folder.
    pub save_path: &'a str,
}

/// What the node did with an add.
#[derive(Debug, Clone, PartialEq)]
pub enum RemoteOutcome {
    /// Taken; the node's own answer (`info_hash`, `name`, `engine`, `mode`).
    Added(serde_json::Value),
    /// Held by the node already.
    Present(String),
    /// Refused or unreachable, with the reason.
    Refused(String),
}

/// An upload is megabytes, not a status: it gets longer than a probe.
const ADD_TIMEOUT: Duration = Duration::from_secs(60);

fn error_of(body: &[u8], status: reqwest::StatusCode) -> String {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
        .unwrap_or_else(|| format!("HTTP {}", status.as_u16()))
}

/// Add a torrent to a node as a NEW add (not a handoff: there is no sender to
/// pull from, the torrent finds its peers by its trackers like any other).
///
/// Through `/api/torrents/upload`, the native route that takes an `engine`.
pub async fn add_torrent(
    url: &str,
    api_key: &str,
    torrent: Vec<u8>,
    name: &str,
    opts: &RemoteAdd<'_>,
) -> RemoteOutcome {
    if let Some(why) = refusal_for(url) {
        return RemoteOutcome::Refused(why);
    }
    let base = url.trim_end_matches('/');
    let part = match reqwest::multipart::Part::bytes(torrent)
        .file_name(format!("{name}.torrent"))
        .mime_str("application/x-bittorrent")
    {
        Ok(p) => p,
        Err(e) => return RemoteOutcome::Refused(e.to_string()),
    };
    let mut form = reqwest::multipart::Form::new().part("torrents", part);
    for (k, v) in [
        ("category", opts.category),
        ("engine", opts.engine),
        ("tags", opts.tags),
        ("save_path", opts.save_path),
    ] {
        if !v.is_empty() {
            form = form.text(k, v.to_string());
        }
    }
    if opts.paused {
        form = form.text("paused", "true");
    }
    // Seed-only wins over skip_checking, said here too for a node that does
    // not apply it itself.
    if opts.seed_mode && !opts.seed_only {
        form = form.text("skip_checking", "true");
    }
    if opts.seed_only {
        form = form.text("seed_only", "true");
    }
    let client = client_with(url, ADD_TIMEOUT);
    let res = match client
        .post(format!("{base}/api/torrents/upload"))
        .header("X-API-Key", api_key)
        .multipart(form)
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return RemoteOutcome::Refused("the node did not answer".into()),
    };
    let status = res.status();
    let body = match body_of(res, MAX_NODE_JSON).await {
        Ok(b) => b,
        Err(NodeBodyError::TooLarge(m)) => {
            return RemoteOutcome::Refused(NodeBodyError::message(m))
        }
        Err(NodeBodyError::Unreadable) => Vec::new(),
    };
    if status.is_success() {
        return match serde_json::from_slice(&body) {
            Ok(v) => RemoteOutcome::Added(v),
            Err(_) => RemoteOutcome::Refused("the node's answer was not JSON".into()),
        };
    }
    let why = error_of(&body, status);
    if status == reqwest::StatusCode::CONFLICT {
        RemoteOutcome::Present(why)
    } else {
        RemoteOutcome::Refused(why)
    }
}

/// `add_torrent` for a magnet: the node resolves its metadata itself
/// (`POST /api/torrents/add`, answered 202).
pub async fn add_magnet(
    url: &str,
    api_key: &str,
    magnet: &str,
    opts: &RemoteAdd<'_>,
) -> RemoteOutcome {
    if let Some(why) = refusal_for(url) {
        return RemoteOutcome::Refused(why);
    }
    let body = serde_json::json!({
        "magnet_uri": magnet,
        "category": opts.category,
        "engine": opts.engine,
        "tags": opts.tags,
        "save_path": opts.save_path,
        "paused": opts.paused,
        "seed_mode": opts.seed_mode && !opts.seed_only,
        "seed_only": opts.seed_only,
    });
    match forward(
        url,
        api_key,
        reqwest::Method::POST,
        "api/torrents/add",
        body.to_string().into_bytes(),
    )
    .await
    {
        Ok((status, bytes, _)) if status.is_success() => {
            RemoteOutcome::Added(serde_json::from_slice(&bytes).unwrap_or_default())
        }
        Ok((status, bytes, _)) if status == reqwest::StatusCode::CONFLICT => {
            RemoteOutcome::Present(error_of(&bytes, status))
        }
        Ok((status, bytes, _)) => RemoteOutcome::Refused(error_of(&bytes, status)),
        Err(e) => RemoteOutcome::Refused(format!("the node did not answer ({e})")),
    }
}

/// How long a move to a node waits with nothing more reaching the far side.
///
/// Six hours: long enough for a node that is off for a while, short enough
/// that a forgotten wait does not outlive the reason for it. Counted from the
/// last progress seen and stored with the job, so a restart does not start it
/// over.
pub const HANDOFF_WAIT_SECS: i64 = 6 * 3600;

/// How long one node may take to say how far it is with one torrent, all its
/// engines together: each has `PROBE_TIMEOUT`, and it is the node that says
/// how many there are.
const PROGRESS_BUDGET: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 30 });

/// Ask a node, once, how far it is with a torrent.
///
/// `Ok(Some(progress))` (0.0..=1.0) when one of its engines lists the hash,
/// `Ok(None)` when none does yet, `Err` when the node did not answer. Used by
/// a MOVE: the target has the metainfo long before it has the bytes, so
/// nothing local may be deleted until the far side holds a full copy.
///
/// Asked per engine through `/api/engines/<id>/page`. 4.3 polled
/// `/api/<engine>/page`, a route that exists for `race` and `hoard` only, so a
/// move to a node's third engine (`vpn1`) was never confirmed and the local
/// copy stayed forever. With no engine named, every engine of the node is
/// asked: the far side's category decided where the torrent went, and the
/// hoard-only default missed every handoff it routed to race.
pub async fn remote_progress(
    url: &str,
    api_key: &str,
    info_hash: &str,
    engine: &str,
) -> Result<Option<f64>, String> {
    let rows = rows_in_time(url, api_key, info_hash, engine).await?;
    let progress = |r: &serde_json::Value| r["progress"].as_f64().unwrap_or(0.0);
    Ok(rows.iter().map(progress).reduce(f64::max))
}

/// Ask a node what it downloaded itself of a torrent, in bytes. `None`: it does
/// not say.
pub async fn remote_downloaded(
    url: &str,
    api_key: &str,
    info_hash: &str,
    engine: &str,
) -> Result<Option<u64>, String> {
    let rows = rows_in_time(url, api_key, info_hash, engine).await?;
    Ok(rows
        .iter()
        .filter_map(|r| r["total_download"].as_u64())
        .min())
}

async fn rows_in_time(
    url: &str,
    api_key: &str,
    info_hash: &str,
    engine: &str,
) -> Result<Vec<serde_json::Value>, String> {
    tokio::time::timeout(
        PROGRESS_BUDGET,
        remote_rows(url, api_key, info_hash, engine),
    )
    .await
    .unwrap_or_else(|_| Err("the node took too long to answer for its engines".into()))
}

/// The row of a torrent in each engine of a node that lists it.
async fn remote_rows(
    url: &str,
    api_key: &str,
    info_hash: &str,
    engine: &str,
) -> Result<Vec<serde_json::Value>, String> {
    if let Some(why) = refusal_for(url) {
        return Err(why);
    }
    let base = url.trim_end_matches('/');
    let engines: Vec<String> = if engine.is_empty() {
        let list: serde_json::Value = json_of(
            client(url)
                .get(format!("{base}/api/engines"))
                .header("X-API-Key", api_key)
                .send()
                .await
                .map_err(|_| "the node is unreachable".to_string())?,
        )
        .await
        .map_err(|e| match e {
            NodeBodyError::TooLarge(m) => NodeBodyError::message(m),
            NodeBodyError::Unreadable => "the node's engine list did not parse".to_string(),
        })?;
        list.as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|e| e.get("id").and_then(|v| v.as_str()))
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default()
    } else {
        vec![engine.to_string()]
    };
    let mut found = Vec::new();
    let mut answered = false;
    for e in &engines {
        let res = client(url)
            .get(format!(
                "{base}/api/engines/{e}/page?limit=1&search={info_hash}"
            ))
            .header("X-API-Key", api_key)
            .send()
            .await;
        let Ok(res) = res else { continue };
        if !res.status().is_success() {
            continue;
        }
        let Ok(body) = json_of(res).await else {
            continue;
        };
        answered = true;
        // The search also matches names, so the row must carry OUR hash: a
        // torrent whose name happens to contain these hex digits is not ours.
        let row = body.get("rows").and_then(|r| r.as_array()).and_then(|a| {
            a.iter().find(|r| {
                r.get("info_hash")
                    .and_then(|h| h.as_str())
                    .map(|h| h.eq_ignore_ascii_case(info_hash))
                    .unwrap_or(false)
            })
        });
        if let Some(row) = row {
            found.push(row.clone());
        }
    }
    if !answered {
        return Err("the node did not answer for any engine".into());
    }
    Ok(found)
}

// ---------------------------------------------------------------------------
// Proof of possession
// ---------------------------------------------------------------------------
//
// A node's progress is what it says, not what it has. Before a move drops the
// local copy, the controller asks the node for a few pieces, picked at random,
// hashed with a fresh nonce: `SHA-256(nonce || piece)`. Only a node that reads
// those bytes can answer, and the controller checks the answer against its own
// copy. Same binary on both sides: `POST /api/torrents/:info_hash/proof`.

/// Pieces a controller asks for in one proof (all of them when fewer).
pub const PROOF_SAMPLE: usize = 8;
/// Most pieces one proof request may name.
pub const PROOF_MAX_PIECES: usize = 16;
/// Most bytes one proof makes either side read. Pieces are read one at a time,
/// so memory holds one piece; this bounds the disk time. Eight 16 MiB pieces
/// fit; a torrent with larger pieces is proven with fewer of them.
pub const PROOF_MAX_BYTES: u64 = 256 << 20;
/// Nonce bounds, in bytes.
pub const PROOF_NONCE_MIN: usize = 16;
pub const PROOF_NONCE_MAX: usize = 64;
/// Reading pieces from a spinning disk is not a status call.
const PROOF_TIMEOUT: Duration = Duration::from_secs(120);

/// `SHA-256(nonce || data)`, in lowercase hex.
pub fn proof_digest(nonce: &[u8], data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(nonce);
    h.update(data);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Lowercase or uppercase hex to bytes; `None` for anything else.
pub fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

/// Which pieces to ask for: up to `PROOF_SAMPLE`, at random, always the last
/// one (often shorter, and the one a truncated file loses first), fewer when
/// large pieces would exceed `PROOF_MAX_BYTES`. Sorted, distinct.
pub fn pick_proof_pieces(num_pieces: u32, piece_len: u64, rng: &mut impl rand::Rng) -> Vec<u32> {
    if num_pieces == 0 {
        return Vec::new();
    }
    let by_bytes = (PROOF_MAX_BYTES / piece_len.max(1)).max(1) as usize;
    let k = PROOF_SAMPLE.min(by_bytes).min(num_pieces as usize);
    let last = num_pieces - 1;
    let mut picked = vec![last];
    if k > 1 {
        let others = rand::seq::index::sample(rng, last as usize, (k - 1).min(last as usize));
        picked.extend(others.into_iter().map(|i| i as u32));
    }
    picked.sort_unstable();
    picked.dedup();
    picked
}

/// One piece of a node's proof: its digest, or why it has none.
pub type ProofPiece = Result<String, String>;

/// Ask a node to prove it holds `pieces` of a torrent.
///
/// Returns what it answered per piece index; `Err` when there is no usable
/// answer at all (unreachable, timeout, a node without the route, a body that
/// does not parse). Checking the digests is the caller's job: only it has the
/// data to compare with.
pub async fn prove_pieces(
    url: &str,
    api_key: &str,
    info_hash: &str,
    pieces: &[u32],
    nonce: &[u8],
) -> Result<std::collections::HashMap<u32, ProofPiece>, String> {
    if let Some(why) = refusal_for(url) {
        return Err(why);
    }
    let base = url.trim_end_matches('/');
    let client = client_with(url, PROOF_TIMEOUT);
    let body = serde_json::json!({
        "nonce": proof_hex(nonce),
        "pieces": pieces,
    });
    let res = client
        .post(format!("{base}/api/torrents/{info_hash}/proof"))
        .header("X-API-Key", api_key)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.to_string())
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                "the node did not answer the proof in time".to_string()
            } else {
                "the node is unreachable".to_string()
            }
        })?;
    let status = res.status();
    if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::METHOD_NOT_ALLOWED
    {
        return Err(format!(
            "the node cannot prove it holds the data (HTTP {}: a version without proofs, or the torrent is not there)",
            status.as_u16()
        ));
    }
    if !status.is_success() {
        return Err(format!(
            "the node refused the proof (HTTP {})",
            status.as_u16()
        ));
    }
    let v: serde_json::Value = json_of(res).await.map_err(|e| match e {
        NodeBodyError::TooLarge(m) => NodeBodyError::message(m),
        NodeBodyError::Unreadable => "the node's proof did not parse".to_string(),
    })?;
    let Some(rows) = v.get("pieces").and_then(|p| p.as_array()) else {
        return Err("the node's proof has no pieces".into());
    };
    let mut out = std::collections::HashMap::new();
    for r in rows {
        let Some(i) = r
            .get("index")
            .and_then(|x| x.as_u64())
            .and_then(|x| u32::try_from(x).ok())
        else {
            continue;
        };
        let piece = match r.get("sha256").and_then(|x| x.as_str()) {
            Some(d) => Ok(d.to_string()),
            None => Err(r
                .get("error")
                .and_then(|x| x.as_str())
                .unwrap_or("no digest")
                .chars()
                .take(64)
                .collect()),
        };
        out.entry(i).or_insert(piece);
    }
    Ok(out)
}

/// Bytes to lowercase hex.
pub fn proof_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------
// Key rotation
// ---------------------------------------------------------------------------
//
// Two steps, so that no moment exists where neither side holds a working key.
// The controller asks the node for a NEW key, authenticated with the old one;
// the node generates it (the controller never chooses another machine's
// secret) and keeps it PENDING, in memory, beside the old one. The controller
// then confirms by presenting the new key: only that call makes it the node's
// key, on disk and live, and from then on the old one is refused.
//
// A controller that dies between the two leaves the node on its old key, the
// pending one forgotten after `PENDING_KEY_TTL` or a restart, and the
// controller's stored key still valid. Nothing to repair.

/// How long a pending key waits for its confirmation.
pub const PENDING_KEY_TTL: Duration = Duration::from_secs(600);

static PENDING_KEY: std::sync::Mutex<Option<(String, std::time::Instant)>> =
    std::sync::Mutex::new(None);

/// The pending key is process-wide, so a test that mints one (here, or through
/// the rotation routes) holds this for its whole length.
#[cfg(test)]
pub(crate) static PENDING_KEY_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Node side: mint a pending key, replacing any earlier one.
pub fn begin_local_rotation() -> String {
    let key = crate::config::fresh_api_key();
    *PENDING_KEY.lock().unwrap_or_else(|p| p.into_inner()) =
        Some((key.clone(), std::time::Instant::now()));
    key
}

/// Node side: is `presented` the pending key, still in time? Consumes it when
/// it is, so a confirmation cannot be replayed.
pub fn take_pending_key(presented: &str) -> Option<String> {
    let mut g = PENDING_KEY.lock().unwrap_or_else(|p| p.into_inner());
    let (key, at) = g.as_ref()?;
    if at.elapsed() > PENDING_KEY_TTL {
        *g = None;
        return None;
    }
    if presented.is_empty() || !crate::api::constant_time_eq(presented.as_bytes(), key.as_bytes()) {
        return None;
    }
    g.take().map(|(k, _)| k)
}

/// Controller side: rotate a node's key. Returns the new key, already the
/// only one the node accepts.
pub async fn rotate_key(url: &str, old_key: &str) -> Result<String, String> {
    if let Some(why) = refusal_for(url) {
        return Err(why);
    }
    let base = url.trim_end_matches('/');
    let res = client(url)
        .post(format!("{base}/api/auth/api-key/rotate"))
        .header("X-API-Key", old_key)
        .send()
        .await
        .map_err(|_| "the node is unreachable".to_string())?;
    match res.status().as_u16() {
        200 => {}
        401 | 403 => {
            return Err("the node refused the current key: declare it again with its key".into())
        }
        404 | 405 => return Err("the node is too old to rotate its key (needs 4.4)".into()),
        s => return Err(format!("the node refused the rotation: HTTP {s}")),
    }
    let v: serde_json::Value = json_of(res).await.map_err(|e| match e {
        NodeBodyError::TooLarge(m) => NodeBodyError::message(m),
        NodeBodyError::Unreadable => "the node's answer did not parse".to_string(),
    })?;
    let new_key = v
        .get("pending_key")
        .and_then(|k| k.as_str())
        .unwrap_or_default()
        .to_string();
    if new_key.len() < 16 {
        return Err("the node answered no usable key".into());
    }
    let res = client(url)
        .post(format!("{base}/api/auth/api-key/confirm"))
        .header("X-API-Key", &new_key)
        .send()
        .await
        .map_err(|_| {
            "the node stopped answering before the confirmation; it keeps its old key".to_string()
        })?;
    if !res.status().is_success() {
        return Err(format!(
            "the node did not confirm the new key (HTTP {}); it keeps its old key",
            res.status().as_u16()
        ));
    }
    Ok(new_key)
}

/// Fetch a node's copy of a .torrent, and the port the engine holding it
/// listens on.
///
/// The mirror image of `handoff`, and the easier direction: to PULL we already
/// know where the other side is, because its address is the node URL. Pushing
/// had to hand the target `auto:<port>` and let it work out our address.
pub async fn fetch_metainfo(
    url: &str,
    api_key: &str,
    info_hash: &str,
    from_engine: &str,
) -> Result<(Vec<u8>, u16), String> {
    if let Some(why) = refusal_for(url) {
        return Err(why);
    }
    let base = url.trim_end_matches('/');

    let res = client(url)
        .get(format!(
            "{base}/api/torrents/{info_hash}/torrent?transfer=standard"
        ))
        .header("X-API-Key", api_key)
        .send()
        .await
        .map_err(|_| "the node is unreachable".to_string())?;
    if !res.status().is_success() {
        return Err(format!(
            "the node has no .torrent for {}: HTTP {}",
            &info_hash[..8.min(info_hash.len())],
            res.status().as_u16()
        ));
    }
    let blob = body_of(res, MAX_NODE_METAINFO).await.map_err(|e| match e {
        NodeBodyError::TooLarge(m) => NodeBodyError::message(m),
        NodeBodyError::Unreadable => "the .torrent could not be read".to_string(),
    })?;
    // The caller asked for one torrent by its hash: whatever else the node
    // answers with is not added in its place.
    let got = typhon_engine::torrent::metainfo::parse_torrent_bytes(&blob)
        .map_err(|_| "the node's answer is not a .torrent".to_string())?;
    if !typhon_engine::torrent::hex_encode(&got.info_hash).eq_ignore_ascii_case(info_hash) {
        return Err("the node answered with another torrent than the one asked for".into());
    }

    // Which port to dial. Read from the node rather than assumed: an engine on
    // its own tunnel listens where its own session says, and guessing 16372
    // would point at a different engine or at nothing.
    let res = client(url)
        .get(format!("{base}/api/engines"))
        .header("X-API-Key", api_key)
        .send()
        .await
        .map_err(|_| "the node stopped answering".to_string())?;
    let list: serde_json::Value = json_of(res).await.map_err(|e| match e {
        NodeBodyError::TooLarge(m) => NodeBodyError::message(m),
        NodeBodyError::Unreadable => "the node's engine list did not parse".to_string(),
    })?;
    if list.as_array().into_iter().flatten().any(|e| {
        e["id"] == from_engine
            && (e["network"] == "i2p"
                || e["i2p_sam"].as_str().is_some_and(|s| !s.trim().is_empty()))
    }) {
        return Err("I2P node fetch is unsupported".into());
    }
    let port = list
        .as_array()
        .and_then(|a| {
            a.iter()
                .find(|e| e.get("id").and_then(|v| v.as_str()) == Some(from_engine))
                .and_then(|e| e.get("listen_port").and_then(|v| v.as_u64()))
        })
        .ok_or_else(|| format!("the node has no engine named {from_engine}"))?;
    if port == 0 {
        return Err(format!("{from_engine} has no listening port on that node"));
    }
    Ok((blob, port as u16))
}

#[cfg(test)]
#[path = "nodes_tls_tests.rs"]
pub(crate) mod tls_tests;

#[cfg(test)]
mod relay_tests {
    use super::*;
    use axum::routing::{get, post};
    use axum::Router;

    /// A throwaway Hydra on loopback. Everything `nodes.rs` does is HTTP, so
    /// the honest fixture is a real server on a real port -- bound to :0 so
    /// tests never collide, and shut down with the test.
    struct FakeNode {
        url: String,
        _shutdown: tokio::sync::oneshot::Sender<()>,
    }

    async fn fake_node(app: Router) -> FakeNode {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await;
        });
        FakeNode {
            url: format!("http://{addr}"),
            _shutdown: tx,
        }
    }

    /// A node that answers a proper status.
    fn healthy() -> Router {
        Router::new().route(
            "/api/status",
            get(|| async {
                axum::Json(serde_json::json!({
                    "version": "4.27.0",
                    "engines": [{"id": "race"}, {"id": "hoard"}],
                    "hoard": {"total_torrents": 293194},
                    "race": {"torrents": 475}
                }))
            }),
        )
    }

    /// ⭐ A probe NEVER fails: an error IS the answer. The nodes list is
    /// rendered on demand, and a node that is down must render as down rather
    /// than take the page with it.
    #[tokio::test]
    async fn a_node_that_is_not_there_answers_offline_rather_than_erroring() {
        // Port 1 on loopback: nothing listens, and the connection is refused
        // immediately rather than hanging.
        let h = probe("http://127.0.0.1:1", "key").await;
        assert!(!h.online, "an unreachable node is offline");
        assert!(!h.error.is_empty(), "and says why: {h:?}");
    }

    #[tokio::test]
    async fn a_healthy_node_reports_its_version_and_its_torrents() {
        let node = fake_node(healthy()).await;
        let h = probe(&node.url, "key").await;
        assert!(h.online, "got {h:?}");
        assert_eq!(h.version, "4.27.0");
        assert!(h.error.is_empty(), "a healthy node reports no error: {h:?}");
        assert!(h.torrents > 0, "the catalogue size came back: {h:?}");
    }

    /// ⭐ A node that refuses our key is ONLINE but unusable. Reporting it as
    /// offline would send the operator looking at the network when the problem
    /// is the credential.
    #[tokio::test]
    async fn a_node_that_refuses_the_key_is_not_reported_as_offline_without_a_reason() {
        let app = Router::new().route(
            "/api/status",
            get(|| async {
                (
                    axum::http::StatusCode::UNAUTHORIZED,
                    axum::Json(serde_json::json!({"error": "Invalid or missing API key"})),
                )
            }),
        );
        let node = fake_node(app).await;
        let h = probe(&node.url, "wrong-key").await;
        assert!(!h.error.is_empty(), "the refusal is reported: {h:?}");
    }

    /// A node answering something that is not JSON must not panic the probe.
    #[tokio::test]
    async fn a_node_answering_garbage_is_an_error_not_a_panic() {
        let app = Router::new().route("/api/status", get(|| async { "this is not json" }));
        let node = fake_node(app).await;
        let h = probe(&node.url, "key").await;
        assert!(!h.online, "got {h:?}");
        assert!(!h.error.is_empty(), "and says why: {h:?}");
    }

    /// A trailing slash on the declared URL must not produce `//api/status`.
    #[tokio::test]
    async fn a_trailing_slash_in_the_node_url_is_tolerated() {
        let node = fake_node(healthy()).await;
        let h = probe(&format!("{}/", node.url), "key").await;
        assert!(h.online, "a trailing slash must not break the path: {h:?}");
    }

    /// ⭐ The relay carries the remote's key server-side: it never reaches a
    /// browser and never sits in a URL. Here we prove it is actually sent.
    #[tokio::test]
    async fn the_relay_sends_the_nodes_own_key_rather_than_ours() {
        let app = Router::new().route(
            "/api/engines",
            get(|headers: axum::http::HeaderMap| async move {
                let key = headers
                    .get("X-API-Key")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_string();
                axum::Json(serde_json::json!({"seen_key": key}))
            }),
        );
        let node = fake_node(app).await;
        let (status, body, _ctype) = forward(
            &node.url,
            "the-remote-key",
            reqwest::Method::GET,
            "/api/engines",
            vec![],
        )
        .await
        .expect("the relay reached the node");
        assert!(status.is_success());
        let v: serde_json::Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(v["seen_key"], serde_json::json!("the-remote-key"));
    }

    /// The relay passes the node's status through rather than flattening every
    /// answer to 200: a 404 on the far side is a 404 here.
    #[tokio::test]
    async fn the_relay_passes_the_remote_status_through() {
        let app = Router::new().route(
            "/api/nope",
            get(|| async { (axum::http::StatusCode::NOT_FOUND, "nope") }),
        );
        let node = fake_node(app).await;
        let (status, _body, _ct) =
            forward(&node.url, "k", reqwest::Method::GET, "/api/nope", vec![])
                .await
                .expect("the relay reached the node");
        assert_eq!(status, reqwest::StatusCode::NOT_FOUND);
    }

    /// A POST body must arrive intact, or a bulk action on a remote node acts
    /// on nothing.
    #[tokio::test]
    async fn the_relay_carries_the_body_it_was_given() {
        let app = Router::new().route("/api/echo", post(|body: String| async move { body }));
        let node = fake_node(app).await;
        let (status, body, _ct) = forward(
            &node.url,
            "k",
            reqwest::Method::POST,
            "/api/echo",
            br#"{"hashes":["a","b"]}"#.to_vec(),
        )
        .await
        .expect("the relay reached the node");
        assert!(status.is_success());
        assert_eq!(String::from_utf8_lossy(&body), r#"{"hashes":["a","b"]}"#);
    }

    /// A node that is not there is an Err, not a silent empty answer that the
    /// fleet page would merge as "this node has nothing".
    #[tokio::test]
    async fn relaying_to_a_node_that_is_not_there_is_an_error() {
        let out = forward(
            "http://127.0.0.1:1",
            "k",
            reqwest::Method::GET,
            "/api/engines",
            vec![],
        )
        .await;
        assert!(
            out.is_err(),
            "an unreachable node must not look like an empty one"
        );
    }

    /// Fetching a metainfo the node does not have is a reported failure, never
    /// an empty torrent file that would be stored as if it were real.
    #[tokio::test]
    async fn fetching_a_metainfo_the_node_does_not_have_is_refused() {
        let app = Router::new().route(
            "/api/torrents/{hash}/torrent",
            get(|| async { (axum::http::StatusCode::NOT_FOUND, "no such torrent") }),
        );
        let node = fake_node(app).await;
        let out = fetch_metainfo(&node.url, "k", &"0".repeat(40), "race").await;
        assert!(out.is_err(), "a missing metainfo is an error: {out:?}");
    }

    #[tokio::test]
    async fn fetching_a_metainfo_from_a_node_that_is_not_there_says_it_is_unreachable() {
        let out = fetch_metainfo("http://127.0.0.1:1", "k", &"0".repeat(40), "race").await;
        match out {
            Err(e) => assert!(e.contains("unreachable"), "got {e}"),
            Ok(_) => panic!("there is nothing to fetch from"),
        }
    }

    // ---- probe: what each kind of refusal is called ------------------------

    use axum::extract::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    fn status_only(code: u16) -> Router {
        Router::new().route(
            "/api/status",
            get(move || async move { (axum::http::StatusCode::from_u16(code).unwrap(), "x") }),
        )
    }

    /// Nothing listening is reported as a refused connection, a class the
    /// operator can act on, and not as the generic "unreachable".
    #[tokio::test]
    async fn a_refused_connection_is_named_as_such() {
        let h = probe("http://127.0.0.1:1", "key").await;
        assert!(!h.online);
        assert_eq!(h.error, "connexion refusee");
        assert!(h.version.is_empty() && h.engines.is_empty() && h.torrents == 0);
    }

    /// 401 and 403 are the credential's fault; any other failing status is
    /// reported by its code. They need opposite fixes.
    #[tokio::test]
    async fn a_probe_tells_a_bad_key_from_a_failing_node() {
        for code in [401u16, 403] {
            let node = fake_node(status_only(code)).await;
            let h = probe(&node.url, "key").await;
            assert!(!h.online, "{code}");
            assert_eq!(h.error, "cle API refusee", "{code}");
        }
        let node = fake_node(status_only(500)).await;
        let h = probe(&node.url, "key").await;
        assert!(!h.online);
        assert_eq!(h.error, "HTTP 500");
        let node = fake_node(status_only(404)).await;
        assert_eq!(probe(&node.url, "key").await.error, "HTTP 404");
    }

    /// A 200 that is not JSON means another program sits on that port.
    #[tokio::test]
    async fn a_200_that_is_not_json_is_not_a_hydra() {
        let app = Router::new().route("/api/status", get(|| async { "<html>hello</html>" }));
        let node = fake_node(app).await;
        let h = probe(&node.url, "key").await;
        assert!(!h.online);
        assert_eq!(h.error, "reponse non-Hydra");
    }

    /// A node that redirects to ANOTHER host is not followed: the key sits in
    /// a header the HTTP client would otherwise carry across, and the other
    /// host never sees it.
    #[tokio::test]
    async fn a_redirect_to_another_host_is_not_followed_and_the_key_stays_home() {
        let seen: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
        let seen_b = seen.clone();
        let other = fake_node(
            Router::new().fallback(move |headers: axum::http::HeaderMap| {
                let seen = seen_b.clone();
                async move {
                    if let Some(k) = headers.get("x-api-key").and_then(|v| v.to_str().ok()) {
                        seen.lock().unwrap().push(k.to_string());
                    }
                    axum::Json(
                        serde_json::json!({"version": "9.9.9", "hoard": {"total_torrents": 1}}),
                    )
                }
            }),
        )
        .await;
        // Same machine, spelled differently: another host as far as a
        // redirect is concerned.
        let target = other.url.replace("127.0.0.1", "localhost");
        let app = Router::new().fallback(move || {
            let target = target.clone();
            async move { axum::response::Redirect::temporary(&format!("{target}/api/status")) }
        });
        let node = fake_node(app).await;
        let h = probe(&node.url, "secret-node-key").await;
        assert!(!h.online, "a cross-host redirect is not an answer: {h:?}");
        assert_eq!(h.error, "HTTP 307");
        assert!(
            seen.lock().unwrap().is_empty(),
            "the key reached the other host: {:?}",
            seen.lock().unwrap()
        );
    }

    /// A redirect that stays on the node (another path) is still followed.
    #[tokio::test]
    async fn a_redirect_on_the_same_host_is_followed() {
        let app = Router::new()
            .route(
                "/api/status",
                get(|| async { axum::response::Redirect::temporary("/moved/status") }),
            )
            .route(
                "/moved/status",
                get(|| async {
                    axum::Json(
                        serde_json::json!({"version": "4.30.0", "hoard": {"total_torrents": 3}}),
                    )
                }),
            );
        let node = fake_node(app).await;
        let h = probe(&node.url, "key").await;
        assert!(h.online, "{h:?}");
        assert_eq!(h.version, "4.30.0");
    }

    /// A status answer past the cap is refused with a reason, not held whole.
    #[tokio::test]
    async fn a_status_answer_past_the_cap_is_an_error_not_an_allocation() {
        let big = "a".repeat(16 * 1024 * 1024 + 1);
        let app = Router::new().route(
            "/api/status",
            get(move || {
                let big = big.clone();
                async move { axum::Json(serde_json::json!({"version": "4.30.0", "pad": big})) }
            }),
        );
        let node = fake_node(app).await;
        let h = probe(&node.url, "key").await;
        assert!(!h.online, "an answer past the cap is not read: {h:?}");
        assert_eq!(h.error, "reponse trop grosse");
    }

    /// A relayed answer is held to its cap, and the refusal says so; one
    /// within the cap comes back whole.
    #[tokio::test]
    async fn a_relayed_answer_past_its_cap_is_refused_with_a_reason() {
        let app = Router::new().route("/api/big", get(|| async { "x".repeat(2048) }));
        let node = fake_node(app).await;
        let ok = forward_within(
            &node.url,
            "k",
            reqwest::Method::GET,
            "/api/big",
            vec![],
            4096,
        )
        .await
        .expect("within the cap");
        assert_eq!(ok.1.len(), 2048);
        let err = forward_within(
            &node.url,
            "k",
            reqwest::Method::GET,
            "/api/big",
            vec![],
            1024,
        )
        .await
        .expect_err("past the cap");
        assert!(err.contains("larger than"), "{err}");
    }

    /// Every answer decoded here is held to the cap of a JSON answer.
    #[tokio::test]
    async fn a_forwarded_answer_is_held_to_the_json_cap() {
        let app = Router::new().route("/api/engines", get(|| async { " ".repeat(20 << 20) }));
        let node = fake_node(app).await;
        let got = forward(&node.url, "k", reqwest::Method::GET, "api/engines", vec![]).await;
        let read = got.as_ref().map(|r| r.1.len());
        assert!(
            read.as_ref().is_err_and(|e| e.contains("larger than")),
            "read {read:?} bytes"
        );
    }

    /// A node over cleartext http:// to a host outside loopback and the
    /// managed WireGuard networks is reported; https, loopback and a managed
    /// network are not.
    #[test]
    fn cleartext_nodes_are_reported_unless_loopback_https_or_in_a_managed_network() {
        use typhon_engine::peer::proxy_protocol::Cidr;
        let n = |name: &str, url: &str| (name.to_string(), url.to_string());
        let nodes = vec![
            n("lan", "http://192.0.2.10:8199"),
            n("named", "http://box.example:8199"),
            n("tls", "https://192.0.2.11:8199"),
            n("local", "http://127.0.0.1:8199"),
            n("local6", "http://[::1]:8199"),
            n("localname", "http://localhost:8199"),
            n("wg", "http://198.51.100.7:8199"),
            n("wg6", "http://[2001:db8::7]:8199"),
            n("junk", "not a url"),
        ];
        let managed = vec![
            Cidr::parse("198.51.100.2/24").unwrap(),
            Cidr::parse("2001:db8::2/64").unwrap(),
        ];
        let names: Vec<String> = cleartext_nodes(&nodes, &managed)
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(names, vec!["lan", "named"]);
        // With no managed network, the WireGuard-side ones are reported too.
        assert_eq!(cleartext_nodes(&nodes, &[]).len(), 4);
    }

    /// A node over cleartext http:// outside loopback and the managed
    /// WireGuard networks is refused, with what to do; https, loopback and a
    /// managed network are not.
    #[test]
    fn cleartext_refusal_names_the_fix_and_spares_https_loopback_and_wireguard() {
        use typhon_engine::peer::proxy_protocol::Cidr;
        let managed = vec![Cidr::parse("198.51.100.2/24").unwrap()];
        for url in ["http://192.0.2.10:8199", "http://box.example:8199"] {
            let why = cleartext_refusal(url, &managed).unwrap_or_default();
            assert!(
                why.contains("https") && why.contains("WireGuard"),
                "{url}: {why}"
            );
        }
        for url in [
            "https://192.0.2.11:8199",
            "http://127.0.0.1:8199",
            "http://[::1]:8199",
            "http://localhost:8199",
            "http://198.51.100.7:8199",
            // The IPv6 form of the same addresses: the same answer.
            "http://[::ffff:127.0.0.1]:8199",
            "http://[::ffff:198.51.100.7]:8199",
        ] {
            assert!(cleartext_refusal(url, &managed).is_none(), "{url}");
        }
    }

    /// Every call to a node says the refusal instead of reaching for the
    /// network: no key, token or .torrent is sent, and no answer is read.
    #[tokio::test]
    async fn no_call_reaches_a_node_declared_over_cleartext_http() {
        let url = "http://192.0.2.50:8199";
        let key = "k";
        let h = probe(url, key).await;
        assert!(!h.online && h.error.contains("cleartext"), "{}", h.error);
        let e = forward(url, key, reqwest::Method::GET, "/api/status", Vec::new())
            .await
            .unwrap_err();
        assert!(e.contains("cleartext"), "{e}");
        let e = remote_progress(url, key, "ab", "").await.unwrap_err();
        assert!(e.contains("cleartext"), "{e}");
        let e = rotate_key(url, key).await.unwrap_err();
        assert!(e.contains("cleartext"), "{e}");
        let e = fetch_metainfo(url, key, "ab", "").await.unwrap_err();
        assert!(e.contains("cleartext"), "{e}");
        let e = prove_pieces(url, key, "ab", &[0], b"n").await.unwrap_err();
        assert!(e.contains("cleartext"), "{e}");
        let e = handoff(url, key, "ab", vec![1], "from", "", "", &Default::default())
            .await
            .unwrap_err();
        assert!(e.contains("cleartext"), "{e}");
        let opts = RemoteAdd {
            category: "",
            engine: "",
            paused: false,
            seed_mode: false,
            seed_only: false,
            tags: "",
            save_path: "",
        };
        match add_magnet(url, key, "magnet:?xt=urn:btih:ab", &opts).await {
            RemoteOutcome::Refused(why) => assert!(why.contains("cleartext"), "{why}"),
            _ => panic!("a magnet was sent over cleartext"),
        }
        match add_torrent(url, key, vec![1, 2, 3], "x", &opts).await {
            RemoteOutcome::Refused(why) => assert!(why.contains("cleartext"), "{why}"),
            _ => panic!("a torrent was sent over cleartext"),
        }
    }

    /// The node's own engine list wins over the shape of /api/status, and it
    /// is sorted; the torrent total still comes from the status sections.
    #[tokio::test]
    async fn the_engine_list_comes_from_the_engines_route_when_it_answers() {
        let app = Router::new()
            .route(
                "/api/status",
                get(|| async {
                    axum::Json(serde_json::json!({
                        "version": "4.30.0",
                        "hoard": {"total_torrents": 10},
                        "race": {"torrents": 5},
                        "baseline": {"global_uploaded": 7}
                    }))
                }),
            )
            .route(
                "/api/engines",
                get(|| async {
                    axum::Json(serde_json::json!([{"id": "vpn2"}, {"id": "hoard"}, {"id": "race"}, {"nameless": 1}]))
                }),
            );
        let node = fake_node(app).await;
        let h = probe(&node.url, "key").await;
        assert!(h.online);
        assert_eq!(
            h.engines,
            vec!["hoard", "race", "vpn2"],
            "sorted, entries without an id skipped"
        );
        assert_eq!(h.torrents, 15);
        assert_eq!(h.version, "4.30.0");
    }

    /// A node old enough to answer `[]`, or not to have the route at all,
    /// is still legible through the sections of /api/status.
    #[tokio::test]
    async fn an_old_node_falls_back_to_the_shape_of_its_status() {
        for engines_route in [
            Some(serde_json::json!([])),
            Some(serde_json::json!({"not": "a list"})),
            None,
        ] {
            let mut app = Router::new().route(
                "/api/status",
                get(|| async {
                    axum::Json(serde_json::json!({
                        "race": {"torrents": 2},
                        "hoard": {"total_torrents": 3},
                        "uptime": 12
                    }))
                }),
            );
            if let Some(body) = engines_route {
                app = app.route(
                    "/api/engines",
                    get(move || {
                        let b = body.clone();
                        async move { axum::Json(b) }
                    }),
                );
            }
            let node = fake_node(app).await;
            let h = probe(&node.url, "key").await;
            assert!(h.online);
            assert_eq!(h.engines, vec!["hoard", "race"]);
            assert_eq!(h.torrents, 5);
            assert!(
                h.version.is_empty(),
                "no version declared is an empty one, not a guess"
            );
        }
    }

    type Seen = Arc<Mutex<Vec<(String, String, String)>>>;

    /// The key travels on both calls of a probe, in the header and never in
    /// the URL.
    #[tokio::test]
    async fn a_probe_sends_its_key_on_every_call_and_never_in_the_url() {
        let seen: Seen = Arc::default();
        let rec = |seen: Seen| {
            move |uri: axum::http::Uri, headers: axum::http::HeaderMap| {
                let seen = seen.clone();
                async move {
                    let k = headers
                        .get("x-api-key")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    seen.lock().unwrap().push((
                        uri.path().to_string(),
                        uri.query().unwrap_or("").to_string(),
                        k,
                    ));
                    axum::Json(serde_json::json!({"hoard": {"total_torrents": 1}}))
                }
            }
        };
        let app = Router::new()
            .route("/api/status", get(rec(seen.clone())))
            .route("/api/engines", get(rec(seen.clone())));
        let node = fake_node(app).await;
        probe(&node.url, "0123456789abcdef0123456789abcdef").await;
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        for (path, query, key) in seen.iter() {
            assert_eq!(key, "0123456789abcdef0123456789abcdef", "{path}");
            assert!(query.is_empty(), "{path} carries no query");
        }
    }

    /// The UI reads absent fields as "unknown": an offline node serialises
    /// without version or engines, only with its reason.
    #[test]
    fn an_offline_health_omits_what_it_does_not_know() {
        let v = serde_json::to_value(Health {
            online: false,
            error: "timeout".into(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            v,
            serde_json::json!({"online": false, "torrents": 0, "error": "timeout"})
        );
        let v = serde_json::to_value(Health {
            online: true,
            version: "1".into(),
            engines: vec!["race".into()],
            torrents: 3,
            error: String::new(),
        })
        .unwrap();
        assert_eq!(
            v,
            serde_json::json!({"online": true, "version": "1", "engines": ["race"], "torrents": 3})
        );
    }

    // ---- forward ------------------------------------------------------------

    /// A relayed body is declared as JSON, and an empty one carries no
    /// content type at all.
    #[tokio::test]
    async fn the_relay_declares_a_body_as_json_and_an_empty_request_has_none() {
        let app = Router::new().route(
            "/api/ct",
            post(|headers: axum::http::HeaderMap, body: String| async move {
                let ct = headers
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("none")
                    .to_string();
                axum::Json(serde_json::json!({"ct": ct, "len": body.len()}))
            }),
        );
        let node = fake_node(app).await;
        let (_, body, _) = forward(
            &node.url,
            "k",
            reqwest::Method::POST,
            "api/ct",
            b"{}".to_vec(),
        )
        .await
        .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["ct"], "application/json");
        assert_eq!(v["len"], 2);
        let (_, body, _) = forward(&node.url, "k", reqwest::Method::POST, "/api/ct", vec![])
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["ct"], "none");
        assert_eq!(v["len"], 0);
    }

    /// The far side's content type comes back with the bytes, and an answer
    /// that names none is taken for JSON.
    #[tokio::test]
    async fn the_relay_returns_the_content_type_of_the_answer() {
        let app = Router::new()
            .route("/text", get(|| async { "plain words" }))
            .route(
                "/bare",
                get(|| async {
                    axum::http::Response::builder()
                        .body(axum::body::Body::from("{}"))
                        .unwrap()
                }),
            );
        let node = fake_node(app).await;
        let (_, body, ct) = forward(&node.url, "k", reqwest::Method::GET, "/text", vec![])
            .await
            .unwrap();
        assert_eq!(body, b"plain words");
        assert!(ct.starts_with("text/plain"), "{ct}");
        let (_, _, ct) = forward(&node.url, "k", reqwest::Method::GET, "/bare", vec![])
            .await
            .unwrap();
        assert_eq!(ct, "application/json");
    }

    /// The URL's trailing slash and the path's leading one are both absorbed.
    #[tokio::test]
    async fn the_relay_joins_url_and_path_with_exactly_one_slash() {
        let app = Router::new().route("/a/b", get(|| async { "ok" }));
        let node = fake_node(app).await;
        for (url, path) in [
            (node.url.clone(), "/a/b"),
            (format!("{}/", node.url), "a/b"),
            (format!("{}/", node.url), "//a/b"),
        ] {
            let (status, _, _) = forward(&url, "k", reqwest::Method::GET, path, vec![])
                .await
                .unwrap();
            assert!(status.is_success(), "{url} + {path}");
        }
    }

    #[tokio::test]
    async fn i2p_node_transfers_are_refused_before_upload() {
        let app = Router::new()
            .route(
                "/api/engines",
                get(|| async {
                    axum::Json(
                        serde_json::json!([{"id":"hidden", "network":"i2p", "listen_port":1234}]),
                    )
                }),
            )
            .route(
                "/api/torrents/upload",
                post(|| async {
                    panic!("must not upload across networks");
                    #[allow(unreachable_code)]
                    ""
                }),
            );
        let node = fake_node(app).await;
        for engine in ["", "hidden"] {
            assert!(handoff(
                &node.url,
                "k",
                HASH,
                vec![],
                "192.0.2.1:1",
                "",
                engine,
                &Default::default()
            )
            .await
            .is_err());
        }
        let node = fake_node(metainfo_node(
            serde_json::json!([{"id":"hidden", "network":"i2p", "listen_port":1234}]),
        ))
        .await;
        assert!(fetch_metainfo(&node.url, "k", &metainfo().1, "hidden")
            .await
            .unwrap_err()
            .contains("I2P"));
    }

    // ---- handoff -----------------------------------------------------------

    type Upload = (String, Option<String>, Vec<u8>);

    /// A receiving node: knows `categories`, records what its upload route
    /// is sent, answers `upload_status`, and echoes peers.
    struct Receiver {
        node: FakeNode,
        uploads: Arc<Mutex<Vec<Upload>>>,
        upload_key: Arc<Mutex<String>>,
        peers: Arc<Mutex<Vec<String>>>,
        categories_asked: Arc<AtomicUsize>,
    }

    async fn receiver(categories: serde_json::Value, upload_status: u16) -> Receiver {
        let uploads: Arc<Mutex<Vec<Upload>>> = Arc::default();
        let upload_key: Arc<Mutex<String>> = Arc::default();
        let peers: Arc<Mutex<Vec<String>>> = Arc::default();
        let categories_asked = Arc::new(AtomicUsize::new(0));
        let (u, uk, p, ca) = (
            uploads.clone(),
            upload_key.clone(),
            peers.clone(),
            categories_asked.clone(),
        );
        let app = Router::new()
            .route("/api/engines", get(|| async { axum::Json(serde_json::json!([
                {"id":"race", "network":"standard"}, {"id":"hoard", "network":"standard"}, {"id":"vpn1", "network":"standard"}
            ])) }))
            .route(
                "/api/categories",
                get(move || {
                    let (c, ca) = (categories.clone(), ca.clone());
                    async move {
                        ca.fetch_add(1, Ordering::SeqCst);
                        axum::Json(c)
                    }
                }),
            )
            .route(
                "/api/torrents/upload",
                post(
                    move |headers: axum::http::HeaderMap, mut mp: axum::extract::Multipart| {
                        let (u, uk) = (u.clone(), uk.clone());
                        async move {
                            *uk.lock().unwrap() = headers
                                .get("x-api-key")
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or("")
                                .to_string();
                            while let Some(f) = mp.next_field().await.unwrap() {
                                let name = f.name().unwrap_or("").to_string();
                                let file = f.file_name().map(String::from);
                                let data = f.bytes().await.unwrap().to_vec();
                                u.lock().unwrap().push((name, file, data));
                            }
                            (
                                axum::http::StatusCode::from_u16(upload_status).unwrap(),
                                "x",
                            )
                        }
                    },
                ),
            )
            .route(
                "/api/torrents/:hash/peers",
                post(move |Path(hash): Path<String>, body: String| {
                    let p = p.clone();
                    async move {
                        p.lock().unwrap().push(format!("{hash} {body}"));
                        axum::Json(serde_json::json!({"added": 1}))
                    }
                }),
            );
        Receiver {
            node: fake_node(app).await,
            uploads,
            upload_key,
            peers,
            categories_asked,
        }
    }

    const HASH: &str = "0123456789abcdef0123456789abcdef01234567";

    /// The category is checked BEFORE the metainfo travels: a category the
    /// far side does not know is refused by name, with the ones that would
    /// work, and nothing is uploaded -- it could land in the wrong tier.
    #[tokio::test]
    async fn a_handoff_to_an_unknown_category_is_refused_before_anything_is_sent() {
        let r = receiver(
            serde_json::json!([{"name": "movies"}, {"name": "series"}, {"nope": 1}]),
            200,
        )
        .await;
        let err = handoff(
            &r.node.url,
            "k",
            HASH,
            b"meta".to_vec(),
            "192.0.2.7:16171",
            "books",
            "",
            &Default::default(),
        )
        .await
        .unwrap_err();
        assert!(err.contains("no category books"), "{err}");
        assert!(
            err.contains("movies, series"),
            "lists what would work: {err}"
        );
        assert!(r.uploads.lock().unwrap().is_empty(), "nothing was uploaded");
        assert!(r.peers.lock().unwrap().is_empty());
    }

    /// A known category goes on, with the category, the engine and the file
    /// named after the hash; then the sender is announced as the peer.
    #[tokio::test]
    async fn a_handoff_uploads_the_metainfo_then_names_the_sender_as_a_peer() {
        let r = receiver(serde_json::json!([{"name": "movies"}]), 200).await;
        let out = handoff(
            &r.node.url,
            "remote-key",
            HASH,
            b"METAINFO".to_vec(),
            "192.0.2.7:16171",
            "movies",
            "vpn1",
            &Default::default(),
        )
        .await
        .expect("handed off");
        assert_eq!(out["status"], "ok");
        assert_eq!(out["info_hash"], HASH);
        assert_eq!(out["from"], "192.0.2.7:16171");
        assert_eq!(
            out["peer"],
            serde_json::json!({"added": 1}),
            "the node's answer to the peer call comes back"
        );
        assert_eq!(*r.upload_key.lock().unwrap(), "remote-key");

        let up = r.uploads.lock().unwrap();
        let torrents = up
            .iter()
            .find(|(n, _, _)| n == "torrents")
            .expect("the metainfo part");
        assert_eq!(
            torrents.1.as_deref(),
            Some(format!("{HASH}.torrent").as_str())
        );
        assert_eq!(torrents.2, b"METAINFO");
        let text = |n: &str| {
            up.iter()
                .find(|(k, _, _)| k == n)
                .map(|(_, _, d)| String::from_utf8_lossy(d).into_owned())
        };
        assert_eq!(text("category").as_deref(), Some("movies"));
        assert_eq!(text("engine").as_deref(), Some("vpn1"));
        let peers = r.peers.lock().unwrap();
        assert_eq!(peers.len(), 1);
        let (h, body) = peers[0].split_once(' ').unwrap();
        assert_eq!(h, HASH);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(body).unwrap(),
            serde_json::json!({"peers": ["192.0.2.7:16171"]})
        );
    }

    /// With no category nor engine named, neither the category lookup nor
    /// those form fields exist: the far side decides.
    #[tokio::test]
    async fn a_handoff_with_no_category_asks_nothing_and_sends_neither_field() {
        let r = receiver(serde_json::json!([]), 200).await;
        handoff(
            &r.node.url,
            "k",
            HASH,
            b"m".to_vec(),
            "192.0.2.7:1",
            "",
            "",
            &Default::default(),
        )
        .await
        .expect("handed off");
        assert_eq!(r.categories_asked.load(Ordering::SeqCst), 0);
        let up = r.uploads.lock().unwrap();
        assert!(
            up.iter().all(|(n, _, _)| n != "category" && n != "engine"),
            "only the torrent part: {:?}",
            up.iter().map(|u| &u.0).collect::<Vec<_>>()
        );
    }

    /// A node that lists no category at all cannot refuse one: the transfer
    /// goes on and the far side's own answer decides.
    #[tokio::test]
    async fn a_node_with_an_empty_category_list_does_not_block_the_handoff() {
        let r = receiver(serde_json::json!([]), 200).await;
        handoff(
            &r.node.url,
            "k",
            HASH,
            b"m".to_vec(),
            "192.0.2.7:1",
            "anything",
            "",
            &Default::default(),
        )
        .await
        .expect("handed off");
        assert_eq!(r.categories_asked.load(Ordering::SeqCst), 1);
        assert_eq!(
            r.uploads.lock().unwrap().len(),
            2,
            "torrent part + category"
        );
    }

    /// The far side refusing the upload is reported with its code, and the
    /// sender is NOT announced for a torrent that was not taken.
    #[tokio::test]
    async fn a_refused_upload_stops_the_handoff_with_the_status() {
        let r = receiver(serde_json::json!([]), 503).await;
        let err = handoff(
            &r.node.url,
            "k",
            HASH,
            b"m".to_vec(),
            "192.0.2.7:1",
            "",
            "",
            &Default::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "the node refused the torrent: HTTP 503");
        assert!(r.peers.lock().unwrap().is_empty());
    }

    /// A node that is gone reads as one that did not accept the metainfo.
    #[tokio::test]
    async fn a_handoff_to_a_node_that_is_gone_says_the_metainfo_was_not_accepted() {
        let err = handoff(
            "http://127.0.0.1:1",
            "k",
            HASH,
            b"m".to_vec(),
            "192.0.2.7:1",
            "",
            "",
            &Default::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "cannot verify remote engine networks");
    }

    // ---- remote_progress --------------------------------------------------------

    /// A node whose engines each answer a page with `rows`, as
    /// `/api/engines/<id>/page` does. `None` for an engine = answers 500.
    async fn paged_node(engines: Vec<(&'static str, Option<serde_json::Value>)>) -> FakeNode {
        let ids: Vec<serde_json::Value> = engines
            .iter()
            .map(|(id, _)| serde_json::json!({"id": id}))
            .collect();
        let pages: Arc<std::collections::HashMap<String, Option<serde_json::Value>>> = Arc::new(
            engines
                .into_iter()
                .map(|(id, p)| (id.to_string(), p))
                .collect(),
        );
        let app = Router::new()
            .route(
                "/api/engines",
                get(move || {
                    let ids = ids.clone();
                    async move { axum::Json(ids) }
                }),
            )
            .route(
                "/api/engines/:id/page",
                get(move |Path(id): Path<String>| {
                    let pages = pages.clone();
                    async move {
                        match pages.get(&id).cloned().flatten() {
                            Some(v) => (axum::http::StatusCode::OK, axum::Json(v)),
                            None => (
                                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                                axum::Json(serde_json::json!({})),
                            ),
                        }
                    }
                }),
            );
        fake_node(app).await
    }

    fn row(hash: &str, progress: f64) -> serde_json::Value {
        serde_json::json!({"info_hash": hash, "progress": progress})
    }

    /// With no engine named every engine is asked and the furthest copy
    /// counts: the far side's category decided where it went.
    #[tokio::test]
    async fn the_furthest_engine_copy_is_the_progress() {
        let node = paged_node(vec![
            ("race", Some(serde_json::json!({"rows": [row(HASH, 0.25)]}))),
            (
                "hoard",
                Some(serde_json::json!({"rows": [row(HASH, 0.75)]})),
            ),
            ("vpn1", Some(serde_json::json!({"rows": []}))),
        ])
        .await;
        assert_eq!(
            remote_progress(&node.url, "k", HASH, "").await,
            Ok(Some(0.75))
        );
    }

    /// The page search also matches names: a row that is not this hash is
    /// not this torrent, and the hash compares without regard to case.
    #[tokio::test]
    async fn a_row_with_another_hash_is_not_our_torrent() {
        let other = "ffffffffffffffffffffffffffffffffffffffff";
        let node = paged_node(vec![(
            "race",
            Some(serde_json::json!({"rows": [row(other, 1.0)]})),
        )])
        .await;
        assert_eq!(
            remote_progress(&node.url, "k", HASH, "race").await,
            Ok(None),
            "answered, but nothing of ours yet"
        );
        let node = paged_node(vec![(
            "race",
            Some(serde_json::json!({"rows": [row(other, 1.0), row(&HASH.to_uppercase(), 0.5)]})),
        )])
        .await;
        assert_eq!(
            remote_progress(&node.url, "k", HASH, "race").await,
            Ok(Some(0.5))
        );
    }

    /// A row with no progress figure counts as nothing downloaded -- not as
    /// complete, which would delete the local copy.
    #[tokio::test]
    async fn a_row_without_progress_is_not_a_finished_copy() {
        let node = paged_node(vec![(
            "race",
            Some(serde_json::json!({"rows": [{"info_hash": HASH}]})),
        )])
        .await;
        assert_eq!(
            remote_progress(&node.url, "k", HASH, "race").await,
            Ok(Some(0.0))
        );
    }

    /// One engine failing does not hide another's answer; every engine
    /// failing is an error, not "not there yet".
    #[tokio::test]
    async fn an_engine_that_fails_is_skipped_unless_all_do() {
        let node = paged_node(vec![
            ("race", None),
            ("hoard", Some(serde_json::json!({"rows": [row(HASH, 0.5)]}))),
        ])
        .await;
        assert_eq!(
            remote_progress(&node.url, "k", HASH, "").await,
            Ok(Some(0.5))
        );
        let node = paged_node(vec![("race", None), ("hoard", None)]).await;
        assert_eq!(
            remote_progress(&node.url, "k", HASH, "").await,
            Err("the node did not answer for any engine".to_string())
        );
    }

    #[tokio::test]
    async fn progress_from_a_node_that_is_gone_or_has_no_engine_list_is_an_error() {
        assert_eq!(
            remote_progress("http://127.0.0.1:1", "k", HASH, "").await,
            Err("the node is unreachable".to_string())
        );
        let app = Router::new().route("/api/engines", get(|| async { "not json" }));
        let node = fake_node(app).await;
        assert_eq!(
            remote_progress(&node.url, "k", HASH, "").await,
            Err("the node's engine list did not parse".to_string())
        );
        // A list that is not an array means no engine to ask.
        let app = Router::new().route(
            "/api/engines",
            get(|| async { axum::Json(serde_json::json!({"x": 1})) }),
        );
        let node = fake_node(app).await;
        assert_eq!(
            remote_progress(&node.url, "k", HASH, "").await,
            Err("the node did not answer for any engine".to_string())
        );
    }

    // ---- key rotation ------------------------------------------------------------

    fn rotation_node(
        rotate: (u16, serde_json::Value),
        confirm: u16,
        confirm_seen: Arc<Mutex<Vec<String>>>,
    ) -> Router {
        Router::new()
            .route(
                "/api/auth/api-key/rotate",
                post(move || {
                    let (code, body) = rotate.clone();
                    async move {
                        (
                            axum::http::StatusCode::from_u16(code).unwrap(),
                            axum::Json(body),
                        )
                    }
                }),
            )
            .route(
                "/api/auth/api-key/confirm",
                post(move |headers: axum::http::HeaderMap| {
                    let seen = confirm_seen.clone();
                    async move {
                        let k = headers
                            .get("x-api-key")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string();
                        seen.lock().unwrap().push(k);
                        (axum::http::StatusCode::from_u16(confirm).unwrap(), "x")
                    }
                }),
            )
    }

    const NEW_KEY: &str = "fedcba9876543210fedcba9876543210";

    /// The new key is confirmed with ITSELF in the header -- proof the
    /// controller received it -- and is what comes back.
    #[tokio::test]
    async fn rotation_confirms_with_the_key_it_was_given() {
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let node = fake_node(rotation_node(
            (200, serde_json::json!({"pending_key": NEW_KEY})),
            200,
            seen.clone(),
        ))
        .await;
        assert_eq!(rotate_key(&node.url, "old").await, Ok(NEW_KEY.to_string()));
        assert_eq!(*seen.lock().unwrap(), vec![NEW_KEY.to_string()]);
    }

    /// Each way the first call can be refused has its own advice, and none
    /// goes on to the confirmation.
    #[tokio::test]
    async fn a_refused_rotation_says_why_and_never_confirms() {
        let cases: [(u16, &str); 5] = [
            (
                401,
                "the node refused the current key: declare it again with its key",
            ),
            (
                403,
                "the node refused the current key: declare it again with its key",
            ),
            (404, "the node is too old to rotate its key (needs 4.4)"),
            (405, "the node is too old to rotate its key (needs 4.4)"),
            (500, "the node refused the rotation: HTTP 500"),
        ];
        for (code, want) in cases {
            let seen: Arc<Mutex<Vec<String>>> = Arc::default();
            let node = fake_node(rotation_node(
                (code, serde_json::json!({})),
                200,
                seen.clone(),
            ))
            .await;
            assert_eq!(
                rotate_key(&node.url, "old").await,
                Err(want.to_string()),
                "{code}"
            );
            assert!(
                seen.lock().unwrap().is_empty(),
                "{code}: no confirmation was attempted"
            );
        }
    }

    /// A key too short to be a key is not adopted, and a missing one is the
    /// same: nothing is confirmed.
    #[tokio::test]
    async fn a_pending_key_that_is_unusable_is_not_confirmed() {
        for body in [
            serde_json::json!({"pending_key": "short"}),
            serde_json::json!({}),
            serde_json::json!({"pending_key": 7}),
        ] {
            let seen: Arc<Mutex<Vec<String>>> = Arc::default();
            let node = fake_node(rotation_node((200, body), 200, seen.clone())).await;
            assert_eq!(
                rotate_key(&node.url, "old").await,
                Err("the node answered no usable key".to_string())
            );
            assert!(seen.lock().unwrap().is_empty());
        }
        let app = Router::new().route("/api/auth/api-key/rotate", post(|| async { "not json" }));
        let node = fake_node(app).await;
        assert_eq!(
            rotate_key(&node.url, "old").await,
            Err("the node's answer did not parse".to_string())
        );
    }

    /// The length floor is exact: a 16-character key is the shortest adopted
    /// (and is confirmed with itself), a 15-character one is refused.
    #[tokio::test]
    async fn a_pending_key_is_adopted_from_sixteen_characters_and_not_below() {
        let shortest = "0123456789abcdef";
        assert_eq!(shortest.len(), 16);
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let node = fake_node(rotation_node(
            (200, serde_json::json!({"pending_key": shortest})),
            200,
            seen.clone(),
        ))
        .await;
        assert_eq!(rotate_key(&node.url, "old").await, Ok(shortest.to_string()));
        assert_eq!(
            *seen.lock().unwrap(),
            vec![shortest.to_string()],
            "confirmed with itself"
        );

        let too_short = &shortest[..15];
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let node = fake_node(rotation_node(
            (200, serde_json::json!({"pending_key": too_short})),
            200,
            seen.clone(),
        ))
        .await;
        assert_eq!(
            rotate_key(&node.url, "old").await,
            Err("the node answered no usable key".to_string())
        );
        assert!(
            seen.lock().unwrap().is_empty(),
            "a 15-character key is never confirmed"
        );
    }

    /// A node that does not confirm keeps its old key, and the error says so.
    #[tokio::test]
    async fn a_failed_confirmation_is_reported_as_keeping_the_old_key() {
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let node = fake_node(rotation_node(
            (200, serde_json::json!({"pending_key": NEW_KEY})),
            401,
            seen,
        ))
        .await;
        assert_eq!(
            rotate_key(&node.url, "old").await,
            Err(
                "the node did not confirm the new key (HTTP 401); it keeps its old key".to_string()
            )
        );
        assert_eq!(
            rotate_key("http://127.0.0.1:1", "old").await,
            Err("the node is unreachable".to_string())
        );
    }

    /// The node side: a pending key is single-use, exact, and expires.
    /// One test, one lock: the pending key is process-wide.
    #[test]
    fn a_pending_key_is_single_use_exact_and_expires() {
        let _g = PENDING_KEY_TEST_LOCK.blocking_lock();
        let k = begin_local_rotation();
        assert!(k.len() >= 16, "a usable key: {k}");
        assert_eq!(take_pending_key(""), None, "empty never matches");
        assert_eq!(take_pending_key("not-it"), None);
        assert_eq!(
            take_pending_key(&format!("{k}x")),
            None,
            "a longer string is not the key"
        );
        assert_eq!(take_pending_key(&k), Some(k.clone()));
        assert_eq!(take_pending_key(&k), None, "consumed: a replay is refused");

        // A newer rotation replaces the earlier pending key.
        let first = begin_local_rotation();
        let second = begin_local_rotation();
        assert_ne!(first, second);
        assert_eq!(take_pending_key(&first), None);
        assert_eq!(take_pending_key(&second), Some(second.clone()));

        // Past its time-to-live the right key is refused, and forgotten.
        let stale = begin_local_rotation();
        let aged = std::time::Instant::now()
            .checked_sub(PENDING_KEY_TTL + Duration::from_secs(1))
            .expect("the host has been up longer than the TTL");
        *PENDING_KEY.lock().unwrap() = Some((stale.clone(), aged));
        assert_eq!(take_pending_key(&stale), None);
        assert!(
            PENDING_KEY.lock().unwrap().is_none(),
            "an expired key is dropped"
        );
        assert_eq!(take_pending_key(&stale), None);
    }

    // ---- fetch_metainfo ----------------------------------------------------------

    /// A small .torrent and its info hash.
    fn metainfo() -> (Vec<u8>, String) {
        let mut b =
            b"d4:infod6:lengthi16384e4:name4:held12:piece lengthi16384e6:pieces20:".to_vec();
        b.extend_from_slice(&[0xCD; 20]);
        b.extend_from_slice(b"ee");
        let meta = typhon_engine::torrent::metainfo::parse_torrent_bytes(&b).unwrap();
        (b, typhon_engine::torrent::hex_encode(&meta.info_hash))
    }

    fn metainfo_node(engines: serde_json::Value) -> Router {
        Router::new()
            .route(
                "/api/torrents/:hash/torrent",
                get(|| async { (axum::http::StatusCode::OK, metainfo().0) }),
            )
            .route(
                "/api/engines",
                get(move || {
                    let e = engines.clone();
                    async move { axum::Json(e) }
                }),
            )
    }

    /// The bytes are returned untouched, with the listening port of the
    /// engine named -- not of another one.
    #[tokio::test]
    async fn a_fetched_metainfo_comes_with_the_port_of_the_engine_asked() {
        let node = fake_node(metainfo_node(serde_json::json!([
            {"id": "race", "listen_port": 16171},
            {"id": "vpn1", "listen_port": 16380}
        ])))
        .await;
        let (blob, port) = fetch_metainfo(&node.url, "k", &metainfo().1, "vpn1")
            .await
            .unwrap();
        assert_eq!(blob, metainfo().0);
        assert_eq!(port, 16380);
        assert_eq!(
            fetch_metainfo(&node.url, "k", &metainfo().1, "race")
                .await
                .unwrap()
                .1,
            16171
        );
    }

    #[tokio::test]
    async fn a_fetch_names_the_engine_or_port_it_cannot_use() {
        let node = fake_node(metainfo_node(
            serde_json::json!([{"id": "race", "listen_port": 0}, {"id": "hoard"}]),
        ))
        .await;
        assert_eq!(
            fetch_metainfo(&node.url, "k", &metainfo().1, "vpn9")
                .await
                .unwrap_err(),
            "the node has no engine named vpn9"
        );
        assert_eq!(
            fetch_metainfo(&node.url, "k", &metainfo().1, "race")
                .await
                .unwrap_err(),
            "race has no listening port on that node"
        );
        assert_eq!(
            fetch_metainfo(&node.url, "k", &metainfo().1, "hoard")
                .await
                .unwrap_err(),
            "the node has no engine named hoard",
            "no port field is no engine we can dial"
        );
        let node = fake_node(metainfo_node(serde_json::json!({"not": "a list"}))).await;
        assert_eq!(
            fetch_metainfo(&node.url, "k", &metainfo().1, "race")
                .await
                .unwrap_err(),
            "the node has no engine named race"
        );
    }

    /// The refusal quotes the first eight characters of the hash and survives
    /// a hash shorter than that.
    #[tokio::test]
    async fn a_missing_metainfo_quotes_a_short_hash_without_panicking() {
        let app = Router::new().route(
            "/api/torrents/:hash/torrent",
            get(|| async { (axum::http::StatusCode::NOT_FOUND, "no") }),
        );
        let node = fake_node(app).await;
        assert_eq!(
            fetch_metainfo(&node.url, "k", HASH, "race")
                .await
                .unwrap_err(),
            "the node has no .torrent for 01234567: HTTP 404"
        );
        assert_eq!(
            fetch_metainfo(&node.url, "k", "abc", "race")
                .await
                .unwrap_err(),
            "the node has no .torrent for abc: HTTP 404"
        );
    }

    /// The .torrent arrived but the engine list did not: each is its own error.
    #[tokio::test]
    async fn a_fetch_whose_engine_list_is_broken_says_so() {
        let app = Router::new()
            .route(
                "/api/torrents/:hash/torrent",
                get(|| async { metainfo().0 }),
            )
            .route("/api/engines", get(|| async { "<html>" }));
        let node = fake_node(app).await;
        assert_eq!(
            fetch_metainfo(&node.url, "k", &metainfo().1, "race")
                .await
                .unwrap_err(),
            "the node's engine list did not parse"
        );
    }
}
