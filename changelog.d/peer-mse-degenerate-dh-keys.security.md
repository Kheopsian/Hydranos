- An encrypted (MSE) handshake is now dropped when the peer's Diffie-Hellman
  public key is 0, 1, p-1 or not below p. Such a key made the shared secret
  predictable, so the stream could be read by someone on the path.
