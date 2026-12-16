//! PROXY protocol v2 parser.
//!
//! Format (ref: https://www.haproxy.org/download/1.8/doc/proxy-protocol.txt):
//!   bytes 0..12  : signature   0D 0A 0D 0A 00 0D 0A 51 55 49 54 0A
//!   byte  12     : ver/cmd     (ver=2 upper nibble, cmd=PROXY=1 lower nibble; 0=LOCAL)
//!   byte  13     : fam/proto   (fam: INET=1, INET6=2 ; proto: STREAM=1, DGRAM=2)
//!   bytes 14..16 : len (BE)    remaining header bytes
//!   bytes 16..   : payload (INET: 12B, INET6: 36B)

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use tokio::io::{AsyncRead, AsyncReadExt};

const SIG: [u8; 12] = [
    0x0D, 0x0A, 0x0D, 0x0A, 0x00, 0x0D, 0x0A, 0x51, 0x55, 0x49, 0x54, 0x0A,
];

/// Parse a PROXY v2 header from the start of an async stream.
/// Returns the real peer SocketAddr on success. Consumes exactly the header bytes
/// from the stream; subsequent reads start at the BT handshake.
pub async fn parse_v2<R: AsyncRead + Unpin>(mut reader: R) -> io::Result<SocketAddr> {
    let mut hdr = [0u8; 16];
    reader.read_exact(&mut hdr).await?;
    if hdr[0..12] != SIG {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "PROXY v2: bad signature",
        ));
    }
    let version = (hdr[12] & 0xF0) >> 4;
    let cmd = hdr[12] & 0x0F;
    if version != 2 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("PROXY v2: wrong version {}", version),
        ));
    }
    let fam = (hdr[13] & 0xF0) >> 4;
    let proto = hdr[13] & 0x0F;
    let len = u16::from_be_bytes([hdr[14], hdr[15]]) as usize;

    // Upper bound : INET6+STREAM = 36 bytes, plus TLVs can extend.
    // Guard against malicious huge len.
    if len > 536 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("PROXY v2: header too large ({})", len),
        ));
    }

    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).await?;

    if cmd == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "PROXY v2: LOCAL command not supported",
        ));
    }

    let declared = match (fam, proto) {
        (1, 1) if len >= 12 => {
            let src = Ipv4Addr::new(payload[0], payload[1], payload[2], payload[3]);
            let src_port = u16::from_be_bytes([payload[8], payload[9]]);
            SocketAddr::new(IpAddr::V4(src), src_port)
        }
        (2, 1) if len >= 36 => {
            let mut src6 = [0u8; 16];
            src6.copy_from_slice(&payload[0..16]);
            let src_port = u16::from_be_bytes([payload[32], payload[33]]);
            SocketAddr::new(IpAddr::V6(Ipv6Addr::from(src6)), src_port)
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "PROXY v2: unsupported fam={} proto={} len={}",
                    fam, proto, len
                ),
            ))
        }
    };
    check_declared(declared)
}

/// The address a header declares for the peer has to be one a peer can have:
/// a real port, and an address that is neither unspecified, multicast nor the
/// v4 broadcast. Whoever sent the header, such a source is not a peer, and
/// handing it on would put a meaningless key into the IP filter and the
/// per-address limits.
fn check_declared(addr: SocketAddr) -> io::Result<SocketAddr> {
    let ip = match addr.ip() {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(v6)),
        v4 => v4,
    };
    let why = if addr.port() == 0 {
        Some("port 0")
    } else if ip.is_unspecified() {
        Some("unspecified address")
    } else if ip.is_multicast() {
        Some("multicast address")
    } else if ip == IpAddr::V4(Ipv4Addr::BROADCAST) {
        Some("broadcast address")
    } else {
        None
    };
    match why {
        Some(w) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("PROXY v2: declared source is not a peer ({w})"),
        )),
        None => Ok(addr),
    }
}

/// One entry of `trusted_proxies`: an address and a prefix length. A bare
/// address is the /32 (v4) or /128 (v6) of itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    ip: IpAddr,
    prefix: u8,
}

