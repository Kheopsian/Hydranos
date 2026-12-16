- Deleting a torrent with its files now holds its folder while it works out
  which files another torrent still reads, as adding a torrent already does.
  A torrent added at the same time is either seen and its files kept, or waits
  until the delete is done.
