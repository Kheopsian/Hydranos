- `install.sh` decides whether the new node's sandbox hides `/home` by where each
  `--rw-path` really is, not by how it was written: a download folder given as a
  link to a folder under `/home` or `/root` now keeps it reachable, like the folder
  itself would.
