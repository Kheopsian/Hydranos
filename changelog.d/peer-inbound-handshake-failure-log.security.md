- Failed inbound handshakes (an encrypted handshake that does not complete, a
  refused PROXY v2 header) no longer write one warning each: they are counted
  and summed up in one line per minute, with the detail at debug level.
