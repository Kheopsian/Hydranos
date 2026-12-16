- The qBittorrent session cookie now carries `Secure` when the login arrived
  over https (a proxy sending `X-Forwarded-Proto: https`, or a request to the
  host of an https `[daemon] public_url`); plain-HTTP logins are unchanged. A
  session now also ends seven days after it was created, however often it is
  used, on top of the idle hour; a client logs in again.
