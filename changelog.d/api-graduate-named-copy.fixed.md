- `POST /api/torrents/:info_hash/graduate` takes `?engine=`, the copy to move
  when several engines have the torrent. It always moved the first one found. It
  also keeps a space at the end of `save_path`, which some folders have.
