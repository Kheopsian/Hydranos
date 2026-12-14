- A seeding torrent now waits five minutes before connecting again to another
  seed whose connection just ended, instead of redialling every seed the DHT
  lists about once a minute. A peer that still wants pieces is dialled again at
  once, and so is every peer of a torrent that is stopped, removed or no longer
  complete.
