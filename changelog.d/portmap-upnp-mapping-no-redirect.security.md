- The UPnP port-mapping request no longer follows HTTP redirects. A device on
  the LAN that answered the router search could redirect it to any address and
  have the daemon POST there.
