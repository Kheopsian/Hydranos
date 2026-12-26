- Each address family of a dual-stack announce keeps its own schedule: its own
  events, interval, `min interval`, `retry in` and `Retry-After`. Both families
  used to share one, so the IPv6 half came back at the IPv4 pace. A family the
  tracker has not registered (no AAAA record, no IPv6 route) is never sent
  alone: it goes with the other one, at its time, even when that one was told
  to wait before it could register.
- A 429 on one address family is kept on that family when the other answered,
  instead of being dropped with no wait, and the scheduler slows down for that
  tracker.
- A `completed` a tracker refused is no longer sent again before the wait it asked
  for (`retry in`, `Retry-After`) has passed.
