#!/bin/sh
# rTorrent keeps a lock in its session directory. After a SIGKILL (run.py's
# kill -9 restart) the lock is left behind and rTorrent refuses to start with
# "Could not lock session directory". This container is the only rTorrent in
# its namespace, so a lock found here is stale: clear it, then start.
rm -f /config/session/rtorrent.lock
exec su-exec rt rtorrent -o import=/etc/rtorrent/rtorrent.rc "$@"
