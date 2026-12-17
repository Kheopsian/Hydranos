- Each torrent now presents its own peer id, to its trackers and in every peer
  handshake, instead of one id shared by all the torrents of the engine. The
  id keeps the client's prefix (`-HY` and the version) and is kept in the
  torrent's saved state, so a torrent stays the same peer across restarts and
  engine moves. On an engine with several bindings, a torrent presents the
  same id on all of them. A torrent added before this version takes its own
  id at the first restart on this version, from the `started` that restart
  sends anyway: no extra announce. Nothing to do.
