- Estimate the size of a torrent's swarm from the DHT (BEP 33). A torrent whose peers come
  from the DHT no longer shows 0: the panel gets "DHT swarm seeds / leechers (estimate)", and
  the Seeds / Leechers columns show the estimate with an asterisk (`1225*`, `≥7800*` when the
  filter is full) where no tracker has answered with a count. The estimate is display only: the
  tracker figures, the workflow rules, the qBittorrent API and the sorting stay on the trackers'
  counts. Once a search has found its nodes, the eight closest are asked for their filters in
  separate queries, only for a torrent no tracker has counted, at most every 10
  minutes per torrent and 60 a minute for the whole engine; the peer search itself is unchanged.