impl Cidr {
    /// `192.0.2.7`, `198.51.100.0/24`, `2001:db8::/32`, `[2001:db8::1]`.
    pub fn parse(text: &str) -> Result<Cidr, String> {
        let t = text.trim();
        let (addr, bits) = match t.split_once('/') {
            Some((a, b)) => (a, Some(b)),
            None => (t, None),
        };
        let ip: IpAddr = addr
            .trim()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse()
            .map_err(|_| format!("{text:?} is not an IP address or a CIDR range"))?;
        let max = if ip.is_ipv4() { 32 } else { 128 };
        let prefix = match bits {
            None => max,
            Some(b) => b
                .trim()
                .parse::<u8>()
                .ok()
                .filter(|p| *p <= max)
                .ok_or_else(|| format!("{text:?}: the prefix length must be 0 to {max}"))?,
        };
        // An IPv4 address written in its mapped form is the IPv4 range: a v4
        // source is matched as v4, so `::ffff:192.0.2.0/120` would otherwise
        // never match anything. The prefix counts from the v6 width.
        if let IpAddr::V6(v6) = ip {
            if let Some(v4) = v6.to_ipv4_mapped() {
                if prefix < 96 {
                    return Err(format!(
                        "{text:?}: a v4-mapped range needs a prefix length of 96 to 128"
                    ));
                }
                return Ok(Cidr {
                    ip: IpAddr::V4(v4),
                    prefix: prefix - 96,
                });
            }
        }
        Ok(Cidr { ip, prefix })
    }

    pub fn contains(&self, other: IpAddr) -> bool {
        // A v4 source reached through a dual-stack socket arrives as
        // ::ffff:a.b.c.d: it is the v4 address for matching.
        let other = match other {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(other),
            v4 => v4,
        };
        match (self.ip, other) {
            (IpAddr::V4(a), IpAddr::V4(b)) => {
                let m = u32::MAX.checked_shl(32 - self.prefix as u32).unwrap_or(0);
                u32::from(a) & m == u32::from(b) & m
            }
            (IpAddr::V6(a), IpAddr::V6(b)) => {
                let m = u128::MAX.checked_shl(128 - self.prefix as u32).unwrap_or(0);
                u128::from(a) & m == u128::from(b) & m
            }
            _ => false,
        }
    }
}

