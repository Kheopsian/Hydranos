- Removing many started torrents at once sent every `stopped` announce to the
  trackers at the same moment. At most 16 are now in flight at a time, the
  others wait their turn, and each one is still sent.
