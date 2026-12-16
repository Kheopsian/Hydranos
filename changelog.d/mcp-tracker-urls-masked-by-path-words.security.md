- The tracker addresses the MCP `torrent_detail` tool hands to a model are now
  masked by a dedicated rule: only the host and the path words `announce` and
  `scrape` stay, every other path segment is replaced, whatever its length or
  characters.
