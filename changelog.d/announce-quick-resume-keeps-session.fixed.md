- Pausing a torrent and resuming it before the announcer had sent the queued
  `stopped` opened a new announce session: the bytes moved since the last
  announce and a `completed` still owed were never reported, and the tracker
  heard a second `started`. The session now goes on when the departure was
  never taken, and a new one opens only when it was.
