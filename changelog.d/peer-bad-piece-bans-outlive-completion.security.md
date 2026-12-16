- The bans and bad-piece counts held against peers that sent corrupt data are
  no longer wiped when a torrent completes: they are kept for 24 hours, in a
  table bounded at 4096 addresses, so a recheck that reopens the download does
  not start from a clean slate.
