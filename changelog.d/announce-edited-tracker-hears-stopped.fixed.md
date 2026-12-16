- Removing or rewriting a tracker URL on a torrent left the session that
  tracker held open: it never heard `stopped`, because the announcer only walks
  the current list. A tracker dropped by an edit while it held our `started` is
  now told `stopped` once, on the torrent's next pass, or with its departure if
  the torrent leaves first.
