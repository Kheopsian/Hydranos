- `GET /api/settings` masks agent tokens, webhook URLs and Radarr and Sonarr
  keys left over from 3.x, and the password in `gluetun_url`, `public_url`,
  `exit_probe_url`, `radarr_url` and `sonarr_url`.
- `GET /api/network/mode` masks the password in `gluetun_url`.
