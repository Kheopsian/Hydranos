- Downloads keep to `piece_memory_mb` when several torrents download at once: a
  finished piece no longer leaves the count for a moment before its write, which
  let one more piece start past the limit.
