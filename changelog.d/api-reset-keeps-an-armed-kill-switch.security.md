- Resetting the settings on an install whose kill switch was armed now writes
  `[daemon] kill_switch = true` into the reset file, so the daemon's own
  requests stay off the network instead of falling back to the default route
  when the network mode returns to direct. The answer of the reset says so. An
  install in direct mode with the switch off is reset exactly as before.
