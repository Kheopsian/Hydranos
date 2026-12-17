- `hydranos-update` can now verify a minisign signature on the release archive
  (`.minisig`, published beside it) and refuses a release older than the one
  installed unless `--force` is given. This stays off, with a warning that only
  the checksum was checked, until the release signing key is built into the
  updater; nothing changes for you before then. Once it is on, a release
  published without a valid signature is refused.
