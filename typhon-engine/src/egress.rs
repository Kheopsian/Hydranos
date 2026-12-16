//! The daemon's own way out: every request that belongs to no engine.
//!
//! The engines pin their sockets (`netpin`) and proxy their announces, but the
//! daemon itself also talks to the internet: tracker lists, ipfilter lists,
//! the update check, webhooks, `.torrent` URLs. Each of those built its own
//! reqwest client on the default route, so a node whose engines were carefully
//! kept inside a tunnel still showed the home address to GitHub, to a list
//! host and to every webhook target. This is the one place such a client is
//! built, from `[proxy]` (SOCKS5, `socks5h`: the name is resolved by the
//! proxy) and `[daemon] bind_interface`.
//!
//! `[daemon] kill_switch` turns "the configured way" into "the only way": with
//! neither a proxy nor an interface there is no way at all and every request
//! is refused, and an interface that is not there refuses rather than leaving
//! by the default route. Without it, an interface that is missing still fails
//! the request -- reqwest binds the socket to it -- but no route at all means
//! the default one, as before.
//!
//! The route is process-wide and replaced whenever the configuration is: the
//! clients built from it are cached by generation, so a change takes effect
//! at the next request without a restart.
//!
//! `[daemon] bypass` is the one exception, chosen per request from its URL
//! (`route_for`, `client_to`): a listed LAN destination is reached by the
//! default route, since a socket bound to a tunnel cannot reach the LAN.

use std::sync::{Arc, Mutex, OnceLock, RwLock};

/// Where the daemon's own requests leave by.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Route {
    /// `socks5h://...`, credentials escaped. Empty = no proxy.
    pub proxy: String,
    /// Interface the sockets (to the target, or to the proxy) are bound to.
    pub interface: String,
    /// Nothing leaves outside the route above; no route = nothing leaves.
    pub kill_switch: bool,
    /// The way out the configuration asks for exists but cannot be used (a
    /// tunnel nobody was given, an engine that is blocked): every request is
    /// refused with this reason. Empty = no refusal.
    pub refusal: String,
    /// The default route taken because `[daemon] bypass` lists the target
    /// (`route_for`): redirects are followed only to destinations it lists,
    /// so a LAN host cannot send a request on to the internet outside the
    /// tunnel.
    pub bypassed: bool,
}

/// The refusal when the kill switch is on and nothing says where to go.
pub const NO_ROUTE: &str =
    "kill switch: no proxy ([proxy] socks5_host) and no interface ([daemon] bind_interface) \
     for the daemon's own traffic, so it is not sent at all (never by the default route)";

impl Route {
    /// From the `[proxy]` keys 3.x already had and the `[daemon]` ones.
    pub fn new(
        socks5_host: &str,
        socks5_port: u16,
        user: &str,
        pass: &str,
        interface: &str,
        kill_switch: bool,
    ) -> Route {
        let host = socks5_host.trim();
        let proxy = if host.is_empty() {
            String::new()
        } else {
            let auth = if user.is_empty() {
                String::new()
            } else {
                format!(
                    "{}:{}@",
                    crate::config::userinfo_escape(user),
                    crate::config::userinfo_escape(pass)
                )
            };
            let host = if host.contains(':') && !host.starts_with('[') {
                format!("[{host}]")
            } else {
                host.to_string()
            };
            let port = if socks5_port == 0 { 1080 } else { socks5_port };
            format!("socks5h://{auth}{host}:{port}")
        };
        Route {
            proxy,
            interface: interface.trim().to_string(),
            kill_switch,
            ..Route::default()
        }
    }

    /// The host's default route for a destination `[daemon] bypass` lists.
    pub fn bypassed() -> Route {
        Route {
            bypassed: true,
            ..Route::default()
        }
    }

    /// A route that sends nothing, and says why.
    pub fn refused(reason: impl Into<String>) -> Route {
        Route {
            kill_switch: true,
            refusal: reason.into(),
            ..Route::default()
        }
    }

    /// No proxy, no interface: the default route.
    pub fn is_direct(&self) -> bool {
        self.proxy.is_empty() && self.interface.is_empty()
    }

    /// One line for a log or the Network tab, credentials removed.
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if !self.proxy.is_empty() {
            parts.push(format!(
                "proxy {}",
                crate::tracker::http::redact_proxy(&self.proxy)
            ));
        }
        if !self.interface.is_empty() {
            parts.push(format!("interface {}", self.interface));
        }
        if !self.refusal.is_empty() {
            return format!("nothing ({})", self.refusal);
        }
        if parts.is_empty() {
            parts.push("the default route".into());
        }
        let mut s = parts.join(", via ");
        if self.kill_switch {
            s.push_str(" (kill switch on)");
        }
        s
    }

    /// `describe` without the kill switch's mention.
    pub fn describe_bare(&self) -> String {
        Route {
            kill_switch: false,
            ..self.clone()
        }
        .describe()
    }

    /// Whether a request may leave by this route right now; why not otherwise.
    ///
    /// Checked before every client is handed out, not only when it is built:
    /// a tunnel can go away under a cached client, and the error then names
    /// the reason instead of a bare "connection refused".
    pub fn preflight(&self) -> Result<(), String> {
        if !self.refusal.is_empty() {
            return Err(self.refusal.clone());
        }
        if self.kill_switch && self.is_direct() {
            return Err(NO_ROUTE.into());
        }
        if !self.interface.is_empty() {
            interface_usable(&self.interface)?;
        }
        if !self.proxy.is_empty() {
            reqwest::Proxy::all(&self.proxy).map_err(|e| {
                format!(
                    "proxy {} is not usable: {e}",
                    crate::tracker::http::redact_proxy(&self.proxy)
                )
            })?;
        }
        Ok(())
    }
}

