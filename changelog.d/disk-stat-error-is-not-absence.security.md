- The check that compares a piece with a file already on disk, before writing
  over it, took any failure to look at the file for "the file is not there" and
  remembered that answer. Only a file that is really absent is now written
  without the comparison; any other failure compares, and is not remembered.
