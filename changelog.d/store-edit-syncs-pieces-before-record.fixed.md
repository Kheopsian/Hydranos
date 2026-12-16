- An edit made while a torrent downloads (rate limit, download order,
  seed-only, trackers, save path, file rename) saved the resume record from the
  live bitfield without first syncing the pieces written since the last sweep.
  The files are now synced first, as in a sweep or a completion, and a file
  that will not sync stops being counted as held before the record is built.