/// What `[daemon] egress` can say: where the daemon's own requests go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Setting {
    /// Follow the network mode (the default).
    Auto,
    /// The host's default route, or `[daemon] bind_interface` when set.
    Direct,
    /// `[proxy]`, its socket bound to `[daemon] bind_interface` when set.
    Proxy,
    /// The same way out as this engine: its tunnel, interface or proxy.
    Engine(String),
}

impl Setting {
    /// Anything unreadable is refused by `resolve` rather than taken for
    /// `auto`: a typo must not quietly pick a way the operator did not write.
    pub fn parse(text: &str) -> Result<Setting, String> {
        let t = text.trim();
        match t.to_ascii_lowercase().as_str() {
            "" | "auto" => Ok(Setting::Auto),
            "direct" => Ok(Setting::Direct),
            "proxy" => Ok(Setting::Proxy),
            _ => match t.split_once(':') {
                Some((k, id)) if k.eq_ignore_ascii_case("engine") && !id.trim().is_empty() => {
                    Ok(Setting::Engine(id.trim().to_string()))
                }
                _ => Err(format!(
                    "[daemon] egress = {t:?} is not auto, direct, proxy or engine:<id>; nothing is sent until it is"
                )),
            },
        }
    }
}

/// One engine's way out, as the daemon may borrow it.
#[derive(Debug, Clone, Default)]
pub struct EngineExit {
    pub id: String,
    /// Its tunnel, interface and/or proxy. `None`: it has none of its own.
    pub route: Option<Route>,
    /// The route is a managed WireGuard tunnel.
    pub tunnelled: bool,
    /// Blocked by the kill switch, and why. Its way out is no way out.
    pub blocked: Option<String>,
}

/// The daemon's way out, and what it is in words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub route: Route,
    /// "direct", "proxy", "engine_tunnel", "engine_interface", "engine_proxy",
    /// "engine_direct", "gluetun" or "refused": the page builds its sentence
    /// from this, in its own language.
    pub kind: &'static str,
    /// The engine whose way out is borrowed, if any.
    pub engine: String,
    /// One line for a log, credentials removed.
    pub via: String,
}

/// Where the daemon's own requests go, from the mode, `[daemon] egress` and
/// the engines' own ways out.
///
/// `proxy` is `[proxy]` with `[daemon] bind_interface`, as `Route::new` builds
/// it. Armed (the kill switch in force), a way out that resolves to nothing
/// usable REFUSES: never the default route in its place. The two explicit
/// directs -- `egress = "direct"`, an engine marked direct -- are a choice and
/// are not refused; nor is gluetun, whose network namespace is the tunnel.
pub fn resolve(
    mode: &str,
    armed: bool,
    setting: &str,
    proxy: &Route,
    engines: &[EngineExit],
) -> Resolved {
    let done = |route: Route, kind: &'static str, engine: &str, via: String| Resolved {
        route,
        kind,
        engine: engine.to_string(),
        via,
    };
    let refuse = |why: String| Resolved {
        route: Route::refused(why.clone()),
        kind: "refused",
        engine: String::new(),
        via: format!("nothing: {why}"),
    };
    let direct = |kind: &'static str, via: &str| {
        let r = Route {
            interface: proxy.interface.clone(),
            ..Route::default()
        };
        let via = if r.interface.is_empty() {
            via.to_string()
        } else {
            format!("{via}, bound to {}", r.interface)
        };
        done(r, kind, "", via)
    };
    let borrow = |e: &EngineExit| -> Resolved {
        if let Some(why) = &e.blocked {
            return refuse(format!(
                "engine {} is blocked by the kill switch ({why})",
                e.id
            ));
        }
        match &e.route {
            Some(r) => {
                let r = Route {
                    kill_switch: armed,
                    ..r.clone()
                };
                let (kind, via) = if e.tunnelled {
                    (
                        "engine_tunnel",
                        format!("the WireGuard tunnel of engine {} ({})", e.id, r.interface),
                    )
                } else if !r.proxy.is_empty() {
                    (
                        "engine_proxy",
                        format!("the proxy of engine {} ({})", e.id, r.describe_bare()),
                    )
                } else {
                    (
                        "engine_interface",
                        format!("the interface of engine {} ({})", e.id, r.interface),
                    )
                };
                done(r, kind, &e.id, via)
            }
            // An engine marked direct: borrowing its way out is choosing it.
            None => done(
                Route::default(),
                "engine_direct",
                &e.id,
                format!("direct, like engine {}", e.id),
            ),
        }
    };
    let setting = match Setting::parse(setting) {
        Ok(s) => s,
        Err(e) => return refuse(e),
    };
    match setting {
        Setting::Direct => direct("direct", "direct (the host's default route)"),
        Setting::Proxy => {
            if proxy.proxy.is_empty() {
                return refuse(
                    "[daemon] egress = \"proxy\" but [proxy] socks5_host is empty".into(),
                );
            }
            let r = Route {
                kill_switch: armed,
                ..proxy.clone()
            };
            let via = format!("the [proxy] SOCKS5 proxy ({})", r.describe_bare());
            done(r, "proxy", "", via)
        }
        Setting::Engine(id) => match engines.iter().find(|e| e.id == id) {
            Some(e) => borrow(e),
            None => refuse(format!(
                "[daemon] egress names engine {id:?}, which this node does not run"
            )),
        },
        Setting::Auto => {
            // The race engine first: it is the one the operator watches.
            let pick = |want: &dyn Fn(&EngineExit) -> bool| {
                engines
                    .iter()
                    .find(|e| e.id == "race" && want(e))
                    .or_else(|| engines.iter().find(|e| want(e)))
            };
            match mode {
                "socks5" | "proxy_v2" => {
                    let has_proxy = |e: &EngineExit| {
                        e.blocked.is_none() && e.route.as_ref().is_some_and(|r| !r.proxy.is_empty())
                    };
                    match pick(&has_proxy) {
                        Some(e) => borrow(e),
                        None if armed => refuse(format!(
                            "{mode} mode, and no engine has a SOCKS5 proxy to lend"
                        )),
                        None => direct("direct", "direct (no engine has a proxy to lend)"),
                    }
                }
                "wireguard" => {
                    let tunnelled = |e: &EngineExit| e.blocked.is_none() && e.tunnelled;
                    match pick(&tunnelled) {
                        Some(e) => borrow(e),
                        None if armed => {
                            refuse("WireGuard mode, and no engine has a tunnel to lend".into())
                        }
                        None => direct("direct", "direct (no engine has a tunnel to lend)"),
                    }
                }
                "gluetun" => direct("gluetun", "direct, inside gluetun's network"),
                _ if armed && proxy.interface.is_empty() => refuse(NO_ROUTE_DIRECT.into()),
                _ => {
                    let mut d = direct("direct", "direct (the host's default route)");
                    d.route.kill_switch = armed;
                    d
                }
            }
        }
    }
}

