//! Asking a home router to forward a port (UPnP IGD).
//!
//! The companion of `portfwd`, which speaks NAT-PMP. The two solve the same
//! problem for different equipment: NAT-PMP is what a VPN gateway answers --
//! Proton's, notably -- and almost no consumer router does. A home box speaks
//! IGD, over SSDP and SOAP. Supporting only one of them means half our users
//! get no mapping at all and cannot seed to anyone who is not already dialling
//! them.
//!
//! Done by hand rather than with a crate, for the same reason `portfwd` is:
//! the protocol is three requests, and a public repository is a worse place to
//! add a dependency than a private one.
//!
//! The sequence:
//!   1. SSDP -- a UDP multicast asking who is an InternetGatewayDevice. The
//!      answer carries a LOCATION, the URL of a description document.
//!   2. That document lists services; the one that maps ports is
//!      `WANIPConnection` or, on older ADSL boxes, `WANPPPConnection`.
//!   3. SOAP `AddPortMapping` on that service's control URL, renewed for as
//!      long as we want the mapping to live.

use std::net::SocketAddr;
use std::time::Duration;

/// Where SSDP discovery is shouted.
const SSDP_ADDR: &str = "239.255.255.250:1900";
/// How long to listen for answers. Routers reply within a second or so; the
/// spec has them stagger replies up to the MX we ask for.
const DISCOVERY_WINDOW: Duration = Duration::from_secs(3);
/// The MX we ask for, in seconds. Kept low so discovery does not hold up boot.
const MX: u8 = 2;
const HTTP_TIMEOUT: Duration = Duration::from_secs(5);
/// The most read of a router's answer to a mapping request.
const MAX_FAULT_BODY: usize = 64 * 1024;
/// The most of a description document that is read.
const MAX_DESCRIPTION: usize = 256 * 1024;

/// The service types that can map a port, most modern first.
const MAPPING_SERVICES: [&str; 3] = [
    "urn:schemas-upnp-org:service:WANIPConnection:2",
    "urn:schemas-upnp-org:service:WANIPConnection:1",
    "urn:schemas-upnp-org:service:WANPPPConnection:1",
];

/// A gateway we can talk to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gateway {
    /// Absolute URL of the service that maps ports.
    pub control_url: String,
    /// The service type, needed verbatim in every SOAP action.
    pub service_type: String,
}

/// The SSDP search datagram.
///
/// `MAN` really is a quoted string with a colon in it, and `ST` has to match a
/// device type the router advertises. Routers are strict about both: a
/// malformed search is answered with silence, which is indistinguishable from
/// having no router at all.
pub fn search_request() -> String {
    format!(
        "M-SEARCH * HTTP/1.1\r\n\
         HOST: {SSDP_ADDR}\r\n\
         MAN: \"ssdp:discover\"\r\n\
         MX: {MX}\r\n\
         ST: urn:schemas-upnp-org:device:InternetGatewayDevice:1\r\n\r\n"
    )
}

