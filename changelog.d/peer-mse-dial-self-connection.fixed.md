- An encrypted outgoing connection now refuses a reply that carries our own
  peer id or another info hash, as the plaintext one already did. A tracker
  handing us our own address could otherwise connect an engine to itself.
