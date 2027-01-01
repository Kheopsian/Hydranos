- A seed-only torrent that was not complete kept every seed it was handed. A
  seed-only torrent never asks for a piece, so a peer that holds all of them
  has nothing to take from it and nothing to give it, and a complete torrent
  already dropped such a peer. But an incomplete seed-only torrent keeps the
  status `Downloading`, which the drop did not look at, so each one held every
  seed its trackers, the DHT and PEX returned, for as long as it ran: on a
  node with a few hundred of them, about 28,000 open connections that never
  moved a byte, which held about 750 MB. The drop now covers a seed-only
  torrent whatever it holds. A peer that is missing pieces is kept and served,
  and a torrent that downloads keeps its seeds.
