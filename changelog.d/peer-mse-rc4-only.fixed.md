- The encrypted (MSE) handshake now offers and accepts RC4 only. A peer that
  answered with the plaintext method, or with a method that was never offered,
  used to leave a connection that the engine still wrapped in RC4 on its side;
  the handshake is now refused with a clear error, on both the dialled and the
  incoming side.
