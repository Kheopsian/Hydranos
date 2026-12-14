- New workflow condition `shared_blocks` ("blocks shared with another file
  (reflink)"): true when one of the torrent's files shares disk blocks with
  another file, as a copy made with `cp --reflink` does on btrfs and XFS. Such a
  file keeps a single name, so `external_links` cannot see it. It is an option:
  nothing changes for a workflow that does not use it, and `external_links`,
  `freeable_bytes` and the check made just before a deletion are unchanged.
  The link scan measures it with one pass per file, only on btrfs and XFS, and
  only while an enabled workflow uses the condition: otherwise no file is opened
  for it and the scan is the plain `stat` it was. When a workflow adds it, the
  scan starts measuring at its next cycle, and until a torrent has been measured
  the value is unknown. A workflow that uses it also measures again right before
  it deletes, and refuses if the files now share blocks or cannot be measured.
  Limits: the filesystem does not say whose clone it is, so clones made by
  Hydranos itself or between cross-seeds count as shared; on btrfs with
  snapshots almost every file reads as shared. Where blocks cannot be measured (ZFS, tmpfs and other filesystems),
  or until the scan has measured a torrent, the value is unknown and this
  condition is never true: `= true`, `= false`, `!= true` and a `not` around
  them all fail to match. `/api/status` `storage` gains `cloned_files` and
  `clone_unmeasurable_files`.
