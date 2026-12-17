- A node enrolled with `install.sh` now answers over `https://` with a certificate
  it makes for itself (ten years; the key stays readable by its owner alone; the
  script needs `openssl` and stops with what to do when it is missing) and
  registers with the SHA-256 fingerprint of that certificate. The controller
  keeps the fingerprint with the node and calls it with that certificate and no
  other: no public certificate and no other self-signed one is accepted. The
  Nodes page and `GET /api/nodes` show the fingerprint. A fleet node on a plain
  LAN is therefore no longer refused, and nothing has to be configured. A node
  enrolled over `https://` with a fingerprint is never moved back to `http://`,
  and an `https://` node cannot register without a fingerprint.
- The first contact can be in clear: when `--register-to` is `http://`, the
  fingerprint the script sends is readable and replaceable by a machine on the
  path. The script prints the fingerprint it sends and says so; compare it with
  the one the Nodes page shows for the node. An `https://` `--register-to`
  avoids the doubt.
- A node that changes its certificate is called again by declaring the new
  fingerprint through the API (`PATCH /api/nodes/<name>`
  with `{"fingerprint": "<new>"}`, which needs the API key; it is checked against
  the node before it is saved). A node already declared over `https://` with a
  public certificate and no fingerprint is called as before; one declared over
  `http://` follows the cleartext rule (refused outside loopback, the managed
  WireGuard networks and `node_trusted_networks`). Re-running `install.sh` on an
  existing node adds the certificate to its config and restarts it; then
  declare its `https://` address and fingerprint on the controller (the same
  `PATCH`, with `url` and `fingerprint`).
