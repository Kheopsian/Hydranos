- A move of a torrent's data no longer writes over, renames onto or deletes a
  file that appeared at its destination after the move was planned: each file
  is checked again just before it is copied or renamed, a file that is not the
  torrent's own refuses the move and stays untouched, and a failed copy removes
  only the file it created.
