- `tracker_refuse_internal` (default `false`, nothing changes): when `true`, no
  announce, scrape or magnet lookup goes to a tracker whose URL writes a
  loopback, private or link-local address. A public torrent that announces to
  such an address is logged once, whatever the setting.
