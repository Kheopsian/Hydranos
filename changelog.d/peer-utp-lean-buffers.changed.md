- A uTP connection costs about 60 KiB less memory on an engine that allows
  8,000 connections or more (the Hoard default is 12,000), and one uTP transfer
  there is slower over a distant path. The library builds, when a connection
  opens, an out-of-order queue sized from a 1 MiB receive window and a 32 KiB
  send buffer, so each end held 94 KiB before it had moved a byte. Those engines
  now open uTP connections with a 256 KiB window and an 8 KiB initial send
  buffer, which grows as the connection sends: 34 KiB per end. The window caps
  one uTP download at about 20 Mbit/s at 100 ms of latency. Measured over a
  relay, one connection received 2.4 to 2.7 MB/s instead of 4.5 at 40 ms, and
  1.4 to 1.5 instead of 2.6 to 3.9 at 100 ms. The smaller send buffer slows an
  upload too, to about a quarter at 40 ms and half at 100 ms. An engine below
  8,000 connections (Race, 4,000) keeps the library's buffers. The environment
  variables `TYPHON_UTP_RX_WINDOW_KIB` and `TYPHON_UTP_TX_INITIAL_KIB` set either
  figure for every engine of the process, Race included, 0 meaning the library's.