/// The refusal for `kill_switch = true` in direct mode with nothing set.
pub const NO_ROUTE_DIRECT: &str = "kill switch on in direct mode: set [daemon] egress (\"proxy\" with a [proxy] \
     section, or \"engine:<id>\"), or [daemon] bind_interface; nothing is sent by the default route";

/// A managed WireGuard tunnel's device: `wg-<engine>`, at most 15 bytes.
///
/// Here rather than in the daemon so `hydranos-update` names the same device
/// when it borrows an engine's tunnel. A long or exotic engine id is cut and
/// given a short hash of the whole id, so two ids sharing their first
/// characters still get two devices. Anything outside `[A-Za-z0-9_-]` becomes
/// `_`: a `/` or a space is not a valid interface name, and `ip` would refuse
/// it after the engine was told to bind there.
pub fn tunnel_device(engine_id: &str) -> String {
    const PREFIX: &str = "wg-";
    const IFNAMSIZ_MAX: usize = 15;
    let clean: String = engine_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let room = IFNAMSIZ_MAX - PREFIX.len();
    if clean.len() <= room && clean == engine_id {
        return format!("{PREFIX}{clean}");
    }
    // FNV-1a: stable across builds and platforms, which a std hasher is not.
    let mut h: u32 = 0x811c_9dc5;
    for b in engine_id.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    let tag = format!("{:04x}", h & 0xffff);
    let keep = room.min(clean.len()).min(room - tag.len() - 1);
    format!("{PREFIX}{}-{tag}", &clean[..keep])
}

/// The interface exists here, and requests can be bound to it.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn interface_usable(dev: &str) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    if !std::path::Path::new("/sys/class/net").join(dev).exists() {
        return Err(format!(
            "interface {dev} is not there; the daemon's traffic is not sent by another one"
        ));
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn interface_usable(dev: &str) -> Result<(), String> {
    Err(format!(
        "[daemon] bind_interface {dev:?} cannot be applied on this platform; set a proxy instead \
         (the request is refused rather than sent by the default route)"
    ))
}

/// The live route and its generation.
fn current() -> &'static RwLock<(u64, Arc<Route>)> {
    static R: OnceLock<RwLock<(u64, Arc<Route>)>> = OnceLock::new();
    R.get_or_init(|| RwLock::new((0, Arc::new(Route::default()))))
}

/// Install a route. True when it differs from the one in force.
pub fn set(route: Route) -> bool {
    let mut cur = current().write().unwrap_or_else(|p| p.into_inner());
    if *cur.1 == route {
        return false;
    }
    let generation = cur.0 + 1;
    *cur = (generation, Arc::new(route));
    true
}

/// The route in force.
pub fn route() -> Arc<Route> {
    current()
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .1
        .clone()
}

/// `[daemon] bypass`: the destinations the daemon's own requests reach by the
/// host's default route instead of the tunnel or the proxy.
///
/// The way to fetch a feed on the LAN while the rest stays in the VPN: a
/// request bound to a tunnel device cannot reach the LAN at all, and a route
/// to the default gateway added on the host does not help a socket bound to
/// another device. So the choice is made here, per request, from the URL.
///
/// Matched on the URL's host as written, never on what a name resolves to:
/// an address or a network matches an address in the URL, a name matches the
/// same name. A name that is not listed is therefore never looked up outside
/// the tunnel, so the list leaks no DNS query for the public hosts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Bypass {
    nets: Vec<(std::net::IpAddr, u8)>,
    names: Vec<String>,
}

impl Bypass {
    /// The list as written; the entries that are neither a network, an
    /// address nor a host name are returned apart, with why.
    pub fn parse(list: &[String]) -> (Bypass, Vec<String>) {
        let mut b = Bypass::default();
        let mut bad = Vec::new();
        for raw in list {
            let e = raw.trim();
            if e.is_empty() {
                continue;
            }
            match parse_entry(e) {
                Ok(Entry::Net(ip, len)) => b.nets.push((ip, len)),
                Ok(Entry::Name(n)) => b.names.push(n),
                Err(why) => bad.push(format!("{e:?}: {why}")),
            }
        }
        (b, bad)
    }

    pub fn is_empty(&self) -> bool {
        self.nets.is_empty() && self.names.is_empty()
    }

    /// Whether the host of `url` is listed.
    pub fn covers_url(&self, url: &str) -> bool {
        if self.is_empty() {
            return false;
        }
        match reqwest::Url::parse(url) {
            Ok(u) => self.covers(&u),
            Err(_) => false,
        }
    }

    fn covers(&self, u: &reqwest::Url) -> bool {
        match u.host() {
            Some(url::Host::Ipv4(ip)) => self.covers_ip(ip.into()),
            Some(url::Host::Ipv6(ip)) => self.covers_ip(ip.into()),
            Some(url::Host::Domain(d)) => {
                let d = d.trim_end_matches('.').to_ascii_lowercase();
                self.names.contains(&d)
            }
            None => false,
        }
    }

