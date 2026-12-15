# I2P engines

Hydranos can dedicate a Race or Hoard engine to I2P through an external SAM 3.1 router. Support remains experimental. Dedicated engines preserve network separation across restarts, require a restart to apply SAM changes, and leave standard-engine behavior unchanged. Conventional engines are served first at shutdown.

An I2P engine only sends tracker announces and scrapes through a live SAM session. If its proxy is missing or disconnected, the engine skips these requests without falling back to a direct connection or an environment proxy.

## Setup

In "Nodes" > "Add engine", select Race or Hoard and "I2P only (SAM, experimental)". Enter the numeric SAM address, such as `127.0.0.1:7656`, then restart Hydranos. The engine port remains a unique configuration identifier; this engine opens no BitTorrent TCP/UDP listener on the host.

Enable SAM on an existing, reachable I2P router. Inside a container, `127.0.0.1` refers to that container; use the router's reachable private IP if it runs elsewhere. SAM traffic is unencrypted on the local network and must not be exposed to the Internet. Public or invalid SAM endpoints block the engine when the kill switch is armed; with it disarmed, the report marks the endpoint as uncovered. Loopback and private/link-local endpoints are considered local; trust and secure that network because I2P does not encrypt the application-to-router SAM connection. This implementation uses SAM without authentication or TLS. A silent TCP/SAM handshake times out after five seconds; creating a session with a responsive router may still take up to 90 seconds. Engine startups remain sequential.

Example with two dedicated engines:

```toml
[[engine]]
name = "i2p-race"
role = "race"
[engine.session]
listen_port = 16473
i2p_sam = "127.0.0.1:7656"

[[engine]]
name = "i2p-hoard"
role = "hoard"
[engine.session]
listen_port = 16474
i2p_sam = "127.0.0.1:7656"
```

Explicitly select the I2P engine when adding a `.torrent`, or assign it through an explicit category target. Otherwise normal engine selection applies: the default engine does not become I2P. I2P magnets are unsupported and refused before discovery; provide a `.torrent` file. To graduate Race to Hoard, select a destination category assigned to an I2P Hoard engine. Local copies, moves and graduations between I2P and conventional engines are refused. If an engine changes network while a graduation is interrupted, the carried resume record and files are restored to the source rather than leaving the torrent in neither engine. The race drain marks such graduation targets as stuck before computing reclaimable space, so an impossible move cannot justify deleting other torrents.

## Networking and isolation

Each engine maintains one SAM session and transient destination shared by announces and inbound/outbound peer connections. Race and Hoard can share a router while retaining separate sessions. Keep the engine count low: every session consumes router tunnels.

- HTTP/HTTPS announces target `.i2p` hosts only, including `.b32.i2p`. The `ip=` parameter contains the engine's full public destination, never the host IP. I2P names are not sent to the host DNS resolver.
- Compact peer lists contain 32-byte destination hashes. Noncompact lists may contain Base64 destinations with or without `.i2p`. Peer ports are ignored, as required by I2P BitTorrent.
- Conventional DHT, PEX, LAN discovery, uTP, UDP trackers, webseeds, PROXY v2 relays and port forwarding are disabled for these engines even if enabled in the Race/Hoard profile. Inherited VPN/proxy settings do not replace SAM.
- UPnP/NAT-PMP requests to the home router are refused, including with `auto_port_forward` enabled.
- Internet exit-IP probes and both engine probes in the network check are skipped. iperf3 speedtests are refused for I2P engines before starting a process. Engine and configuration views report SAM and session state. The daemon's own traffic remains governed by its separate configuration.
- Startup errors leave the engine offline. Losing the SAM control connection closes its streams and blocks new announces/connections. Restart Hydranos after the router and SAM are available; no direct reconnection is attempted.
- A name lookup timeout fails that request without closing the session or existing peer streams. Lookups are serialized on the session's control connection. A late reply is drained before the next request, preserving message framing; queued callers have their own bounded deadlines. An unresponsive lookup can therefore delay other uncached names, while existing streams and full destinations remain usable.

