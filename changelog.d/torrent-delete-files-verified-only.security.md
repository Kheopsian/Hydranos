- Removing a torrent together with its files now deletes only the files that
  carry at least one piece the torrent verified (plus its empty files). A file
  the torrent only names, and never verified, stays on the disk, and the
  removal logs how many were kept. A torrent added with skip_checking counts
  all its pieces as verified.
