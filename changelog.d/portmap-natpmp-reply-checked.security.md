- A NAT-PMP reply is accepted only from the gateway that was asked, with the
  right version, opcode and internal port, and a lease never longer than the
  one requested. A forged datagram could fake a mapping, make trackers be told
  a port nobody opened, or stop the lease from ever being renewed.
