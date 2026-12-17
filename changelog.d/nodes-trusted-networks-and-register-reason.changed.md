- New `[daemon] node_trusted_networks` (a list of addresses or CIDR ranges, empty
  by default): a fleet node declared over plain `http://` on one of these
  networks is no longer refused, for a WireGuard or Tailscale network you run
  yourself or a LAN you control. A value that is not an address or a CIDR stops
  the daemon at start and names the setting. The refusal message now says so.
- A node that enrols itself (`install.sh`) over plain `http://` outside loopback,
  the WireGuard networks Hydranos manages and `node_trusted_networks` is now
  refused by the controller with the reason, before the enrolment token is
  spent, and the script shows that reason and exits with an error instead of
  saying the node is in the fleet. Run the same command again once the address
  is fixed.
