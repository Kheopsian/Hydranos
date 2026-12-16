- During the first seconds after a start, before the check that tells a file
  another torrent names from the torrent's own was in place, a piece could be
  written into an existing file without being compared. Writes now wait for
  that check, then proceed or are refused as usual; nothing errors in between.
