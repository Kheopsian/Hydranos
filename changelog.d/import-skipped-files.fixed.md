- The qBittorrent import keeps the files set to "do not download", and checks
  such a torrent instead of trusting it. It used to end in error over the
  missing files, or to seed pre-allocated files full of zeros.
