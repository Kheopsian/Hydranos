- New option `trusted_proxies` (a list of addresses or CIDR ranges, IPv4 and
  IPv6) for the PROXY v2 listener. When it is set, only those sources are
  believed as a relay: the private ranges and `proxy_v2_trusted_sources` no
  longer count, and an empty list trusts none. When it is absent nothing
  changes. An entry that is not an address or a range is refused when the
  config is loaded. The peer address a header declares must now be a usable
  one (a real port, not unspecified, multicast or broadcast), or the
  connection is refused.
