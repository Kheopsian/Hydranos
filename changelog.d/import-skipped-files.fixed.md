- The qBittorrent and Transmission imports keep the files set not to be
  downloaded, and check such a torrent instead of trusting it. From qBittorrent
  it used to end in error over the missing files, or to seed pre-allocated files
  full of zeros; from Transmission it downloaded the files that were left out.
