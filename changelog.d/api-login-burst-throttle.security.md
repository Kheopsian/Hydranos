- Many wrong passwords sent at the same moment were all checked before the
  failed-login block could apply. One address now has its logins checked one at
  a time, so a burst gets the same five tries as any other.
