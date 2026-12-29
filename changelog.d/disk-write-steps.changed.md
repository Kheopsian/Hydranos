- Downloads use less CPU on XFS and ext4 when the host's memory is fragmented: a
  piece is written in parts of 128 KiB instead of all at once, which made the
  kernel compact memory for every piece. ZFS still gets each piece whole.
