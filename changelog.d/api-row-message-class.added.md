- Torrent rows have `tracker_message_class`: the class of the last tracker
  message, as the `error_class` filter counts it. A torrent that one tracker
  does not know was counted as dead in the filters while its row said nothing.
