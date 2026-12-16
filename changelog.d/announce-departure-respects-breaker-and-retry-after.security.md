- Removing many started torrents at once could send a burst of `stopped`
  announces to a tracker that was down or had asked us to wait. A departure now
  skips a tracker the engine's circuit breaker has set aside or that is still
  under its `Retry-After`, sends at most 8 at a time to one tracker, and never
  waits past the stop budget. Departures of I2P engines have a pool of their
  own, so their long waits no longer hold up the others.
