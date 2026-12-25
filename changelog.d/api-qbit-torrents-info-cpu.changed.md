- The qBittorrent listing (`/api/v2/torrents/info`) costs much less CPU: each
  torrent is read straight into its row instead of through two intermediate
  JSON objects, and only the page asked for is written out. The answer is the
  same.
