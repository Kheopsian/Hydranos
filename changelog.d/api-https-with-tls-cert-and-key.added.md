- New `[daemon] tls_cert` and `tls_key` (paths of a PEM certificate chain and a
  PEM private key): when both are set the API answers https on its port, so the
  key, the password and the session cookie no longer cross the network in clear.
  Absent, the API stays plain http, with the same start-up warning as before.
  A path that cannot be read, a certificate without its key or a key that is not
  the certificate's stops the daemon at start with the reason, instead of
  serving http. With https on, a client that still calls `http://` on that port
  gets no answer.
