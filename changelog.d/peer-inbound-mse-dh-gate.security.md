- Inbound MSE handshakes now share a global limit (twice the number of cores)
  on concurrent Diffie-Hellman computations; beyond it they wait within the
  handshake deadline instead of computing. No handshake is refused for it.
