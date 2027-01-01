- `GET /api/torrents/:info_hash/files/matches` lists the files of a torrent that
  are not on disk, each with the files under its save path of exactly that size, and
  apart (`changed`) those of its name and another size.
