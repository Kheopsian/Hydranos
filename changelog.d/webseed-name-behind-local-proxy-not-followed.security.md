- When the proxy the engine uses (`announce_proxy`, the peer SOCKS5 proxy or the
  environment one) is on a local address (loopback, private, or a name with no
  dot) and `webseed_allow_internal` is off, a webseed mirror or a redirect given
  by a name is no longer followed; one line per host says so. Mirrors written as
  an address keep the check they had, and a remote proxy changes nothing. To use
  such a mirror anyway, set `webseed_allow_internal = true`.
