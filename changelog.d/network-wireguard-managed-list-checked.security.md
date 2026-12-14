- The WireGuard tunnels to remove are read from `wireguard/managed.list`, and
  any routing table written there had its rules deleted. A line naming a table
  or a device Hydranos does not create is now ignored, with a warning.
