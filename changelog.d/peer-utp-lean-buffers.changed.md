- A uTP connection costs about 60 KiB less memory on an engine that allows
  8,000 connections or more (the Hoard default is 12,000). The library builds,
  when a connection opens, an out-of-order queue sized from a 1 MiB receive
  window and a 32 KiB send buffer, so each end held 94 KiB before it had moved
  a byte, against 15 KiB for TCP. Those engines now open uTP connections with
  a 256 KiB window and an 8 KiB initial send buffer, which grows as the
  connection sends: 34 KiB per end, and a 24 MiB transfer over loopback takes
  the same time. The window caps one uTP download at about 20 Mbit/s at 100 ms
  of latency, which a node holding thousands of peers does not ask of any one
  of them; over a path with 20 to 100 ms of added latency a download measured no
  slower than with the library's window, because uTP's own congestion control
  holds it lower first. An engine below 8,000 connections (Race, 4,000) keeps the library's
  buffers. `TYPHON_UTP_RX_WINDOW_KIB` and `TYPHON_UTP_TX_INITIAL_KIB` set
  either figure for the engine, 0 meaning the library's.
