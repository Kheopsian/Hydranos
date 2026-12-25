- A magnet now looks for its metadata under a peer id of its own, and the
  torrent it becomes keeps that id and its announce `key`. Until now every
  magnet used the engine's id, which tied them together, and a tracker saw two
  clients for one torrent. After a restart, a magnet still waiting takes a new
  id.
