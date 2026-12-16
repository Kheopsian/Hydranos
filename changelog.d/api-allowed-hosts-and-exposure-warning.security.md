- New opt-in setting `[daemon] allowed_hosts`. When it is set, a request whose
  `Host` is not listed, not an IP address, not `localhost` and not the host of
  `public_url` is refused with 403. Absent, nothing changes. A single warning
  is now logged at start when the API listens beyond this machine over plain
  HTTP while `/metrics` or the detail of `/health` answer without a key.
