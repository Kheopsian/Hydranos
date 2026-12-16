- A `trusted_proxies` entry written as an IPv4-mapped range
  (`::ffff:192.0.2.0/120`) never matched a v4 source. It is now read as the v4
  range (a prefix below 96 is refused). The Network tab's PROXY-v2 card has a
  "Trusted proxies" box for the option: empty removes the key (it is never
  written as `[]`), and a save that leaves the box alone keeps the file as it is.
