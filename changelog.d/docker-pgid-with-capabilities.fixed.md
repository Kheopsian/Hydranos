- A container given `NET_ADMIN` or `SYS_ADMIN` whose `PUID` matched an account
  of the image (33, 65534...) ran in that account's group instead of `PGID`. It
  now runs as `PUID:PGID`, with or without the capabilities.
