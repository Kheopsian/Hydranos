- An `http://` RSS feed URL or article link that carries a key now follows
  `announce_cleartext_passkey` like a tracker's announce URL: `refuse` skips it
  with an error, `warn` (the default) logs one line per host and fetches as
  before, `allow` is silent.
