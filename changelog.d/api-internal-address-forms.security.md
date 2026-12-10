- The check that keeps fetches off internal addresses now also covers IPv6
  forms that carry an internal IPv4 address (NAT64, 6to4, Teredo,
  IPv4-compatible), site-local IPv6, `0.0.0.0/8` and `198.18.0.0/15`.
- Behind a "fake-ip" DNS, which answers from `198.18.0.0/15`, webseeds are now
  refused unless `webseed_allow_internal` is on. So are RSS feeds, tracker lists
  and `.torrent` links given by host name, which that setting does not cover.
