- Failed logins are now also counted per IPv6 /48, on top of the per-/64 count,
  with a higher ceiling (20 failures in 15 minutes, against 5 for a /64), so a
  routed prefix no longer gives every /64 of it a fresh budget. IPv4 is
  unchanged.
