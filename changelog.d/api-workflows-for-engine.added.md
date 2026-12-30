- `GET /api/workflows/for/:info_hash` takes `?engine=`: which copy to judge when
  several engines hold the torrent. A condition under a `not` is marked
  `negated`, and `blocked_by` names it when it is true.