    fn covers_ip(&self, ip: std::net::IpAddr) -> bool {
        // An IPv4 address written as IPv6 (::ffff:a.b.c.d) is the same host.
        let ip = match ip {
            std::net::IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, std::net::IpAddr::V4),
            v4 => v4,
        };
        self.nets.iter().any(|(net, len)| in_net(ip, *net, *len))
    }
}

enum Entry {
    Net(std::net::IpAddr, u8),
    Name(String),
}

fn parse_entry(e: &str) -> Result<Entry, String> {
    if let Some((addr, len)) = e.split_once('/') {
        let ip: std::net::IpAddr = addr
            .trim()
            .parse()
            .map_err(|_| "not a network (address/length)".to_string())?;
        let max = if ip.is_ipv4() { 32 } else { 128 };
        let len: u8 = len
            .trim()
            .parse()
            .ok()
            .filter(|l| *l <= max)
            .ok_or_else(|| format!("the prefix length is 0 to {max}"))?;
        if len == 0 {
            // 0.0.0.0/0 is everything: that is egress = "direct", said plainly.
            return Err(
                "a /0 sends everything outside the tunnel; set the daemon's requests to Direct instead"
                    .into(),
            );
        }
        return Ok(Entry::Net(ip, len));
    }
    let bare = e.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<std::net::IpAddr>() {
        let len = if ip.is_ipv4() { 32 } else { 128 };
        return Ok(Entry::Net(ip, len));
    }
    let name = e.trim_end_matches('.').to_ascii_lowercase();
    let label_ok = |l: &str| {
        !l.is_empty()
            && l.len() <= 63
            && l.bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
            && !l.starts_with('-')
    };
    if name.len() <= 253 && name.split('.').all(label_ok) {
        Ok(Entry::Name(name))
    } else {
        Err("not a network, an address or a host name".into())
    }
}

/// `ip` is inside `net`/`len` (same family only).
fn in_net(ip: std::net::IpAddr, net: std::net::IpAddr, len: u8) -> bool {
    match (ip, net) {
        (std::net::IpAddr::V4(a), std::net::IpAddr::V4(n)) => {
            let mask = u32::MAX.checked_shl(32 - len as u32).unwrap_or(0);
            u32::from(a) & mask == u32::from(n) & mask
        }
        (std::net::IpAddr::V6(a), std::net::IpAddr::V6(n)) => {
            let mask = u128::MAX.checked_shl(128 - len as u32).unwrap_or(0);
            u128::from(a) & mask == u128::from(n) & mask
        }
        _ => false,
    }
}

fn bypass_current() -> &'static RwLock<Arc<Bypass>> {
    static B: OnceLock<RwLock<Arc<Bypass>>> = OnceLock::new();
    B.get_or_init(|| RwLock::new(Arc::new(Bypass::default())))
}

/// Install the bypass list. True when it differs from the one in force.
pub fn set_bypass(b: Bypass) -> bool {
    let mut cur = bypass_current().write().unwrap_or_else(|p| p.into_inner());
    if **cur == b {
        return false;
    }
    *cur = Arc::new(b);
    true
}

/// The bypass list in force.
pub fn bypass() -> Arc<Bypass> {
    bypass_current()
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

/// The route a request to `url` takes: the host's default route when
/// `[daemon] bypass` lists its host, `route` otherwise.
pub fn route_for(route: &Route, url: &str) -> Route {
    route_for_with(&bypass(), route, url)
}

fn route_for_with(b: &Bypass, route: &Route, url: &str) -> Route {
    if b.covers_url(url) {
        Route::bypassed()
    } else {
        route.clone()
    }
}

/// The redirect policy of a bypassed request: only to listed destinations,
/// over http(s), ten hops at most. A LAN host answering with a redirect to
/// the internet would otherwise carry the request out by the default route.
fn bypass_redirects(b: Arc<Bypass>) -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error("too many redirects");
        }
        let to = attempt.url();
        if !matches!(to.scheme(), "http" | "https") {
            return attempt.error("redirect to a scheme other than http(s)");
        }
        if !b.covers(to) {
            return attempt.error(
                "redirect away from a [daemon] bypass destination: it would leave outside the tunnel",
            );
        }
        attempt.follow()
    })
}

/// The same settings on reqwest's async and blocking builders, which share
/// method names but no trait.
macro_rules! apply_route {
    ($builder:expr, $route:expr) => {{
        let route: &Route = $route;
        // No Referer: a `.torrent` link is often `/dl/ID/PASSKEY`, and a
        // redirect to a CDN or a mirror would carry it there in the header.
        let mut b = $builder
            .user_agent(crate::config::user_agent())
            .referer(false);
        if !route.proxy.is_empty() {
            // `no_proxy` first: an HTTP_PROXY in the environment is a second
            // way out the operator did not write here.
            let p = reqwest::Proxy::all(&route.proxy).map_err(|e| {
                format!(
                    "proxy {} is not usable: {e}",
                    crate::tracker::http::redact_proxy(&route.proxy)
                )
            })?;
            b = b.no_proxy().proxy(p);
        } else if route.kill_switch {
            b = b.no_proxy();
        }
        if !route.interface.is_empty() {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            {
                b = b.interface(&route.interface);
            }
            // With a proxy the name is the proxy's to resolve. Without one,
            // a managed tunnel's names go to the tunnel's DNS server.
            if route.proxy.is_empty() {
                b = b.dns_resolver(crate::tunneldns::Resolver::new(&route.interface));
            }
        }
        // Last, so it replaces the caller's own policy: outside the tunnel,
        // only the listed destinations are followed.
        if route.bypassed {
            b = b.redirect(bypass_redirects(bypass()));
        }
        b
    }};
}

/// An async client for `route`, checked first. Callers set their own timeout
/// per request: a webhook and an ipfilter download do not wait alike.
pub fn client_for(route: &Route) -> Result<reqwest::Client, String> {
    route.preflight()?;
    let b = apply_route!(reqwest::Client::builder(), route);
    b.build().map_err(|e| format!("http client: {e}"))
}

