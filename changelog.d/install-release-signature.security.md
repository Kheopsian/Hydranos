- `install.sh` can now check the minisign signature of the release archive and
  refuses a release older than the one already installed unless `--force` is
  given, including when the version comes from the controller's `/health`. This
  stays off, with a warning that only the checksum was checked, until the
  release signing key is built into the script; nothing changes for you before
  then. Once it is on, `minisign` must be installed on the node. A mirror that
  signs with its own key can set `HYDRANOS_RELEASE_PUBKEY`.
