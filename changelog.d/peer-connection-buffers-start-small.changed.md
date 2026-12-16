- A peer connection costs about 11 KiB less memory. Its read and write buffers
  started at 8 KiB each, whatever the connection did; they now start at 1 KiB
  and grow when a frame needs more. A connection that sent a block through the
  buffered path (encrypted peers and uTP) also lets go of what it grew to send
  it, 16 KiB, and 16 KiB more when it is encrypted, instead of keeping it for as
  long as it idles. Measured with the same 1,400 idle seeding connections: 26
  KiB each before, 15 KiB after.
