- Every torrent row has `swarm_counted`: whether a tracker has given a count of
  the swarm. Only rows with a DHT estimate had it, so a 0 in `swarm_seeds` could
  not be told from a count nobody gave.
