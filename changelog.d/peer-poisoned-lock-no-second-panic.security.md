- A panic in one task holding the piece picker or the store no longer turns the
  next lock into a second panic: a session's cleanup on drop goes through a
  poisoned picker lock, and the store's lock keeps answering (its unfinished
  transaction is rolled back). The health probe still reports the poison.
