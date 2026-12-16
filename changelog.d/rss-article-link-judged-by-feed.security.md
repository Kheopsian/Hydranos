- The link of an RSS article is now judged by the address of its feed, not by
  its own: a feed on a public host can no longer make the client fetch a
  `.torrent` from an address of the machine or its LAN. A feed on an internal
  host (a Prowlarr by its Docker name) keeps its internal links.
