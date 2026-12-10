- A webseed address with no host, such as `http://`, is refused. The torrent's
  name was then read as the host, so a crafted torrent could make the engine
  fetch from the LAN or the machine itself.
