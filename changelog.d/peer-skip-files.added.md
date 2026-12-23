- A file can be set to "Do not download" (priority 0), in a torrent's Content
  tab, on `POST /api/torrents/:info_hash/download-order` and on the qBittorrent
  `torrents/filePrio`, which used to answer 409. The torrent is done, and seeds,
  once it holds its other files. Peers and trackers are still told exactly which
  pieces it holds. A piece shared with a wanted file is fetched, so a skipped
  file can exist in part.
