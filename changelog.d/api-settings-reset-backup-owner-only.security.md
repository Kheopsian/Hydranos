- The backup a settings reset writes (`<config>.bak-reset-*`) is now readable
  by the daemon's user only. It holds the API key, the password hash and proxy
  credentials, and was created world-readable. Backups already there are
  restricted at the next start.
