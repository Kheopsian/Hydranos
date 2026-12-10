- `hydranos reset-password` and `hash-password` took the password only as an
  argument, where other users of the machine and the shell history can read it.
  With `-`, or no password, they now ask for it or read it from standard input;
  passing it as an argument still works.