/// The resolver of a client built by [`client_resolving`]: the route's own
/// way to resolve (a tunnel's DNS server when the client is pinned to one),
/// names fixed by the caller first (a test pins a name to a local server), and
/// the guard of where the fetch began.
// A one-off shape; naming it would add an alias that nothing else uses.
#[allow(clippy::type_complexity)]
struct FetchResolver {
    tunnel: Option<Arc<dyn reqwest::dns::Resolve>>,
    fixed: std::collections::HashMap<String, Vec<std::net::IpAddr>>,
    /// `None` behind a proxy: the proxy resolves the target, not us.
    guard: Option<(
        Arc<crate::webseed::StartGuard>,
        fn(std::net::IpAddr) -> bool,
    )>,
}

impl reqwest::dns::Resolve for FetchResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_ascii_lowercase();
        let fixed = self.fixed.get(&host).cloned();
        let tunnel = self.tunnel.clone();
        let guard = self.guard.clone();
        Box::pin(async move {
            let mut addrs: Vec<std::net::SocketAddr> = if let Some(ips) = fixed {
                ips.into_iter()
                    .map(|ip| std::net::SocketAddr::new(ip, 0))
                    .collect()
            } else if let Some(t) = tunnel {
                t.resolve(name).await?.collect()
            } else {
                tokio::net::lookup_host((host.as_str(), 0)).await?.collect()
            };
            if let Some((start, is_internal)) = guard {
                // The first name resolved is the host the fetch began on:
                // internal when every address it has is one of the LAN's.
                if start.is_undecided() {
                    let of_the_lan = |a: &std::net::SocketAddr| {
                        is_internal(a.ip()) && !crate::webseed::is_refused_only(a.ip())
                    };
                    start.decide(!addrs.is_empty() && addrs.iter().all(of_the_lan));
                }
                if !start.began_internal() {
                    // A fetch that began on a public host: only public
                    // addresses are kept, for it and for every redirect.
                    addrs.retain(|a| !is_internal(a.ip()));
                    if addrs.is_empty() {
                        let e: Box<dyn std::error::Error + Send + Sync> =
                            "the name resolves to an internal address".into();
                        return Err(e);
                    }
                }
            }
            let it: reqwest::dns::Addrs = Box::new(addrs.into_iter());
            Ok(it)
        })
    }
}

/// A resolver that keeps public addresses only, whatever the name and
/// wherever the fetch began: the guard of a fetch that began on a public host,
/// for a client that must never reach an internal address (the webseed
/// client). `device` pins the lookup to a managed tunnel's DNS server when not
/// empty; `fixed` names resolve to the given addresses without asking DNS.
pub(crate) fn public_only_resolver(
    device: &str,
    fixed: &[(&str, std::net::IpAddr)],
) -> Arc<impl reqwest::dns::Resolve + 'static> {
    let device = device.trim();
    let tunnel: Option<Arc<dyn reqwest::dns::Resolve>> = (!device.is_empty())
        .then(|| crate::tunneldns::Resolver::new(device) as Arc<dyn reqwest::dns::Resolve>);
    let mut map: std::collections::HashMap<String, Vec<std::net::IpAddr>> =
        std::collections::HashMap::new();
    for (name, ip) in fixed {
        map.entry(name.to_ascii_lowercase()).or_default().push(*ip);
    }
    Arc::new(FetchResolver {
        tunnel,
        fixed: map,
        guard: Some((
            Arc::new(crate::webseed::StartGuard::public()),
            crate::webseed::is_internal_ip,
        )),
    })
}

/// A one-shot client for a fetch the operator pointed at one URL: the route's
/// settings, its own resolver, and the redirect policy of `guard`.
///
/// `fixed` names are resolved to the given addresses without asking DNS (the
/// seam a test uses to give a name a local address). The fetch is judged by
/// where it began (`guard`, see `webseed::StartGuard`): one that began on an
/// internal host may go anywhere; one that began on a public host is refused
/// any address `is_internal` holds for, on the first request and on every
/// redirect, whatever the name. Behind a proxy (which resolves the name, not
/// us) only an address written in a redirect can be judged.
pub fn client_resolving(
    route: &Route,
    fixed: &[(&str, std::net::IpAddr)],
    guard: Arc<crate::webseed::StartGuard>,
    is_internal: fn(std::net::IpAddr) -> bool,
) -> Result<reqwest::Client, String> {
    route.preflight()?;
    let tunnel: Option<Arc<dyn reqwest::dns::Resolve>> = (route.proxy.is_empty()
        && !route.interface.is_empty())
    .then(|| crate::tunneldns::Resolver::new(&route.interface) as Arc<dyn reqwest::dns::Resolve>);
    let mut map: std::collections::HashMap<String, Vec<std::net::IpAddr>> =
        std::collections::HashMap::new();
    for (name, ip) in fixed {
        map.entry(name.to_ascii_lowercase()).or_default().push(*ip);
    }
    let redirect = crate::webseed::redirect_policy_from_start(guard.clone());
    let guard = route.proxy.is_empty().then_some((guard, is_internal));
    let resolver = Arc::new(FetchResolver {
        tunnel,
        fixed: map,
        guard,
    });
    let b =
        apply_route!(reqwest::Client::builder().redirect(redirect), route).dns_resolver(resolver);
    b.build().map_err(|e| format!("http client: {e}"))
}

