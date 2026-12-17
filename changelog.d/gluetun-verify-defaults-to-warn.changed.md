- `[daemon] gluetun_verify` now defaults to `warn` (it was `off`): in gluetun
  mode the exit address is compared with gluetun's tunnel at startup and a
  mismatch is said in the log and on the Network tab, nothing is blocked. To
  keep the old behaviour, set `gluetun_verify = "off"`; to keep engines off the
  network on a mismatch, set `"block"`.
