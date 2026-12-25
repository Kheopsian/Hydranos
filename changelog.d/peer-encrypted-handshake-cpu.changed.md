- **An encrypted peer connection costs less than half the CPU it did to
  open.** The padding of the handshake is read in a few reads instead of one
  per byte, and its two key calculations run where they are needed, on
  arithmetic written for the one size they use.
