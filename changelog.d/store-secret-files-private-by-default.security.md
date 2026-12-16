- The config file, the store `hydra.db` (with its `-wal`/`-shm`/`-journal`) and
  the per-engine resume records are now created readable by their owner only
  (0600) on Unix, and ones an earlier run left with wider permissions are
  restricted at startup (the config and the store) or when the records are
  loaded. They hold the API key, the password hash and the announce URLs, so
  this no longer depends on `private_files`, which still decides the rest. A
  backup tool, script or monitor that read these files as another user loses
  access: run it as the daemon's user, or use the daemon's own export. The
  image's first-run config is seeded 0600 as well.
