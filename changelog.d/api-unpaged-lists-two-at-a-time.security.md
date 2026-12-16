- The list routes called without a `limit` build the whole list in memory, and
  several at once could multiply that. Two such requests are now built at a
  time; the others wait their turn and are all answered. A request with a
  `limit` is not held.
