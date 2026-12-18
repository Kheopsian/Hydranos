- An incomplete seed-only torrent is no longer counted as a download. It runs
  with the status `Downloading` but never asks for a piece, so on a node with
  637 of them the header of the Hoard tab read "Downloading 637" while the list's
  own filter showed 8. They are now counted under their own state, `seed_only`,
  in the engine stats and in `hydra_torrents_by_state`, and `downloading` holds
  only the torrents that download.
