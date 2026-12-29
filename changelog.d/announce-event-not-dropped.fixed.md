- The `completed` of a download, and the `stopped` or `started` of a torrent you
  stop or resume, no longer wait for the next regular announce, up to half an
  hour, when another announce of the same torrent was in progress or had been
  asked for by hand less than a minute before. They go out right after it, unless
  the tracker is down or asked us to wait.
