- A piece that is lost (a recheck finds it bad, a file is gone or unreadable) is
  now announced to the peers that speak BEP 54 `lt_donthave`, instead of leaving
  them to ask for it and be refused. They are told again when it is back. The
  same message from a peer is read: the piece is asked of somebody else. Public
  torrents only, as a private one offers no extension.
