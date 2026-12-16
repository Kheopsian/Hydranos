- The per-engine state database (`state.db` and its `-wal`/`-shm` files) is now
  created readable by its owner only (0600) on Unix, and one an earlier run left
  with wider permissions is restricted at startup. It holds the announce URLs of
  the torrents, so this no longer depends on `private_files`. A backup tool or
  script that read these files as another user loses access: run it as the
  daemon's user, or copy the database through the daemon's own backup.
