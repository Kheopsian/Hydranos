- A seed-only torrent that is not complete now waits five minutes before
  connecting again to a seed whose connection just ended, as a complete one
  already did. It never asks for a piece, so such a seed has nothing for it, but
  its status stays `Downloading` and the wait did not apply.
