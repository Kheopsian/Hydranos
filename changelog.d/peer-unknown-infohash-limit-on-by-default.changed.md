- `max_unknown_infohash_per_ip` now defaults to 20 (it was 0, no limit): a
  source that names more than 20 info_hashes we do not have in a minute is
  ignored for ten minutes. A config that sets the key keeps its value; set it to
  0 to turn the limit off.
