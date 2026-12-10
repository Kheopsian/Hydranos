//! Per-engine SAM 3.1 streaming. The loopback SOCKS adapter lets the existing
//! peer wire and HTTP stacks share ONE destination without resolving I2P in DNS.
//! Synthetic IPv6 addresses are bounded, internal peer handles, never dialled on
//! the IP network. Only registered handles or .i2p names can pass the adapter.
use sha2::{Digest, Sha256};
use std::{
    net::{Ipv6Addr, SocketAddr},
    sync::{Arc, Mutex, OnceLock, Weak},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_util::sync::CancellationToken;

const TIMEOUT: Duration = Duration::from_secs(90);
const MAX_LINE: usize = 8192;
const MAX_DESTINATIONS: usize = 65536;
const PEER_SLOTS: usize = 112;
const TRACKER_SLOTS: usize = 16;
type Lookup = (String, tokio::sync::oneshot::Sender<Result<String, String>>);
type Routes = std::collections::HashMap<String, Weak<Session>>;
static ROUTES: OnceLock<Mutex<Routes>> = OnceLock::new();

pub struct Session {
    sam: SocketAddr,
    id: String,
    pub destination: String,
    proxy: SocketAddr,
    peer_proxy: SocketAddr,
    password: String,
    peers: Mutex<lru::LruCache<SocketAddr, String>>,
    cancel: CancellationToken,
    lookup: tokio::sync::mpsc::Sender<Lookup>,
    names: Mutex<lru::LruCache<String, String>>,
}
impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("I2pSession")
            .field("sam", &self.sam)
            .finish_non_exhaustive()
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(routes) = ROUTES.get() {
            if let Ok(mut routes) = routes.try_lock() {
                routes.remove(&self.proxy_url());
            }
        }
    }
}
fn invalid(message: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, message)
}
// A transient accept error must not leave the SAM identity alive with a dead
// SOCKS listener. Retry with backoff; cancellation still shuts down promptly.
async fn accept_adapter<F, Fut>(
    accept: &mut F,
    cancel: &CancellationToken,
) -> Option<(TcpStream, SocketAddr)>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = std::io::Result<(TcpStream, SocketAddr)>>,
{
    loop {
        let result = tokio::select! {
            _ = cancel.cancelled() => return None,
            result = accept() => result,
        };
        match result {
            Ok(stream) => return Some(stream),
            Err(error) => tracing::warn!(%error, "I2P SOCKS accept failed; retrying"),
        }
        tokio::select! {
            _ = cancel.cancelled() => return None,
            _ = tokio::time::sleep(Duration::from_millis(100)) => {},
        }
    }
}
/// Normalize once during both TOML and JSON configuration deserialization.
pub fn deserialize_sam<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let value = <String as serde::Deserialize>::deserialize(d)?;
    Ok(value.trim().to_string())
}
/// Numeric address avoids sending a SAM router hostname to the host resolver.
pub fn endpoint(value: &str) -> Result<SocketAddr, String> {
    value
        .parse::<SocketAddr>()
        .ok()
        .filter(|a| a.port() != 0 && !a.ip().is_unspecified())
        .ok_or_else(|| "I2P SAM needs an IP:port, for example 127.0.0.1:7656".into())
}
/// Read exactly one bounded SAM line: a buffered reader must not consume the
/// first peer-wire bytes that may follow the destination in the same packet.
async fn line(s: &mut TcpStream) -> std::io::Result<String> {
    let mut out = Vec::new();
    while out.len() < MAX_LINE {
        let c = s.read_u8().await?;
        if c == b'\n' {
            return String::from_utf8(out).map_err(|_| invalid("non-ASCII SAM reply"));
        }
        if !c.is_ascii() || c == b'\r' {
            return Err(invalid("invalid SAM reply"));
        }
        out.push(c);
    }
    Err(invalid("SAM reply exceeds limit"))
}
fn field<'a>(reply: &'a str, key: &str) -> Option<&'a str> {
    reply
        .split_ascii_whitespace()
        .find_map(|s| s.strip_prefix(key))
}
async fn command(s: &mut TcpStream, cmd: &str, prefix: &str) -> std::io::Result<String> {
    s.write_all(cmd.as_bytes()).await?;
    let reply = line(s).await?;
    if !reply.starts_with(prefix) || field(&reply, "RESULT=") != Some("OK") {
        // Never echo SESSION STATUS, which contains private destination keys.
        return Err(invalid(&format!(
            "SAM {prefix} failed ({})",
            field(&reply, "RESULT=").unwrap_or("malformed reply")
        )));
    }
    Ok(reply)
}
async fn hello(at: SocketAddr) -> std::io::Result<TcpStream> {
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut s = TcpStream::connect(at).await?;
        command(&mut s, "HELLO VERSION MIN=3.1 MAX=3.1\n", "HELLO REPLY ").await?;
        Ok(s)
    })
    .await
    .map_err(|_| invalid("SAM hello timed out"))?
}
fn b64_destination(s: &str) -> bool {
    (516..=2048).contains(&s.len())
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-~=".contains(&c))
}
fn decode_destination(s: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let (mut value, mut bits) = (0u32, 0u32);
    for c in s.bytes().take_while(|c| *c != b'=') {
        let n = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'~' => 63,
            _ => return Err("invalid I2P destination encoding".into()),
        };
        value = (value << 6) | n as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((value >> bits) as u8);
        }
    }
    Ok(out)
}

