- Faster downloads from a single fast peer: its next pieces are received while
  the ones it sent are verified and written, up to 8 of them. Each piece used to
  hold the connection until it was on the disk.
- Writes hold at most half of the disk turns of a volume, so what is read from it
  to be sent does not wait behind what is received.