/// Where a fetch of `url` began when it is judged by `origin`, the URL that
/// vouches for it (an article's feed: the article's own URL is the feed's to
/// choose and says nothing of where the fetch is allowed to go). The origin's
/// host is resolved here the way [`client_resolving`] would, so a name counts
/// as internal only when every address it has is one; a host that cannot be
/// resolved stays undecided, which counts as public. Behind a proxy the proxy
/// resolves names, not us: only a host written as an address is judged.
pub async fn start_guard_from(
    route: &Route,
    origin: &str,
    fixed: &[(&str, std::net::IpAddr)],
    is_internal: fn(std::net::IpAddr) -> bool,
) -> crate::webseed::StartGuard {
    let guard = crate::webseed::StartGuard::for_url(origin);
    if !guard.is_undecided() || !route.proxy.is_empty() {
        return guard;
    }
    let host = match reqwest::Url::parse(origin)
        .ok()
        .and_then(|u| u.host().map(|h| h.to_owned()))
    {
        Some(url::Host::Domain(d)) => d.to_ascii_lowercase(),
        _ => return guard,
    };
    let addrs: Vec<std::net::IpAddr> = {
        let pinned: Vec<std::net::IpAddr> = fixed
            .iter()
            .filter(|(n, _)| n.eq_ignore_ascii_case(&host))
            .map(|(_, ip)| *ip)
            .collect();
        if !pinned.is_empty() {
            pinned
        } else if !route.interface.is_empty() {
            crate::tunneldns::resolve(&route.interface, &host)
                .await
                .unwrap_or_default()
        } else {
            tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map(|it| it.map(|a| a.ip()).collect())
                .unwrap_or_default()
        }
    };
    guard.decide(
        !addrs.is_empty()
            && addrs
                .iter()
                .all(|ip| is_internal(*ip) && !crate::webseed::is_refused_only(*ip)),
    );
    guard
}

/// The blocking twin of [`client_resolving`], for the callers that run on a
/// plain thread (same rules, same route).
pub fn blocking_client_resolving(
    route: &Route,
    fixed: &[(&str, std::net::IpAddr)],
    guard: Arc<crate::webseed::StartGuard>,
    is_internal: fn(std::net::IpAddr) -> bool,
) -> Result<reqwest::blocking::Client, String> {
    route.preflight()?;
    let tunnel: Option<Arc<dyn reqwest::dns::Resolve>> = (route.proxy.is_empty()
        && !route.interface.is_empty())
    .then(|| crate::tunneldns::Resolver::new(&route.interface) as Arc<dyn reqwest::dns::Resolve>);
    let mut map: std::collections::HashMap<String, Vec<std::net::IpAddr>> =
        std::collections::HashMap::new();
    for (name, ip) in fixed {
        map.entry(name.to_ascii_lowercase()).or_default().push(*ip);
    }
    let redirect = crate::webseed::redirect_policy_from_start(guard.clone());
    let guard = route.proxy.is_empty().then_some((guard, is_internal));
    let resolver = Arc::new(FetchResolver {
        tunnel,
        fixed: map,
        guard,
    });
    let b = apply_route!(
        reqwest::blocking::Client::builder().redirect(redirect),
        route
    )
    .dns_resolver(resolver);
    b.build().map_err(|e| format!("http client: {e}"))
}

/// The blocking twin, for the callers that run on a plain thread.
pub fn blocking_client_for(route: &Route) -> Result<reqwest::blocking::Client, String> {
    route.preflight()?;
    let b = apply_route!(reqwest::blocking::Client::builder(), route);
    b.build().map_err(|e| format!("http client: {e}"))
}

/// The daemon's async client on the route in force, following no redirect:
/// for an address somebody else named, which must not lead it further.
pub fn client_without_redirects() -> Result<reqwest::Client, String> {
    let route = current()
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .1
        .clone();
    route.preflight()?;
    let b = apply_route!(reqwest::Client::builder(), &route);
    b.redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("http client: {e}"))
}

/// The daemon's async client, on the route in force.
pub fn client() -> Result<reqwest::Client, String> {
    static CACHE: Mutex<Option<(u64, reqwest::Client)>> = Mutex::new(None);
    let (generation, route) = current().read().unwrap_or_else(|p| p.into_inner()).clone();
    route.preflight()?;
    let mut slot = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((g, c)) = slot.as_ref() {
        if *g == generation {
            return Ok(c.clone());
        }
    }
    let c = client_for(&route)?;
    *slot = Some((generation, c.clone()));
    Ok(c)
}

/// The daemon's async client for a request to `url`: [`client`], or one on
/// the host's default route when `[daemon] bypass` lists the URL's host.
pub fn client_to(url: &str) -> Result<reqwest::Client, String> {
    if bypass().covers_url(url) {
        return client_for(&Route::bypassed());
    }
    client()
}

/// The blocking twin of [`client_to`]. ⚠ Only from a blocking thread, as
/// [`blocking_client`].
pub fn blocking_client_to(url: &str) -> Result<reqwest::blocking::Client, String> {
    if bypass().covers_url(url) {
        return blocking_client_for(&Route::bypassed());
    }
    blocking_client()
}

