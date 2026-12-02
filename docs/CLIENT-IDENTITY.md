# Optional client identity

Hydranos uses its native identity unless the operator explicitly sets
`HYDRANOS_CLIENT_IDENTITY`. This is a startup-only environment variable,
not an automatic response to tracker rejection.

```yaml
services:
  hydranos:
    environment:
      HYDRANOS_CLIENT_IDENTITY: qBittorrent/5.2.2
```

Recreate the container after changing its environment. This example produces
the peer-id prefix `-qB5220-` and `qBittorrent/5.2.2` as the HTTP User-Agent
and BEP 10 version string. The suffix of the peer id remains randomly generated
and stable for the engine session. Trackers (HTTP and UDP), inbound/outbound
peer handshakes and extended handshakes therefore share the same selection.
The shared User-Agent also applies to the client's other HTTP requests.
The application UI and release version still identify the real Hydranos build.

The setting applies to **all engines and torrents in this process**. There is
no per-tracker override and no live switch. Stop gracefully before changing
identity so existing tracker sessions can receive their `stopped` announces.
Remote agents are separate processes: configure their environment separately.

Unset the variable, or use `native`, to restore Hydranos identity at the next
start. An empty value is also native. The only other accepted form is
`qBittorrent/X.Y.Z`, with three single decimal digits (stable releases only).
Malformed values fail startup before any listener or engine starts. Raw
peer ids, arbitrary headers and the old `[announce_clients]` configuration
are not accepted. Existing legacy migration behavior is unchanged.

This changes identification, not the underlying BitTorrent implementation.
It does not guarantee tracker acceptance. Impersonation may violate a private
tracker's rules and expose the account to sanctions; requesting approval for
Hydranos or using an approved client remains the reliable option. A warning
in the startup logs makes an active override visible.
