- The DHT routing table keeps one node per IP address, and drops a node that
  answers under another id than the one it was listed with (it is also no longer
  offered an announce). Each DHT query to a node found by a lookup is now sent
  once instead of twice.