/// Shared pre-DNS network boundary for announce, scrape and magnet trackers.
pub fn validate_tracker(url: &str, i2p: bool) -> Result<(), String> {
    let parsed = url::Url::parse(url).map_err(|_| "invalid tracker URL")?;
    if parsed.scheme() == "i2p" {
        return Err("I2P tracker unavailable; no SAM route".into());
    }
    let host = parsed
        .host_str()
        .unwrap_or("")
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let target_i2p = host.ends_with(".i2p");
    if i2p != target_i2p || (i2p && !matches!(parsed.scheme(), "http" | "https")) {
        return Err("tracker network does not match the engine (I2P/standard)".into());
    }
    Ok(())
}

/// Validate the actual announce route: a configured conventional proxy may
/// resolve .i2p itself. Direct standard announces must never ask host DNS.
pub fn validate_tracker_on(url: &str, proxy: &str) -> Result<(), String> {
    if for_proxy(proxy).is_some() {
        validate_tracker(url, true)
    } else if crate::tracker::http::announces_proxied(proxy) {
        let parsed = url::Url::parse(url).map_err(|_| "invalid tracker URL")?;
        if parsed.scheme() == "i2p" {
            return Err("I2P tracker unavailable; no SAM route".into());
        }
        Ok(())
    } else {
        validate_tracker(url, false)
    }
}

