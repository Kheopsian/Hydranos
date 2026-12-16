- Answers from a fleet node are now read within a size cap (16 MiB for JSON
  answers, 128 MiB for a fetched `.torrent`, 1 GiB for a relayed listing)
  instead of being held whole whatever their size. An answer past the cap is
  refused with an error that says so.
