- A peer connection costs about 11 KiB less memory. Its read and write buffers
  started at 8 KiB each, whatever the connection did; they now start at 1 KiB
  and grow when a frame needs more, and the write buffer of a connection that
  sent a block through the buffered path (encrypted peers and uTP) is released
  once the block is out, instead of staying at 16 KiB for as long as the
  connection idles. Measured with the same 1,400 idle seeding connections: 26
  KiB each before, 15 KiB after. A connection that moves data behaves as
  before.
