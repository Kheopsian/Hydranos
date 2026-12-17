- `tracker_refuse_internal` now defaults to `true` (it was `false`): no
  announce, scrape or magnet lookup goes to a tracker whose URL writes a
  loopback, private or link-local address (or `localhost`). If a tracker of
  yours is on your LAN, set `tracker_refuse_internal = false`.