/// The daemon's blocking client, on the route in force.
///
/// ⚠ Only from a blocking thread: a superseded client is dropped by the
/// caller that replaces it, and reqwest panics when a blocking client is
/// dropped inside the async runtime.
pub fn blocking_client() -> Result<reqwest::blocking::Client, String> {
    static CACHE: Mutex<Option<(u64, reqwest::blocking::Client)>> = Mutex::new(None);
    let (generation, route) = current().read().unwrap_or_else(|p| p.into_inner()).clone();
    route.preflight()?;
    let mut slot = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((g, c)) = slot.as_ref() {
        if *g == generation {
            return Ok(c.clone());
        }
    }
    let c = blocking_client_for(&route)?;
    *slot = Some((generation, c.clone()));
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A name that resolves into the wider refused ranges does not make the
    /// fetch one that began on the LAN: it is refused.
    #[tokio::test]
    async fn a_name_on_the_wider_list_is_refused_not_trusted() {
        use reqwest::dns::Resolve;
        for ip in ["0.1.2.3", "64:ff9b::a00:1", "fec0::1"] {
            let guard = Arc::new(crate::webseed::StartGuard::for_url("http://x.test/"));
            let r = FetchResolver {
                tunnel: None,
                fixed: [("x.test".to_string(), vec![ip.parse().unwrap()])].into(),
                guard: Some((guard.clone(), crate::webseed::is_internal_ip)),
            };
            let out = r.resolve("x.test".parse().expect("name")).await;
            assert!(out.is_err(), "{ip}");
            assert!(!guard.began_internal(), "{ip}");
        }
    }

    /// The webseed resolver keeps public addresses and drops internal ones.
    #[tokio::test]
    async fn the_public_only_resolver_drops_internal_addresses() {
        use reqwest::dns::Resolve;
        let ask = |r: Arc<dyn Resolve>, name: &str| {
            let n: reqwest::dns::Name = name.parse().expect("name");
            async move {
                r.resolve(n)
                    .await
                    .map(|a| a.map(|s| s.ip()).collect::<Vec<_>>())
            }
        };
        let r = public_only_resolver(
            "",
            &[
                ("pub.test", "93.184.216.34".parse().unwrap()),
                ("lan.test", "192.168.99.5".parse().unwrap()),
                ("lo.test", "127.0.0.1".parse().unwrap()),
                ("mixed.test", "93.184.216.34".parse().unwrap()),
                ("mixed.test", "10.0.0.7".parse().unwrap()),
            ],
        );
        assert_eq!(
            ask(r.clone(), "pub.test").await.expect("public"),
            vec!["93.184.216.34".parse::<std::net::IpAddr>().unwrap()]
        );
        assert!(ask(r.clone(), "lan.test").await.is_err());
        assert!(ask(r.clone(), "lo.test").await.is_err());
        assert_eq!(
            ask(r, "mixed.test").await.expect("mixed"),
            vec!["93.184.216.34".parse::<std::net::IpAddr>().unwrap()]
        );
    }

    /// A SOCKS5 server that records the host it is asked for and answers
    /// every request with `200 ok` itself.
    async fn fake_socks5() -> (u16, Arc<Mutex<Vec<String>>>) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let log = log.clone();
                tokio::spawn(async move {
                    let mut b = [0u8; 2];
                    s.read_exact(&mut b).await?;
                    let mut m = vec![0u8; b[1] as usize];
                    s.read_exact(&mut m).await?;
                    s.write_all(&[5, 0]).await?;
                    let mut h = [0u8; 4];
                    s.read_exact(&mut h).await?;
                    let host = match h[3] {
                        3 => {
                            let mut n = [0u8; 1];
                            s.read_exact(&mut n).await?;
                            let mut name = vec![0u8; n[0] as usize];
                            s.read_exact(&mut name).await?;
                            String::from_utf8_lossy(&name).into_owned()
                        }
                        1 => {
                            let mut a = [0u8; 4];
                            s.read_exact(&mut a).await?;
                            std::net::Ipv4Addr::from(a).to_string()
                        }
                        _ => return Ok::<(), std::io::Error>(()),
                    };
                    let mut p = [0u8; 2];
                    s.read_exact(&mut p).await?;
                    log.lock().unwrap().push(host);
                    s.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
                    let mut req = [0u8; 1024];
                    let _ = s.read(&mut req).await?;
                    s.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await?;
                    Ok(())
                });
            }
        });
        (port, seen)
    }

    #[tokio::test]
    async fn the_proxy_is_handed_the_name_not_an_address() {
        let (port, seen) = fake_socks5().await;
        let route = Route::new("127.0.0.1", port, "", "", "", true);
        let body = client_for(&route)
            .unwrap()
            .get("http://lists.hydranos.invalid/trackers.txt")
            .send()
            .await
            .expect("through the proxy")
            .text()
            .await
            .unwrap();
        assert_eq!(body, "ok");
        // socks5h: the name went to the proxy, so no DNS query left from here
        // (`.invalid` would not have resolved anyway).
        assert_eq!(
            *seen.lock().unwrap(),
            vec!["lists.hydranos.invalid".to_string()]
        );
    }

    /// The test the kill switch exists for: the proxy is not there, and the
    /// target, which IS reachable directly, must not be contacted.
    #[tokio::test]
    async fn an_unreachable_proxy_refuses_and_never_goes_direct() {
        let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_port = target.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = target.accept().await {
                h.fetch_add(1, Ordering::SeqCst);
                let _ = s
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                    .await;
            }
        });
        // A port nobody listens on.
        let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_port = dead.local_addr().unwrap().port();
        drop(dead);
        let route = Route::new("127.0.0.1", dead_port, "u", "p@ss", "", true);
        let r = client_for(&route)
            .unwrap()
            .get(format!("http://127.0.0.1:{target_port}/"))
            .send()
            .await;
        assert!(r.is_err(), "a dead proxy is a failed request");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "no direct connection to the target"
        );
    }

    #[test]
    fn the_kill_switch_with_no_route_refuses_every_request() {
        let r = Route::new("", 0, "", "", "", true);
        assert_eq!(client_for(&r).err().as_deref(), Some(NO_ROUTE));
        assert_eq!(blocking_client_for(&r).err().as_deref(), Some(NO_ROUTE));
        // Without it, no route is the default route.
        assert!(client_for(&Route::new("", 0, "", "", "", false)).is_ok());
    }

    #[test]
    fn a_missing_interface_refuses_with_its_name() {
        let r = Route::new("", 0, "", "", "hydranos-nope0", false);
        let e = client_for(&r).expect_err("refused");
        assert!(e.contains("hydranos-nope0"), "{e}");
    }

    #[test]
    fn the_route_url_escapes_credentials_and_brackets_v6() {
        let r = Route::new("::1", 0, "us er", "p@ss:w", "", false);
        assert_eq!(r.proxy, "socks5h://us%20er:p%40ss%3Aw@[::1]:1080");
        assert!(!r.describe().contains("p%40ss"), "{}", r.describe());
    }

    /// A way out that resolved to nothing usable refuses every request with
    /// its reason, kill switch or not, and a typo in `[daemon] egress` is no
    /// `auto`.
    #[test]
    fn a_refused_route_refuses_with_its_reason() {
        let r = Route::refused("engine vpn1 is blocked");
        assert_eq!(
            client_for(&r).err().as_deref(),
            Some("engine vpn1 is blocked")
        );
        assert_eq!(
            blocking_client_for(&r).err().as_deref(),
            Some("engine vpn1 is blocked")
        );
        assert!(r.describe().starts_with("nothing"));
        assert_eq!(
            Setting::parse(" Engine:race "),
            Ok(Setting::Engine("race".into()))
        );
        assert_eq!(Setting::parse(""), Ok(Setting::Auto));
        assert!(Setting::parse("engine:").is_err() && Setting::parse("wireguard").is_err());
        // Resolved with nothing to lend while armed: refused, not direct.
        let none = resolve("wireguard", true, "auto", &Route::default(), &[]);
        assert_eq!(none.kind, "refused");
        assert!(client_for(&none.route).is_err());
        let off = resolve("wireguard", false, "auto", &Route::default(), &[]);
        assert!(off.route.is_direct() && client_for(&off.route).is_ok());
    }

    #[test]
    fn the_tunnel_device_fits_ifnamsiz() {
        assert_eq!(tunnel_device("race"), "wg-race");
        let long = tunnel_device("a-very-long-engine-name");
        assert!(long.len() <= 15 && long.starts_with("wg-"), "{long}");
        assert_ne!(
            tunnel_device("a-very-long-engine-one"),
            tunnel_device("a-very-long-engine-two")
        );
        assert_eq!(tunnel_device("a b"), tunnel_device("a b"), "stable");
    }

    fn list(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_bypass_list_reads_networks_addresses_and_names() {
        let (b, bad) = Bypass::parse(&list(&[
            "192.168.1.0/24",
            " 10.0.0.5 ",
            "fd00::/8",
            "[fe80::1]",
            "Prowlarr",
            "nas.lan.",
            "",
        ]));
        assert!(bad.is_empty(), "{bad:?}");
        assert!(b.covers_url("http://192.168.1.20:9696/api"));
        assert!(!b.covers_url("http://192.168.2.20/"), "outside the /24");
        assert!(b.covers_url("https://10.0.0.5/feed"));
        assert!(
            !b.covers_url("https://10.0.0.6/feed"),
            "an address is a /32"
        );
        assert!(b.covers_url("http://[fd12::3]/rss"));
        assert!(b.covers_url("http://[fe80::1]:80/"));
        assert!(
            b.covers_url("http://prowlarr:9696/1/api?t=search"),
            "names ignore case"
        );
        assert!(b.covers_url("http://NAS.lan/x"));
        assert!(
            !b.covers_url("http://nas.lan.evil.com/x"),
            "the whole name, not a prefix"
        );
        assert!(!b.covers_url("http://tracker.example/rss"));
        assert!(
            b.covers_url("http://[::ffff:192.168.1.9]/"),
            "an IPv4 address written as IPv6 is the same host"
        );
    }

    #[test]
    fn a_name_matches_by_name_never_by_what_it_resolves_to() {
        // Only the URL is read: nothing is looked up to decide, so a public
        // name is never resolved outside the tunnel to find out.
        let (b, _) = Bypass::parse(&list(&["127.0.0.0/8"]));
        assert!(!b.covers_url("http://localhost/"));
        assert!(b.covers_url("http://127.0.0.1/"));
    }

    #[test]
    fn the_bypass_list_refuses_what_it_cannot_read() {
        for e in [
            "0.0.0.0/0",
            "::/0",
            "10.0.0.0/33",
            "10.0.0.0/x",
            "300.1.1.1/8",
            "a b",
            "-x",
            "http://x/",
        ] {
            let (b, bad) = Bypass::parse(&list(&[e]));
            assert_eq!(bad.len(), 1, "{e:?} must be refused");
            assert!(b.is_empty(), "{e:?}");
        }
    }

    #[test]
    fn a_listed_host_takes_the_default_route_and_nothing_else_does() {
        let (b, _) = Bypass::parse(&list(&["192.168.0.0/16"]));
        let tunnel = Route {
            interface: "wg-race".into(),
            kill_switch: true,
            ..Route::default()
        };
        let lan = route_for_with(&b, &tunnel, "http://192.168.254.254/feed");
        assert!(
            lan.is_direct() && lan.bypassed && !lan.kill_switch,
            "{lan:?}"
        );
        assert!(
            lan.preflight().is_ok(),
            "the kill switch does not refuse it"
        );
        assert_eq!(
            route_for_with(&b, &tunnel, "https://tracker.example/rss"),
            tunnel
        );
        assert_eq!(
            route_for_with(&Bypass::default(), &tunnel, "http://192.168.254.254/"),
            tunnel,
            "an empty list changes nothing"
        );
    }

    #[tokio::test]
    async fn a_bypassed_request_follows_no_redirect_off_the_list() {
        // A LAN host answering with a redirect to a host not on the list:
        // followed, it would leave by the default route outside the tunnel.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let _ = s
                    .write_all(
                        format!(
                            "HTTP/1.1 302 Found\r\nLocation: http://localhost:{port}/next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        )
                        .as_bytes(),
                    )
                    .await;
            }
        });
        let (b, _) = Bypass::parse(&list(&["127.0.0.1"]));
        let client = reqwest::Client::builder()
            .redirect(bypass_redirects(Arc::new(b)))
            .build()
            .unwrap();
        let e = client
            .get(format!("http://127.0.0.1:{port}/feed"))
            .send()
            .await
            .unwrap_err();
        assert!(e.is_redirect(), "{e:?}");
        assert!(format!("{e:?}").contains("bypass"), "{e:?}");
    }

    #[test]
    fn a_new_route_is_a_new_generation() {
        let before = route();
        let other = Route {
            interface: "lo".into(),
            ..(*before).clone()
        };
        assert!(set(other.clone()));
        assert!(!set(other), "the same route twice is no change");
        set((*before).clone());
    }
}
