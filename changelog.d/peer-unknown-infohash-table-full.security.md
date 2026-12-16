- When the table that tracks sources of unknown-info_hash handshakes is full,
  the oldest entry now makes room for a new source, which keeps being counted.
  `max_unknown_infohash_per_ip` keeps its default (0, off).
