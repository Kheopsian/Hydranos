- `/api/v2/sync/maindata` of the qBittorrent-compatible API costs much less
  CPU: the torrents are written straight to the answer instead of being
  gathered in one JSON object first. The answer is the same.
