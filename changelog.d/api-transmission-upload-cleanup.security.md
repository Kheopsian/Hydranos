- A zip uploaded for a Transmission import stayed unpacked in the data folder
  for good, readable by other local users, passkeys included. It is now written
  for its owner only, and removed once the import has nothing left to retry, or
  at the next upload. Only a folder named `transmission-` and digits is
  removed: a config you copied into the import folder yourself is left alone.
- A `.torrent` or `.resume` file over 64 MB in an imported Transmission folder is
  skipped instead of being read into memory.
