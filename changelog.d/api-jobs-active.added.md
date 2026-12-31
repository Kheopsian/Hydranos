- `GET /api/jobs` takes `?active=1` (jobs that have not ended, the one under way
  first), `?active=0` (those that ended, the last one first) and `?unsettled=1`
  (the failures of the last week that no newer job settled).
