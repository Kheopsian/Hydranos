- The DHT peer store now forgets peers that have not announced for 30 minutes,
  keeps at most 100 peers per info hash (the oldest makes room) and answers a
  `get_peers` with at most the 50 most recent. It used to keep announced peers
  for good and answer with all of them.
