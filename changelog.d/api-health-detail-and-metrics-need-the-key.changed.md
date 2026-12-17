- `/metrics` and the detail of `/health` (uptime, store, engines, problems) now
  need the API key by default. Without it `/health` still answers the status
  word and the version with the same status code, so a Docker or Kubernetes
  healthcheck keeps working. A Prometheus scrape must send `X-Api-Key` (or
  `?apikey=` with `api_key_in_query = true`); to keep the old behaviour, set
  `metrics_require_key = false` and `health_detail_requires_key = false` under
  `[daemon]`.
