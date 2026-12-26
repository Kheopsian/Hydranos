- A torrent whose metainfo the store failed to read at startup was taken for
  one without metainfo: nothing was logged, it stayed out of its engine until
  the next start, and its store row could then be removed as an orphan. The
  read is now tried again, once at once and once after the other torrents, a
  failure is logged, and the row of a torrent that could not be loaded is kept.
