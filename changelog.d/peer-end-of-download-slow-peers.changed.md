- The end of a download with large pieces no longer waits for slow peers: a peer
  much faster than those fetching one of the last pieces is now asked for it too,
  even when four of them already are.
