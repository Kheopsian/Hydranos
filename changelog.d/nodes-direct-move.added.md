- A torrent can go to another node, or be fetched from one, directly: the files
  are copied from node to node, without the swarm, so a private tracker counts no
  download and no second completion. Its totals, ratio, seeding time, dates, the
  dates of its tags, its stopped state and an unfinished download go with it. The
  all-time totals of both nodes do not change. The old copy keeps seeding until
  the last pieces go, then stops, and is removed once the other node has taken
  over. Needs this version on both nodes.
- `[daemon] node_move_mode`, and a choice in the send menu: `automatic` (the
  default) sends private torrents directly and lets public ones download from the
  swarm (fast, as before), `direct` and `fast` always do the one.
