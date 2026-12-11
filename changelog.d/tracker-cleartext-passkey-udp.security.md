- `announce_cleartext_passkey` now covers `udp://` trackers, which send the
  announce URL's path unencrypted too: with `refuse`, a UDP tracker whose URL
  carries a passkey, or would receive your configured one, is no longer
  contacted. The default `warn` logs it.