/// The `LOCATION` of a description document, from an SSDP reply.
///
/// Header names are case-insensitive and routers disagree about the case they
/// use, so the comparison is too.
pub fn location_of(reply: &str) -> Option<String> {
    for line in reply.lines() {
        // `?` here would give up on the status line, which carries no colon at
        // all -- and the status line is always first.
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("location") {
            let v = value.trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// Resolve a control URL, which the description document may give relative.
///
/// Routers give all three forms: absolute, root-relative, and bare. Getting
/// this wrong sends the SOAP call to the wrong host and the mapping silently
/// never happens.
pub fn resolve_url(base: &str, url: &str) -> String {
    if url.starts_with("http://") || url.starts_with("https://") {
        return url.to_string();
    }
    // The scheme and authority of the base: everything before the third slash.
    let origin = match base.find("://") {
        Some(i) => match base[i + 3..].find('/') {
            Some(j) => &base[..i + 3 + j],
            None => base,
        },
        None => base,
    };
    if let Some(rest) = url.strip_prefix('/') {
        format!("{origin}/{rest}")
    } else {
        format!("{origin}/{url}")
    }
}

/// Find the control URL of the first service that can map a port.
///
/// The document is XML, walked by hand: it is a fixed shape and pulling in a
/// parser to read two tags out of it is not a trade worth making. What matters
/// is that `controlURL` is taken from inside the SAME `<service>` block as the
/// `serviceType` that matched -- a document lists several services, and taking
/// the first `controlURL` in the file maps ports on whichever came first.
pub fn find_service(xml: &str, base: &str) -> Option<Gateway> {
    for wanted in MAPPING_SERVICES {
        let mut rest = xml;
        while let Some(i) = rest.find(wanted) {
            // The block containing this service type, bounded by </service>.
            let after = &rest[i..];
            let block_end = after.find("</service>").unwrap_or(after.len());
            let block = &after[..block_end];
            if let Some(url) = tag_value(block, "controlURL") {
                let control_url = resolve_url(base, &url);
                // On the device that described it, never elsewhere: an
                // absolute URL to another host would have our SOAP POST sent
                // wherever the document says.
                if host_of(&control_url).is_some() && host_of(&control_url) == host_of(base) {
                    return Some(Gateway {
                        control_url,
                        service_type: wanted.to_string(),
                    });
                }
            }
            rest = &after[wanted.len()..];
        }
    }
    None
}

/// The host of `url`, brackets off an IPv6 literal.
fn host_of(url: &str) -> Option<String> {
    let u = reqwest::Url::parse(url).ok()?;
    Some(
        u.host_str()?
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase(),
    )
}

/// The text of the first `<tag>` in this fragment.
fn tag_value(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    let v = xml[start..end].trim();
    if v.is_empty() {
        None
    } else {
        Some(v.to_string())
    }
}

/// The SOAP body asking for a mapping.
///
/// `NewLeaseDuration` of zero means "forever" to some routers and is rejected
/// by others, so a finite lease is always asked for and renewed. A permanent
/// mapping also outlives the process that wanted it, which is how a router
/// ends up with a table full of entries nobody can explain.
pub fn add_mapping_body(
    service_type: &str,
    internal_ip: &str,
    internal_port: u16,
    external_port: u16,
    protocol: &str,
    lease: Duration,
) -> String {
    format!(
        "<?xml version=\"1.0\"?>\
         <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
         s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
         <s:Body><u:AddPortMapping xmlns:u=\"{service_type}\">\
         <NewRemoteHost></NewRemoteHost>\
         <NewExternalPort>{external_port}</NewExternalPort>\
         <NewProtocol>{protocol}</NewProtocol>\
         <NewInternalPort>{internal_port}</NewInternalPort>\
         <NewInternalClient>{internal_ip}</NewInternalClient>\
         <NewEnabled>1</NewEnabled>\
         <NewPortMappingDescription>Hydranos</NewPortMappingDescription>\
         <NewLeaseDuration>{}</NewLeaseDuration>\
         </u:AddPortMapping></s:Body></s:Envelope>",
        lease.as_secs()
    )
}

/// A router's refusal, in its own words.
///
/// A SOAP fault comes back as HTTP 500 with the reason in the body. Reporting
/// "HTTP 500" alone leaves an operator with nothing; 718 and 725 in particular
/// are routine and mean something they can act on.
pub fn parse_fault(xml: &str) -> Option<(u16, String)> {
    let code: u16 = tag_value(xml, "errorCode")?.parse().ok()?;
    Some((code, fault_text(code).to_string()))
}

pub fn fault_text(code: u16) -> &'static str {
    match code {
        402 => "the router rejected the request as malformed",
        501 => "the router failed to act on the request",
        606 => "the router refuses to take orders from us",
        714 => "no such mapping to remove",
        715 => "the router will not map for a wildcard source",
        716 => "the router will not map a wildcard external port",
        718 => "that external port is already mapped to another machine",
        724 => "the router only maps a port to the same port number",
        725 => "the router only grants permanent leases",
        727 => "the router only maps to the same internal port",
        _ => "the router refused, without saying why",
    }
}

/// The SOAP body removing a mapping. A router knows one by its external port
/// and protocol.
pub fn delete_mapping_body(service_type: &str, external_port: u16, protocol: &str) -> String {
    format!(
        "<?xml version=\"1.0\"?>\
         <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
         s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
         <s:Body><u:DeletePortMapping xmlns:u=\"{service_type}\">\
         <NewRemoteHost></NewRemoteHost>\
         <NewExternalPort>{external_port}</NewExternalPort>\
         <NewProtocol>{protocol}</NewProtocol>\
         </u:DeletePortMapping></s:Body></s:Envelope>"
    )
}

/// Remove one mapping obtained with `add_mapping`.
pub async fn delete_mapping(
    gateway: &Gateway,
    external_port: u16,
    protocol: &str,
) -> Result<(), String> {
    // As for the mapping: no proxy. No redirect off the router either.
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(HTTP_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let body = delete_mapping_body(&gateway.service_type, external_port, protocol);
    let resp = client
        .post(&gateway.control_url)
        .header("Content-Type", "text/xml; charset=\"utf-8\"")
        .header(
            "SOAPAction",
            format!("\"{}#DeletePortMapping\"", gateway.service_type),
        )
        .body(body)
        .send()
        .await
        .map_err(|e| format!("cannot reach the router: {e}"))?;
    if resp.status().is_success() {
        Ok(())
    } else {
        Err(format!("the router answered {}", resp.status()))
    }
}

/// Shout on the local network and take the first gateway that answers.
pub async fn discover() -> Result<Gateway, String> {
    let target: SocketAddr = SSDP_ADDR
        .parse()
        .map_err(|e| format!("bad SSDP address: {e}"))?;
    discover_at(target).await
}

/// The same, asking a chosen address.
///
/// Split out so the search can be pointed at a socket on loopback: the
/// multicast group is the one part of this that a test cannot join, and
/// leaving it hard-coded would mean the whole discovery path ships unrun.
pub async fn discover_at(target: SocketAddr) -> Result<Gateway, String> {
    let socket = tokio::net::UdpSocket::bind(("0.0.0.0", 0))
        .await
        .map_err(|e| format!("cannot open a socket to search: {e}"))?;
    socket
        .send_to(search_request().as_bytes(), target)
        .await
        .map_err(|e| format!("cannot send the search: {e}"))?;

    let deadline = tokio::time::Instant::now() + DISCOVERY_WINDOW;
    let mut buf = [0u8; 2048];
    let mut last = String::from("no router answered the search");

    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(last);
        }
        let (n, from) = match tokio::time::timeout(remaining, socket.recv_from(&mut buf)).await {
            Ok(Ok(v)) => v,
            // ⚠ Windows surfaces the ICMP port-unreachable from our own
            // search as WSAECONNRESET on the NEXT recv of the same UDP
            // socket; Linux swallows it. Treating it as fatal turned "no
            // router answered" -- the ordinary case on a machine with no
            // UPnP gateway -- into a hard error on every Windows host. Keep
            // listening until the deadline; other devices may still answer.
            Ok(Err(e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionRefused
                ) =>
            {
                continue
            }
            Ok(Err(e)) => return Err(format!("cannot read the answer: {e}")),
            Err(_) => return Err(last),
        };
        let reply = String::from_utf8_lossy(&buf[..n]);
        let Some(location) = location_of(&reply) else {
            continue;
        };
        // Any host on the LAN can answer a search. Only a description served
        // by the device that answered is fetched: a reply naming another
        // host would have us GET, then POST to, wherever it chose.
        if host_of(&location).and_then(|h| h.parse::<std::net::IpAddr>().ok()) != Some(from.ip()) {
            last = format!("{} answered with a description on another host", from.ip());
            continue;
        }
        // Several devices may answer, and not all of them can map a port.
        // Keep asking until one describes a service that can.
        match describe(&location).await {
            Ok(g) => return Ok(g),
            Err(e) => last = e,
        }
    }
}

/// Fetch a description document and find the mapping service in it.
pub async fn describe(location: &str) -> Result<Gateway, String> {
    // The router is on the LAN: a proxy in the environment is not for it.
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(HTTP_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let mut resp = client
        .get(location)
        .send()
        .await
        .map_err(|e| format!("cannot fetch {location}: {e}"))?;
    // A description is a few kilobytes; nothing past `MAX_DESCRIPTION` is read.
    let mut raw = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("cannot read {location}: {e}"))?
    {
        if raw.len() + chunk.len() > MAX_DESCRIPTION {
            return Err(format!("{location} is larger than {MAX_DESCRIPTION} bytes"));
        }
        raw.extend_from_slice(&chunk);
    }
    let body = String::from_utf8_lossy(&raw);
    find_service(&body, location)
        .ok_or_else(|| format!("{location} describes no port mapping service"))
}

/// Ask for one mapping. `protocol` is `"TCP"` or `"UDP"`: an engine needs
/// both, TCP for its listener and UDP for uTP and the DHT, which share the
/// same port number.
pub async fn add_mapping(
    gateway: &Gateway,
    internal_ip: &str,
    internal_port: u16,
    external_port: u16,
    protocol: &str,
    lease: Duration,
) -> Result<(), String> {
    let body = add_mapping_body(
        &gateway.service_type,
        internal_ip,
        internal_port,
        external_port,
        protocol,
        lease,
    );
    // The router is on the LAN: a proxy in the environment is not for it.
    // No redirect either: the control URL was checked to be on the device that
    // answered the search, and a 307 would carry the POST anywhere it chose.
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(HTTP_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let resp = client
        .post(&gateway.control_url)
        .header("Content-Type", "text/xml; charset=\"utf-8\"")
        // ⚠️ This goes out as `soapaction:`, lowercased by the `http` crate.
        // HTTP/1.1 says header names are case-insensitive and a correct router
        // does not care -- but some cheap firmwares string-match `SOAPAction`
        // literally and answer 500 to anything else. That is why miniupnpc
        // builds its request by hand on a raw socket.
        //
        // Left as it is until a router is seen refusing it: writing our own
        // HTTP client to control one capital letter is a trade worth making
        // only against evidence, and the failure is loud -- the mapping is
        // refused, the reason is logged, and `map_once` falls through.
        .header(
            "SOAPAction",
            format!("\"{}#AddPortMapping\"", gateway.service_type),
        )
        .body(body)
        .send()
        .await
        .map_err(|e| format!("cannot reach the router: {e}"))?;

    if resp.status().is_success() {
        return Ok(());
    }
    // A UPnP fault is a few hundred bytes. Whatever answers is not given more
    // memory than that deserves.
    let text = typhon_engine::tracker::http::read_capped(resp, MAX_FAULT_BODY)
        .await
        .unwrap_or_default();
    match parse_fault(&String::from_utf8_lossy(&text)) {
        Some((code, why)) => Err(format!("{why} (UPnP error {code})")),
        None => Err("the router refused the mapping".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A router that answers the mapping request with a redirect is refused,
    /// and nothing is sent where it points.
    #[tokio::test]
    async fn a_redirected_mapping_request_is_not_followed() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_at = target.local_addr().unwrap();
        let router = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let router_at = router.local_addr().unwrap();
        let answer = tokio::spawn(async move {
            let (mut c, _) = router.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = c.read(&mut buf).await.unwrap();
            let reply = format!(
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{target_at}/\r\n\
                 Content-Length: 0\r\nConnection: close\r\n\r\n"
            );
            c.write_all(reply.as_bytes()).await.unwrap();
        });
        let gateway = Gateway {
            control_url: format!("http://{router_at}/ctl"),
            service_type: "urn:schemas-upnp-org:service:WANIPConnection:1".to_string(),
        };
        let out = add_mapping(
            &gateway,
            "192.168.1.2",
            6881,
            6881,
            "TCP",
            Duration::from_secs(60),
        )
        .await;
        assert!(out.is_err(), "a redirect is not a mapping");
        answer.await.unwrap();
        let reached = tokio::time::timeout(Duration::from_millis(200), target.accept()).await;
        assert!(reached.is_err(), "the redirect was followed");
    }

    const DESC: &str = r#"
<root><device>
  <deviceType>urn:schemas-upnp-org:device:InternetGatewayDevice:1</deviceType>
  <serviceList>
    <service>
      <serviceType>urn:schemas-upnp-org:service:Layer3Forwarding:1</serviceType>
      <controlURL>/ctl/L3F</controlURL>
    </service>
  </serviceList>
  <deviceList><device><serviceList>
    <service>
      <serviceType>urn:schemas-upnp-org:service:WANIPConnection:1</serviceType>
      <controlURL>/ctl/IPConn</controlURL>
    </service>
  </serviceList></device></deviceList>
</device></root>"#;

    /// Routers answer a malformed search with silence, which reads exactly like
    /// having no router. Every field here is one a router checks.
    #[test]
    fn the_search_carries_what_a_router_checks() {
        let r = search_request();
        assert!(r.starts_with("M-SEARCH * HTTP/1.1\r\n"));
        assert!(
            r.contains("MAN: \"ssdp:discover\""),
            "quoted, with the colon: {r}"
        );
        assert!(r.contains("HOST: 239.255.255.250:1900"));
        assert!(r.contains("ST: urn:schemas-upnp-org:device:InternetGatewayDevice:1"));
        assert!(r.ends_with("\r\n\r\n"), "a blank line ends the request");
    }

    /// Header case is the router's choice, not ours.
    #[test]
    fn the_location_is_found_whatever_its_case() {
        let reply = "HTTP/1.1 200 OK\r\nCACHE-CONTROL: max-age=120\r\nlocation: http://192.168.99.1:5000/rootDesc.xml\r\n\r\n";
        assert_eq!(
            location_of(reply).as_deref(),
            Some("http://192.168.99.1:5000/rootDesc.xml")
        );
        let upper = "HTTP/1.1 200 OK\r\nLOCATION: http://10.0.0.1/d.xml\r\n\r\n";
        assert_eq!(location_of(upper).as_deref(), Some("http://10.0.0.1/d.xml"));
    }

    #[test]
    fn a_reply_without_a_location_is_not_a_gateway() {
        assert_eq!(location_of("HTTP/1.1 200 OK\r\nSERVER: x\r\n\r\n"), None);
    }

    /// The control URL comes from the same `<service>` block as the matching
    /// service type. Taking the first one in the document would post to
    /// Layer3Forwarding, which maps nothing and fails obscurely.
    #[test]
    fn the_control_url_comes_from_the_matching_service() {
        let g = find_service(DESC, "http://192.168.99.1:5000/rootDesc.xml").unwrap();
        assert_eq!(g.control_url, "http://192.168.99.1:5000/ctl/IPConn");
        assert_eq!(
            g.service_type,
            "urn:schemas-upnp-org:service:WANIPConnection:1"
        );
    }

    /// Older ADSL boxes only have the PPP flavour.
    #[test]
    fn the_ppp_service_is_accepted_too() {
        let xml = DESC.replace("WANIPConnection:1", "WANPPPConnection:1");
        let g = find_service(&xml, "http://192.168.99.1:5000/d.xml").unwrap();
        assert_eq!(
            g.service_type,
            "urn:schemas-upnp-org:service:WANPPPConnection:1"
        );
    }

    #[test]
    fn a_device_that_maps_nothing_yields_no_gateway() {
        let xml = "<root><service><serviceType>urn:schemas-upnp-org:service:WANCommonInterfaceConfig:1</serviceType><controlURL>/x</controlURL></service></root>";
        assert!(find_service(xml, "http://192.168.99.1/d.xml").is_none());
    }

    /// Routers give all three forms, and posting to the wrong host means the
    /// mapping never happens and nothing says so.
    #[test]
    fn a_control_url_is_resolved_in_all_three_forms() {
        let base = "http://192.168.99.1:5000/rootDesc.xml";
        assert_eq!(
            resolve_url(base, "http://10.0.0.1/ctl"),
            "http://10.0.0.1/ctl"
        );
        assert_eq!(
            resolve_url(base, "/ctl/IPConn"),
            "http://192.168.99.1:5000/ctl/IPConn"
        );
        assert_eq!(
            resolve_url(base, "ctl/IPConn"),
            "http://192.168.99.1:5000/ctl/IPConn"
        );
    }

    #[test]
    fn the_mapping_request_says_which_ports_and_for_how_long() {
        let b = add_mapping_body(
            "urn:schemas-upnp-org:service:WANIPConnection:1",
            "192.168.99.50",
            16171,
            16171,
            "TCP",
            Duration::from_secs(3600),
        );
        assert!(b.contains("<NewInternalPort>16171</NewInternalPort>"));
        assert!(b.contains("<NewExternalPort>16171</NewExternalPort>"));
        assert!(b.contains("<NewInternalClient>192.168.99.50</NewInternalClient>"));
        assert!(b.contains("<NewProtocol>TCP</NewProtocol>"));
        assert!(b.contains("<NewLeaseDuration>3600</NewLeaseDuration>"));
        assert!(b.contains("<NewEnabled>1</NewEnabled>"));
        // Named, so an operator looking at the router's table knows what it is.
        assert!(b.contains("<NewPortMappingDescription>Hydranos</NewPortMappingDescription>"));
    }

    /// A fault is an HTTP 500 with the reason in the body. "HTTP 500" alone
    /// leaves an operator with nothing to act on; 718 tells them exactly what
    /// to change.
    #[test]
    fn a_refusal_is_read_out_of_the_fault_body() {
        let xml = "<s:Envelope><s:Body><s:Fault><detail><UPnPError>\
                   <errorCode>718</errorCode></UPnPError></detail></s:Fault></s:Body></s:Envelope>";
        let (code, why) = parse_fault(xml).unwrap();
        assert_eq!(code, 718);
        assert!(why.contains("already mapped"), "{why}");
    }

    #[test]
    fn a_body_that_is_not_a_fault_yields_nothing() {
        assert!(parse_fault("<html>gateway timeout</html>").is_none());
    }
}

#[cfg(test)]
mod io_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    const DESC_DOC: &str = r#"<?xml version="1.0"?>
<root><device>
  <deviceType>urn:schemas-upnp-org:device:InternetGatewayDevice:1</deviceType>
  <serviceList><service>
    <serviceType>urn:schemas-upnp-org:service:WANIPConnection:1</serviceType>
    <controlURL>/ctl/IPConn</controlURL>
  </service></serviceList>
</device></root>"#;

    const FAULT: &str = r#"<?xml version="1.0"?>
<s:Envelope><s:Body><s:Fault><detail><UPnPError>
<errorCode>718</errorCode></UPnPError></detail></s:Fault></s:Body></s:Envelope>"#;

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
    }

    /// A router that answers one request with `status` and `body`, then stops.
    /// Returns its base URL and the request it received.
    fn router(
        status: &'static str,
        body: &'static str,
    ) -> (String, std::sync::mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            let mut buf = Vec::new();
            let mut byte = [0u8; 1];
            // Head only, then whatever body is already buffered: enough to see
            // the SOAPAction header and the action name.
            while !buf.ends_with(b"\r\n\r\n") {
                match sock.read(&mut byte) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => buf.push(byte[0]),
                }
            }
            let mut rest = vec![0u8; 4096];
            sock.set_read_timeout(Some(std::time::Duration::from_millis(200)))
                .ok();
            if let Ok(n) = sock.read(&mut rest) {
                buf.extend_from_slice(&rest[..n]);
            }
            let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = sock.write_all(head.as_bytes());
            let _ = sock.write_all(body.as_bytes());
            let _ = sock.flush();
        });
        (format!("http://127.0.0.1:{port}/rootDesc.xml"), rx)
    }

    /// The real fetch-and-parse path, against a router that answers. Only the
    /// parsing of this was covered before; the request itself never ran.
    #[test]
    fn a_description_document_is_fetched_and_read() {
        let (url, _rx) = router("200 OK", DESC_DOC);
        let g = rt()
            .block_on(describe(&url))
            .expect("the router described itself");
        assert_eq!(
            g.service_type,
            "urn:schemas-upnp-org:service:WANIPConnection:1"
        );
        // Resolved against the document's own URL, not guessed.
        assert!(g.control_url.ends_with("/ctl/IPConn"), "{}", g.control_url);
        assert!(g.control_url.starts_with("http://127.0.0.1:"));
    }

    /// A device that describes no mapping service is not a gateway. Answering
    /// otherwise would send the SOAP call somewhere that maps nothing.
    #[test]
    fn a_document_without_a_mapping_service_is_refused() {
        let (url, _rx) = router("200 OK", "<root><device></device></root>");
        let err = rt()
            .block_on(describe(&url))
            .expect_err("no service, no gateway");
        assert!(err.contains("no port mapping service"), "{err}");
    }

    /// The mapping request itself: it has to carry the SOAPAction header, and
    /// the action name has to be in the body. A router rejects either mistake
    /// with a fault that says nothing useful.
    #[test]
    fn a_mapping_request_carries_the_soap_action_and_the_body() {
        let (url, rx) = router("200 OK", "<ok/>");
        let g = Gateway {
            control_url: url,
            service_type: "urn:schemas-upnp-org:service:WANIPConnection:1".into(),
        };
        rt().block_on(add_mapping(
            &g,
            "192.168.99.50",
            16171,
            16171,
            "TCP",
            Duration::from_secs(3600),
        ))
        .expect("the router accepted");

        let req = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("a request arrived");
        assert!(req.starts_with("POST "), "{req}");
        // Lowercased, because the `http` crate normalises header names and
        // HTTP/1.1 says they are case-insensitive. Asserted as it actually
        // goes out rather than as one might wish: see the note on the header
        // in `add_mapping`.
        let lower = req.to_ascii_lowercase();
        assert!(
            lower.contains(
                "soapaction: \"urn:schemas-upnp-org:service:wanipconnection:1#addportmapping\""
            ),
            "the action header is what a router dispatches on: {req}"
        );
        assert!(req.contains("<u:AddPortMapping"), "{req}");
        assert!(
            req.contains("<NewInternalPort>16171</NewInternalPort>"),
            "{req}"
        );
    }

    /// A refusal arrives as HTTP 500 with the reason in the body. Reporting the
    /// status alone leaves an operator with nothing to change; 718 tells them
    /// the port is taken.
    #[test]
    fn a_soap_fault_becomes_the_routers_own_reason() {
        let (url, _rx) = router("500 Internal Server Error", FAULT);
        let g = Gateway {
            control_url: url,
            service_type: "urn:schemas-upnp-org:service:WANIPConnection:1".into(),
        };
        let err = rt()
            .block_on(add_mapping(
                &g,
                "192.168.99.50",
                16171,
                16171,
                "TCP",
                Duration::from_secs(3600),
            ))
            .expect_err("718 is a refusal");
        assert!(err.contains("already mapped"), "{err}");
        assert!(
            err.contains("718"),
            "the number is there for searching: {err}"
        );
    }

    /// The whole discovery path, end to end: a search goes out, an answer comes
    /// back with a LOCATION, the document behind it is fetched and read. None
    /// of this ran before -- only the string parsing did.
    #[test]
    fn discovery_finds_a_gateway_that_answers() {
        let (desc_url, _rx) = router("200 OK", DESC_DOC);

        // A router listening for the search, on loopback rather than the
        // multicast group a test cannot join.
        let ssdp = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind");
        let ssdp_addr = ssdp.local_addr().unwrap();
        let reply_url = desc_url.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 2048];
            let Ok((n, from)) = ssdp.recv_from(&mut buf) else {
                return;
            };
            let search = String::from_utf8_lossy(&buf[..n]).into_owned();
            // Only answer a search that is actually one: a router that is sent
            // a malformed M-SEARCH stays silent, and so does this.
            if !search.starts_with("M-SEARCH * HTTP/1.1") || !search.contains("ssdp:discover") {
                return;
            }
            let reply = format!(
                "HTTP/1.1 200 OK\r\nCACHE-CONTROL: max-age=120\r\nLOCATION: {reply_url}\r\n\
                 ST: urn:schemas-upnp-org:device:InternetGatewayDevice:1\r\n\r\n"
            );
            let _ = ssdp.send_to(reply.as_bytes(), from);
        });

        let g = rt()
            .block_on(discover_at(ssdp_addr))
            .expect("a gateway answered");
        assert_eq!(
            g.service_type,
            "urn:schemas-upnp-org:service:WANIPConnection:1"
        );
        assert!(g.control_url.ends_with("/ctl/IPConn"));
    }

    /// A router on `ip` that serves `body` to every request and counts them.
    fn counting_router(
        ip: &str,
        body: &'static str,
    ) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        let listener = TcpListener::bind(format!("{ip}:0")).expect("bind");
        let port = listener.local_addr().unwrap().port();
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let h = hits.clone();
        std::thread::spawn(move || {
            for sock in listener.incoming() {
                let Ok(mut sock) = sock else { return };
                h.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let mut buf = [0u8; 4096];
                sock.set_read_timeout(Some(std::time::Duration::from_millis(200)))
                    .ok();
                let _ = sock.read(&mut buf);
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(head.as_bytes());
                let _ = sock.write_all(body.as_bytes());
            }
        });
        (format!("http://{ip}:{port}/rootDesc.xml"), hits)
    }

    /// ⭐ A search answered from one host with a description on another is
    /// not followed: the other host is never asked.
    #[test]
    fn an_answer_pointing_at_another_host_is_not_followed() {
        let (desc_url, hits) = counting_router("127.0.0.2", DESC_DOC);
        let ssdp = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind");
        let ssdp_addr = ssdp.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut buf = [0u8; 2048];
            let Ok((_, from)) = ssdp.recv_from(&mut buf) else {
                return;
            };
            let reply = format!("HTTP/1.1 200 OK\r\nLOCATION: {desc_url}\r\n\r\n");
            let _ = ssdp.send_to(reply.as_bytes(), from);
        });
        let out = rt().block_on(discover_at(ssdp_addr));
        assert!(
            out.is_err(),
            "no gateway from another host: {:?}",
            out.map(|g| g.control_url)
        );
        assert_eq!(
            hits.load(std::sync::atomic::Ordering::Relaxed),
            0,
            "the other host was never asked"
        );
    }

    /// ⭐ A description whose control URL names another host yields no
    /// gateway: the SOAP request stays on the device that described itself.
    #[test]
    fn a_control_url_on_another_host_is_refused() {
        const ELSEWHERE: &str = r#"<root><serviceList><service>
    <serviceType>urn:schemas-upnp-org:service:WANIPConnection:1</serviceType>
    <controlURL>http://127.0.0.2:9/ctl/IPConn</controlURL>
  </service></serviceList></root>"#;
        let (url, _hits) = counting_router("127.0.0.1", ELSEWHERE);
        let out = rt().block_on(describe(&url));
        assert!(out.is_err(), "refused: {:?}", out.map(|g| g.control_url));
    }

    /// Nothing on the network is not an error to shout about, and it must not
    /// hang: a machine with no router is the ordinary case.
    #[test]
    fn a_silent_network_gives_up_rather_than_waiting() {
        let quiet = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind");
        let addr = quiet.local_addr().unwrap();
        drop(quiet); // nothing is listening there now

        let started = std::time::Instant::now();
        let err = rt()
            .block_on(discover_at(addr))
            .expect_err("nobody answered");
        assert!(err.contains("no router"), "{err}");
        assert!(
            started.elapsed() < DISCOVERY_WINDOW + Duration::from_secs(2),
            "gave up in {:?}, which is longer than the window",
            started.elapsed()
        );
    }

    /// The child half of the proxy test below: it runs in a process of its own
    /// (so the proxy variables never touch the other tests) and does nothing
    /// unless the parent handed it a router.
    #[test]
    fn proxy_probe_child() {
        let Ok(url) = std::env::var("IGD_PROBE_URL") else {
            return;
        };
        let g = rt()
            .block_on(describe(&url))
            .expect("the router described itself");
        let gw = Gateway {
            control_url: url,
            service_type: g.service_type,
        };
        rt().block_on(add_mapping(
            &gw,
            "192.168.99.5",
            6881,
            6881,
            "TCP",
            Duration::from_secs(60),
        ))
        .expect("the router mapped the port");
    }

    /// ⭐ The router is on the LAN: a proxy in the environment never sees the
    /// description fetch or the SOAP request.
    #[test]
    fn a_proxy_in_the_environment_is_not_used_for_the_router() {
        let (url, router_hits) = counting_router("127.0.0.1", DESC_DOC);
        let (proxy_url, proxy_hits) = counting_router("127.0.0.1", "");
        let proxy = proxy_url.trim_end_matches("/rootDesc.xml").to_string();
        let out = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args(["proxy_probe_child", "--nocapture", "--test-threads=1"])
            .env("IGD_PROBE_URL", &url)
            .env("HTTP_PROXY", &proxy)
            .env("http_proxy", &proxy)
            .env("ALL_PROXY", &proxy)
            .env("all_proxy", &proxy)
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .output()
            .expect("run the probe");
        let log = String::from_utf8_lossy(&out.stdout).into_owned()
            + &String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            proxy_hits.load(std::sync::atomic::Ordering::Relaxed),
            0,
            "the proxy was asked: {log}"
        );
        assert!(out.status.success(), "the probe failed: {log}");
        assert_eq!(
            router_hits.load(std::sync::atomic::Ordering::Relaxed),
            2,
            "describe and the mapping"
        );
    }
}
