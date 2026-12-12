- The in-memory queue of changed torrents kept for the list view stops growing
  past 100 000 entries. A setup driven only through the qBittorrent API never
  asks for that list, so the queue grew for as long as the daemon ran.
