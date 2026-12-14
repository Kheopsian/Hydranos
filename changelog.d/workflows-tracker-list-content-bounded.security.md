- A tracker list fetched by the "add trackers" workflow action from a public host
  can no longer add trackers at URLs that name `localhost` or a private network address (written in full, short or as one number; a DNS name is not resolved), and no
  list adds more than 8 URLs for the same host. A list hosted on your own
  network can still name local trackers.
