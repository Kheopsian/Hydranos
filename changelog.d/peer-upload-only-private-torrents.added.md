- A private torrent set to seed only, and still incomplete, now tells its peers
  it is a partial seed (BEP 21 `upload_only`), as public ones already did. Its
  extension handshake carries that and nothing else: no PEX, no hole punching,
  no metadata. Every other private torrent still sends no extension handshake.