/// The `trusted_proxies` option, read: every entry, or the first one that is
/// wrong, named. Used at load time so a typo stops the start instead of
/// silently trusting less (or more) than the file says.
pub fn parse_trusted_proxies<S: AsRef<str>>(list: &[S]) -> Result<Vec<Cidr>, String> {
    list.iter()
        .map(|s| Cidr::parse(s.as_ref()).map_err(|e| format!("trusted_proxies: {e}")))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[tokio::test]
    async fn parses_inet_stream() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&SIG);
        buf.push(0x21); // ver=2 cmd=PROXY
        buf.push(0x11); // fam=INET proto=STREAM
        buf.extend_from_slice(&12u16.to_be_bytes());
        buf.extend_from_slice(&[1, 2, 3, 4]); // src
        buf.extend_from_slice(&[5, 6, 7, 8]); // dst
        buf.extend_from_slice(&50000u16.to_be_bytes()); // src port
        buf.extend_from_slice(&16172u16.to_be_bytes()); // dst port
        let addr = parse_v2(Cursor::new(buf)).await.unwrap();
        assert_eq!(addr.to_string(), "1.2.3.4:50000");
    }

    #[tokio::test]
    async fn parses_inet6_stream() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&SIG);
        buf.push(0x21);
        buf.push(0x21); // fam=INET6 proto=STREAM
        buf.extend_from_slice(&36u16.to_be_bytes());
        let src = [
            0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x01,
        ];
        let dst = [0u8; 16];
        buf.extend_from_slice(&src);
        buf.extend_from_slice(&dst);
        buf.extend_from_slice(&40000u16.to_be_bytes());
        buf.extend_from_slice(&16172u16.to_be_bytes());
        let addr = parse_v2(Cursor::new(buf)).await.unwrap();
        assert_eq!(addr.to_string(), "[2001:db8::1]:40000");
    }

    fn inet6_header(src: [u8; 16], port: u16) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&SIG);
        buf.push(0x21);
        buf.push(0x21);
        buf.extend_from_slice(&36u16.to_be_bytes());
        buf.extend_from_slice(&src);
        buf.extend_from_slice(&[0u8; 16]);
        buf.extend_from_slice(&port.to_be_bytes());
        buf.extend_from_slice(&16172u16.to_be_bytes());
        buf
    }

    #[tokio::test]
    async fn rejects_declared_v6_addresses_no_peer_can_have() {
        let mut mc = [0u8; 16];
        mc[0] = 0xff;
        mc[1] = 0x02;
        mc[15] = 1;
        for (src, port) in [
            ([0u8; 16], 40000u16),
            (mc, 40000),
            (Ipv6Addr::LOCALHOST.octets(), 0),
        ] {
            let r = parse_v2(Cursor::new(inet6_header(src, port))).await;
            assert!(r.is_err(), "{src:?}:{port}");
        }
        // A v4-mapped multicast is multicast too.
        let mapped = Ipv4Addr::new(224, 0, 0, 1).to_ipv6_mapped().octets();
        assert!(parse_v2(Cursor::new(inet6_header(mapped, 40000)))
            .await
            .is_err());
    }

    #[test]
    fn cidr_matches_addresses_and_ranges_of_both_families() {
        let c = |s: &str| Cidr::parse(s).unwrap();
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        assert!(c("192.0.2.7").contains(ip("192.0.2.7")));
        assert!(!c("192.0.2.7").contains(ip("192.0.2.8")));
        assert!(c("198.51.100.0/24").contains(ip("198.51.100.255")));
        assert!(!c("198.51.100.0/24").contains(ip("203.0.113.0")));
        assert!(c("0.0.0.0/0").contains(ip("203.0.113.1")));
        assert!(c("2001:db8::/32").contains(ip("2001:db8:ffff::1")));
        assert!(!c("2001:db8::/32").contains(ip("2001:db9::1")));
        assert!(c("[2001:db8::1]").contains(ip("2001:db8::1")));
        // A v4 range matches the v4-mapped form of its addresses, not v6 ones.
        assert!(c("192.0.2.0/24").contains(ip("::ffff:192.0.2.9")));
        assert!(!c("192.0.2.0/24").contains(ip("2001:db8::1")));
    }

    #[test]
    fn a_v4_mapped_range_is_the_v4_range() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let c = Cidr::parse("::ffff:192.0.2.0/120").unwrap();
        assert!(c.contains(ip("192.0.2.9")));
        assert!(c.contains(ip("::ffff:192.0.2.200")));
        assert!(!c.contains(ip("198.51.100.1")));
        let one = Cidr::parse("::ffff:192.0.2.7").unwrap();
        assert!(one.contains(ip("192.0.2.7")) && !one.contains(ip("192.0.2.8")));
        assert!(Cidr::parse("::ffff:0.0.0.0/96")
            .unwrap()
            .contains(ip("203.0.113.1")));
        // Below /96 it would reach past the v4 space.
        assert!(Cidr::parse("::ffff:192.0.2.0/95").is_err());
        assert!(Cidr::parse("::ffff:192.0.2.0/0").is_err());
        // A real v6 range is untouched.
        assert!(Cidr::parse("2001:db8::/32")
            .unwrap()
            .contains(ip("2001:db8::1")));
    }

    #[test]
    fn cidr_refuses_what_it_cannot_read() {
        for bad in [
            "",
            "nope",
            "192.0.2.0/33",
            "2001:db8::/129",
            "192.0.2.0/-1",
            "192.0.2.0/x",
            "192.0.2.256",
        ] {
            assert!(Cidr::parse(bad).is_err(), "{bad:?}");
        }
        let e = parse_trusted_proxies(&["192.0.2.1", "bogus"]).unwrap_err();
        assert!(e.contains("trusted_proxies") && e.contains("bogus"), "{e}");
        assert!(parse_trusted_proxies::<&str>(&[]).unwrap().is_empty());
    }

    #[tokio::test]
    async fn rejects_bad_sig() {
        let buf = vec![0u8; 16];
        assert!(parse_v2(Cursor::new(buf)).await.is_err());
    }
}
