- The check that keeps fetches off internal addresses now also covers IPv6
  forms that carry an internal IPv4 address (NAT64, 6to4, Teredo,
  IPv4-compatible), site-local IPv6, `0.0.0.0/8` and `198.18.0.0/15`.
