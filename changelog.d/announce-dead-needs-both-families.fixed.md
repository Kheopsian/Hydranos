- A torrent reads `dead` in `tracker_error_class` only when no address family of
  a tracker says otherwise: IPv4 unreachable and IPv6 "unregistered" reads
  `unreachable`, so a workflow that deletes on `dead` leaves it alone. An IPv6
  half that never connected does not count, and neither does a family that is
  no longer announced.
- A `udp://` tracker whose name does not resolve is classed `unreachable`, not
  `other`.
