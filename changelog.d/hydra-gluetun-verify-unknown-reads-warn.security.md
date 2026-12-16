- An unknown `[daemon] gluetun_verify` value is now read as `warn` instead of
  `off`: the exit is compared with gluetun's tunnel and said, never blocked.
  With `off`, the kill-switch line for an engine inside gluetun's network says
  the coverage is not verified.
