- At start, a warning now names each fleet node declared over cleartext
  `http://` whose host is neither loopback nor inside a managed WireGuard
  network, since its API key and the torrents sent to it cross the network
  unencrypted. Nothing is refused and no setting changes.
