- The API now answers only under a `Host` it knows: an IP address, `localhost`,
  a name without a dot (a container name such as `hydra-go`), a name ending in
  `.local`, `.lan`, `.home.arpa` or `.internal`, the host of `public_url` and the
  names in `[daemon] allowed_hosts`. Any other name, on every route including the
  qBittorrent shim, gets a 403 that says which name to add. If you reach Hydranos
  by a public domain name, put it in `allowed_hosts` (or in `public_url`).