fn i2p_name(s: &str) -> bool {
    s.len() <= 2048
        && s.ends_with(".i2p")
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-~=".contains(&c))
}
fn base32(data: &[u8]) -> String {
    let mut out = String::new();
    let (mut value, mut bits) = (0u32, 0u32);
    for &b in data {
        value = (value << 8) | b as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(b"abcdefghijklmnopqrstuvwxyz234567"[((value >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(
            b"abcdefghijklmnopqrstuvwxyz234567"[((value << (5 - bits)) & 31) as usize] as char,
        );
    }
    out
}
impl Session {
    pub async fn start(sam: &str) -> Result<Arc<Self>, String> {
        let at = endpoint(sam)?;
        tokio::time::timeout(TIMEOUT, Self::create(at))
            .await
            .map_err(|_| {
                "I2P SAM startup timed out; ensure the router and SAM are enabled".to_string()
            })?
            .map_err(|e| format!("I2P SAM unavailable; ensure the router and SAM are enabled: {e}"))
    }
    async fn create(at: SocketAddr) -> std::io::Result<Arc<Self>> {
        let mut control = hello(at).await?;
        let id = format!("hydranos{:016x}", rand::random::<u64>());
        command(&mut control, &format!("SESSION CREATE STYLE=STREAM ID={id} DESTINATION=TRANSIENT SIGNATURE_TYPE=7 i2cp.leaseSetEncType=4,0 inbound.quantity=3 outbound.quantity=3\n"), "SESSION STATUS ").await?;
        let me = command(&mut control, "NAMING LOOKUP NAME=ME\n", "NAMING REPLY ").await?;
        let destination = field(&me, "VALUE=")
            .filter(|s| b64_destination(s))
            .ok_or_else(|| invalid("SAM returned no valid public destination"))?
            .to_string();
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let peer_listener = TcpListener::bind("127.0.0.1:0").await?;
        let (lookup, mut queries) = tokio::sync::mpsc::channel::<Lookup>(128);
        let session = Arc::new(Self {
            sam: at,
            id,
            destination,
            proxy: listener.local_addr()?,
            peer_proxy: peer_listener.local_addr()?,
            password: format!("{:032x}", rand::random::<u128>()),
            peers: Mutex::new(lru::LruCache::new(
                std::num::NonZeroUsize::new(MAX_DESTINATIONS).unwrap(),
            )),
            cancel: CancellationToken::new(),
            lookup,
            names: Mutex::new(lru::LruCache::new(
                std::num::NonZeroUsize::new(MAX_DESTINATIONS).unwrap(),
            )),
        });
        ROUTES
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session.proxy_url(), Arc::downgrade(&session));
        let cancel = session.cancel.clone();
        // The control connection owns the SAM identity. EOF or an error closes
        // every adapter stream; it never becomes a direct route or a new identity.
        tokio::spawn(async move {
            loop {
                let mut byte = [0];
                let request = tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = control.read(&mut byte) => break,
                    request = queries.recv() => request,
                };
                let Some((name, reply)) = request else { break };
                // Resolve on the control connection which owns the tunnels.
                // A standalone SAM lookup socket cannot resolve uncached b32
                // names with some router implementations.
                // The caller owns its deadline. Keep reading a timed-out
                // request's reply here: cancelling a partial SAM line would
                // lose framing or give that late reply to the next lookup.
                // A slow name must not destroy the identity or existing peers.
                if reply.is_closed() {
                    continue;
                }
                let lookup_command = format!("NAMING LOOKUP NAME={name}\n");
                let result = tokio::select! {
                    _ = cancel.cancelled() => break,
                    response = command(
                        &mut control,
                        &lookup_command,
                        "NAMING REPLY ",
                    ) => response,
                };
                let result = match result {
                    Ok(response) => field(&response, "VALUE=")
                        .filter(|s| b64_destination(s))
                        .map(str::to_string)
                        .ok_or_else(|| "SAM lookup returned invalid destination".into()),
                    Err(e) => Err(e.to_string()),
                };
                let _ = reply.send(result);
            }
            cancel.cancel();
        });
        // Distinct loopback endpoints keep tracker admission independent of
        // pending peer handshakes. Both use the same SAM identity and password.
        for (listener, limit) in [(listener, TRACKER_SLOTS), (peer_listener, PEER_SLOTS)] {
            let weak = Arc::downgrade(&session);
            let slots = Arc::new(tokio::sync::Semaphore::new(limit));
            let cancel = session.cancel.clone();
            tokio::spawn(async move {
                while let Some((stream, _)) =
                    accept_adapter(&mut || listener.accept(), &cancel).await
                {
                    let Some(session) = weak.upgrade() else { break };
                    // Wait for admission instead of turning local saturation into
                    // a false tracker/peer failure. The listener backlog is bounded.
                    let permit = tokio::select! {
                        _ = cancel.cancelled() => break,
                        permit = slots.clone().acquire_owned() => match permit {
                            Ok(permit) => permit,
                            Err(_) => break,
                        },
                    };
                    tokio::spawn(async move {
                        let cancel = session.cancel.clone();
                        tokio::select! { _ = cancel.cancelled() => {}, _ = session.serve(stream, permit) => {} }
                    });
                }
            });
        }
        Ok(session)
    }
    pub fn proxy_url(&self) -> String {
        format!("socks5h://hydranos:{}@{}", self.password, self.proxy)
    }
    pub fn socks(&self) -> Arc<crate::peer::Socks5Config> {
        Arc::new((
            self.peer_proxy.ip().to_string(),
            self.peer_proxy.port(),
            Some(("hydranos".into(), self.password.clone())),
        ))
    }
    pub fn stopped(&self) -> bool {
        self.cancel.is_cancelled()
    }
    pub fn close(&self) {
        self.cancel.cancel();
    }
    /// A handle only, not a routable address. Collision or LRU eviction fails
    /// closed: the adapter refuses unknown handles instead of dialling an IP.
    pub fn register(&self, destination: &str) -> Result<SocketAddr, String> {
        let destination = destination.strip_suffix(".i2p").unwrap_or(destination);
        let target = if b64_destination(destination) {
            destination.to_string()
        } else if i2p_name(&format!("{destination}.i2p")) && destination.ends_with(".b32") {
            format!("{destination}.i2p")
        } else {
            return Err("invalid I2P peer destination".into());
        };
        // Full destinations and compact b32 replies must use one peer
        // handle, including inbound peers announced by their full destination.
        let canonical = if b64_destination(&target) {
            let raw = decode_destination(&target)?;
            format!("{}.b32.i2p", base32(&Sha256::digest(raw)))
        } else {
            target.to_ascii_lowercase()
        };
        if b64_destination(&target) {
            self.names
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .put(canonical.clone(), target);
        }
        let digest = Sha256::digest(canonical.as_bytes());
        let mut bytes = [0u8; 16];
        bytes.copy_from_slice(&digest[..16]);
        bytes[0] = 0xfd;
        let addr = SocketAddr::new(Ipv6Addr::from(bytes).into(), 6881);
        let mut peers = self.peers.lock().unwrap_or_else(|e| e.into_inner());
        if peers.peek(&addr).is_some_and(|s| s != &canonical) {
            return Err("I2P peer handle collision".into());
        }
        peers.put(addr, canonical);
        Ok(addr)
    }
    async fn connect(&self, destination: &str) -> std::io::Result<TcpStream> {
        if self.stopped() {
            return Err(invalid("I2P session disconnected; restart the daemon"));
        }
        let mut stream = hello(self.sam).await?;
        // SAM 3.1 permits names on STREAM CONNECT in Java I2P, but explicit
        // NAMING LOOKUP also supports i2pd. Full destinations need no lookup.
        let destination = if b64_destination(destination) {
            destination.to_string()
        } else {
            if !i2p_name(destination) {
                return Err(invalid("I2P-only engine refuses non-I2P destination"));
            }
            let cached = self
                .names
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(destination)
                .cloned();
            if let Some(cached) = cached {
                cached
            } else {
                let (reply, result) = tokio::sync::oneshot::channel();
                let value = tokio::time::timeout(TIMEOUT, async {
                    self.lookup
                        .send((destination.to_string(), reply))
                        .await
                        .map_err(|_| invalid("SAM control disconnected"))?;
                    result
                        .await
                        .map_err(|_| invalid("SAM control disconnected"))?
                        .map_err(|e| invalid(&e))
                })
                .await
                .map_err(|_| invalid("SAM lookup timed out"))??;
                self.names
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .put(destination.to_string(), value.clone());
                value
            }
        };
        command(
            &mut stream,
            &format!(
                "STREAM CONNECT ID={} DESTINATION={destination} SILENT=false\n",
                self.id
            ),
            "STREAM STATUS ",
        )
        .await?;
        Ok(stream)
    }
    async fn serve(
        &self,
        mut local: TcpStream,
        permit: tokio::sync::OwnedSemaphorePermit,
    ) -> std::io::Result<()> {
        // A random RFC1929 password prevents other local processes from using
        // this adapter as an unauthenticated I2P proxy.
        let target = tokio::time::timeout(TIMEOUT, async {
            if local.read_u8().await? != 5 {
                return Err(invalid("SOCKS version"));
            }
            let n = local.read_u8().await? as usize;
            let mut methods = vec![0; n];
            local.read_exact(&mut methods).await?;
            if !methods.contains(&2) {
                local.write_all(&[5, 255]).await?;
                return Err(invalid("SOCKS auth required"));
            }
            local.write_all(&[5, 2]).await?;
            if local.read_u8().await? != 1 {
                return Err(invalid("SOCKS auth version"));
            }
            let n = local.read_u8().await? as usize;
            let mut user = vec![0; n];
            local.read_exact(&mut user).await?;
            let n = local.read_u8().await? as usize;
            let mut password = vec![0; n];
            local.read_exact(&mut password).await?;
            if user != b"hydranos" || password != self.password.as_bytes() {
                local.write_all(&[1, 1]).await?;
                return Err(invalid("SOCKS auth failed"));
            }
            local.write_all(&[1, 0]).await?;
            let mut head = [0; 4];
            local.read_exact(&mut head).await?;
            if head[..3] != [5, 1, 0] {
                return Err(invalid("SOCKS CONNECT required"));
            }
            let target = match head[3] {
                3 => {
                    let n = local.read_u8().await? as usize;
                    let mut name = vec![0; n];
                    local.read_exact(&mut name).await?;
                    let name = String::from_utf8(name).map_err(|_| invalid("SOCKS hostname"))?;
                    if !i2p_name(&name) {
                        return Err(invalid("I2P-only engine refuses clearnet host"));
                    }
                    name
                }
                4 => {
                    let mut addr = [0; 16];
                    local.read_exact(&mut addr).await?;
                    let port = local.read_u16().await?;
                    return self
                        .peers
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&SocketAddr::new(Ipv6Addr::from(addr).into(), port))
                        .cloned()
                        .ok_or_else(|| invalid("unregistered I2P peer handle"));
                }
                _ => return Err(invalid("I2P-only engine refuses IP destination")),
            };
            let _port = local.read_u16().await?; // I2P destinations have no TCP port.
            Ok(target)
        })
        .await
        .map_err(|_| invalid("SOCKS handshake timeout"))??;
        let mut remote =
            match tokio::time::timeout(Duration::from_secs(180), self.connect(&target)).await {
                Ok(Ok(s)) => s,
                _ => {
                    local.write_all(&[5, 4, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
                    return Err(invalid("SAM stream failed"));
                }
            };
        local.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
        // Bound pending handshakes, not established peer streams: keeping a
        // permit for a long-lived peer could starve the tracker's next announce.
        drop(permit);
        tokio::io::copy_bidirectional(&mut local, &mut remote).await?;
        Ok(())
    }
    async fn accept(
        &self,
        listening: &std::sync::atomic::AtomicBool,
    ) -> std::io::Result<(TcpStream, SocketAddr)> {
        let mut s = tokio::time::timeout(TIMEOUT, hello(self.sam))
            .await
            .map_err(|_| invalid("SAM hello timeout"))??;
        tokio::time::timeout(
            TIMEOUT,
            command(
                &mut s,
                &format!("STREAM ACCEPT ID={} SILENT=false\n", self.id),
                "STREAM STATUS ",
            ),
        )
        .await
        .map_err(|_| invalid("SAM accept timeout"))??;
        listening.store(true, std::sync::atomic::Ordering::Relaxed);
        // No idle timeout here: an idle seeder may wait hours for an arrival.
        let reply = line(&mut s).await?;
        let destination = reply.split_ascii_whitespace().next().unwrap_or("");
        let addr = self
            .register(destination)
            .map_err(|_| invalid("invalid incoming I2P destination"))?;
        Ok((s, addr))
    }
    pub fn listen(
        self: &Arc<Self>,
        manager: Arc<crate::torrent::TorrentManager>,
        disk: Arc<crate::disk::DiskManager>,
        peer_id: [u8; 20],
        listening: Arc<std::sync::atomic::AtomicBool>,
    ) {
        let weak = Arc::downgrade(self);
        let cancel = self.cancel.clone();
        tokio::spawn(async move {
            loop {
                let Some(session) = weak.upgrade() else { break };
                let result = tokio::select! { _ = cancel.cancelled() => break, r = session.accept(&listening) => r };
                match result {
                    Ok((stream, addr)) => {
                        listening.store(true, std::sync::atomic::Ordering::Relaxed);
                        let (manager, disk, cancel) =
                            (manager.clone(), disk.clone(), cancel.clone());
                        tokio::spawn(async move {
                            tokio::select! { _ = cancel.cancelled() => {}, _ = crate::peer::handle_incoming(crate::peer::transport::PeerTransport::I2p(stream), addr, manager, disk, peer_id, None, 0) => {} }
                        });
                    }
                    Err(_) => {
                        listening.store(false, std::sync::atomic::Ordering::Relaxed);
                        tokio::select! { _ = cancel.cancelled() => break, _ = tokio::time::sleep(Duration::from_secs(5)) => {} }
                    }
                }
            }
            listening.store(false, std::sync::atomic::Ordering::Relaxed);
        });
    }
}
/// The exact runtime proxy identifies I2P responses, never a tracker suffix:
/// a conventional engine cannot accidentally parse compact IPv4 as I2P hashes.
pub fn for_proxy(proxy: &str) -> Option<Arc<Session>> {
    ROUTES
        .get()?
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(proxy)?
        .upgrade()
}
pub fn announce_url(proxy: &str, url: &str) -> Result<String, String> {
    if url.starts_with("i2p://") {
        return Err("I2P tracker unavailable; no SAM route".into());
    }
    validate_tracker_on(url, proxy)?;
    let Some(session) = for_proxy(proxy) else {
        return Ok(url.to_string());
    };
    if session.stopped() {
        return Err("I2P SAM disconnected; restart the daemon".into());
    }
    let mut url = url::Url::parse(url).map_err(|_| "invalid I2P tracker URL")?;
    if !matches!(url.scheme(), "http" | "https") || !url.host_str().is_some_and(i2p_name) {
        return Err("I2P-only engine refuses non-I2P tracker".into());
    }
    // Preserve binary info_hash and peer_id percent escapes verbatim.
    let query = url
        .query()
        .unwrap_or("")
        .split('&')
        .filter(|part| {
            let name = part.split('=').next().unwrap_or("");
            !matches!(name, "ip" | "ipv4" | "ipv6" | "port")
        })
        .collect::<Vec<_>>()
        .join("&");
    url.set_query(Some(&format!(
        "{query}&port=6881&ip={}.i2p",
        session.destination
    )));
    Ok(url.into())
}
pub(crate) fn peers(data: &[u8], proxy: &str) -> Result<Option<Vec<SocketAddr>>, String> {
    let Some(session) = for_proxy(proxy) else {
        return Ok(None);
    };
    use crate::torrent::metainfo::bencode_decode;
    let value = bencode_decode(data)?;
    let dict = value
        .as_dict()
        .ok_or("I2P tracker response not a dictionary")?;
    let mut out = Vec::new();
    if let Some(value) = dict.get("peers") {
        if let Some(bytes) = value.as_bytes() {
            if bytes.len() % 32 != 0 {
                return Err("malformed compact I2P peers (expected 32-byte hashes)".into());
            }
            for hash in bytes
                .as_chunks::<32>()
                .0
                .iter()
                .take(crate::tracker::http::MAX_PEERS_PER_ANSWER)
            {
                out.push(session.register(&format!("{}.b32.i2p", base32(hash)))?);
            }
        } else if let Some(list) = value.as_list() {
            for peer in list.iter().take(crate::tracker::http::MAX_PEERS_PER_ANSWER) {
                let Some(ip) = peer
                    .as_dict()
                    .and_then(|d| d.get("ip"))
                    .and_then(|v| v.as_string())
                else {
                    continue;
                };
                if let Ok(addr) = session.register(ip) {
                    out.push(addr);
                }
            }
        } else {
            return Err("malformed I2P peers".into());
        }
    }
    Ok(Some(out))
}

/// Find a runtime for a peer route. Authentication and the ephemeral listener
/// distinguish engines even when they use the same SAM bridge.
pub fn for_socks(proxy: &crate::peer::Socks5Config) -> Option<Arc<Session>> {
    ROUTES
        .get()?
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .filter_map(Weak::upgrade)
        .find(|s| s.socks().as_ref() == proxy)
}

#[cfg(test)]
#[path = "i2p_tests.rs"]
mod tests;
