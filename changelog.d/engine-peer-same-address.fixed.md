- A second connection from the same address and port now closes one of the two,
  instead of leaving a hidden connection that held a slot but was missing from
  the peer list.