Two authenticated loopback-only SOCKS adapters let the HTTP and BitTorrent stacks share the same SAM session: one reserves 16 pending handshake slots for trackers, while the other limits peers to 112. Stalled peer handshakes cannot exhaust tracker admission. Both release permits once a stream is established; established streams do not consume pending slots. Transient listener accept errors are retried with a cancellable backoff rather than leaving a connected SAM session with a dead adapter. Internal `fd...` addresses are peer handles, never IPv6 destinations to dial. Other engines retain their own routes.

## Current limitations

There is no mixed I2P/Internet mode, I2P DHT, `i2p_pex`, I2P UDP tracker support or persistent destination across restarts. Trackerless links cannot discover peers. MSE/RC4 and the optional BEP 6 "allowed fast" extension are disabled on I2P; I2P provides transport encryption. Tracker hostnames containing a full Base64 destination are unsupported; use their `.i2p` or `.b32.i2p` names.

Daemon traffic follows its configured egress. I2P engines cannot be used as Internet egress. RSS targeting an I2P engine and cross-node transfers involving I2P are unsupported and refused; add a `.torrent` directly to an I2P engine. Node handoff, including between standard engines, now requires a successful authenticated `GET /api/engines` on the destination before sending torrent metadata; an unavailable or invalid engine list refuses the handoff.

References: [SAM v3](https://i2p.net/en/docs/api/samv3/) and [BitTorrent over I2P](https://i2p.net/en/docs/applications/bittorrent/).

## Network boundary

Standard engines store the original `.torrent` bytes unchanged, including unusable trackers. Bad trackers are skipped when announcing rather than refusing the whole add. Direct standard announces and scrapes refuse `.i2p` before DNS; a configured conventional proxy may still resolve these names, preserving existing proxy setups. With an I2P engine present, admission checks loaded copies, durable catalogue owners and pending magnets; rows belonging to removed engines do not imply a different network. A poison-tolerant lock per hash prevents concurrent cross-network adds without making unrelated hashes wait for filesystem work. An explicit missing engine is refused when I2P engines exist; standard-only installations retain the historical Race/Hoard fallback and store adds while the kill switch or Gluetun keeps an engine waiting. Spreading without targets stays on standard engines, and explicit targets cannot mix networks.

Each engine records its network family in `<config_dir>/<engine>/swarm-network` through a temporary file and rename; reads trim whitespace. Removing SAM or changing the family keeps the engine offline. An unreadable marker blocks I2P but does not block a standard engine. A missing or empty marker is initialized; failure to write it blocks I2P but leaves a standard engine usable. An unrelated invalid override cannot discard SAM. To deliberately change networks, stop the daemon, empty the engine catalogue, back up its configuration and state, and explicitly remove its marker. Never reset the marker while the engine retains torrents.

The 16 tracker and 112 peer admission slots are separate. Saturated admission waits on the bounded listener backlog instead of producing local refusals counted as remote failures; waits remain cancellable. I2P scrapes have a 210-second timeout. Background `stopped` announcements allow 240 seconds per tracker rather than the standard 20-second overall budget. Incoming and outgoing I2P extension handshakes advertise the virtual port 6881, never the configured Internet port. Full Base64 and b32 peer destinations share one handle, and synthetic `fd..` handles are subject to the per-source cap only on `PeerTransport::I2p`. Ordinary TCP/uTP sources in Docker IPv6 ULA ranges keep their shared-source exemption. A lost SAM session degrades health and the engine is reported offline.

Adding, changing or removing `i2p_sam` requires a restart. Saving it does not switch a running engine's encryption policy: a standard engine retains its configured MSE policy until restart, while a running I2P engine keeps MSE disabled.

During shutdown, conventional departures are queued before I2P so slow I2P requests cannot take all workers before standard engines get their turn. I2P skips the port-based tracker self-check because all virtual peer ports are 6881. A failed magnet is kept for display and retry but does not reserve its hash against a torrent on another network.
