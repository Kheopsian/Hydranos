- A fleet node declared over plain `http://` is now refused unless its host is
  loopback or inside one of your WireGuard networks: declaring it, opening it,
  and every call to it (status, listings, adds, moves, key rotation) answer with
  a message instead of sending its API key or a .torrent, and a move no longer
  trusts what such a node says. A node already stored that way stays in the list
  and says why it is refused; to use it, declare it again over `https://` or
  reach it through a WireGuard network.
