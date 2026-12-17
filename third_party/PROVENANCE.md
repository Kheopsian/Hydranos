# Vendored crates: provenance

Both crates are published on crates.io and substituted here through
`[patch.crates-io]` in `typhon-engine/Cargo.toml`. `Cargo.toml.orig` in each
directory is the upstream manifest, untouched. Every local change is listed
below; anything a diff shows beyond this list is not ours.

## librqbit-dht 5.3.1

- Upstream: https://static.crates.io/crates/librqbit-dht/librqbit-dht-5.3.1.crate
- sha256 of the .crate: `c7cc129194337771a86b0399956c4d9bf1cd97c5f24d14a50be38e170f76a54b`
- `Cargo.toml`, `Cargo.lock`: `windows-sys` 0.59 under `cfg(windows)`, and its line in the lock.
- `src/bprotocol.rs`: a KRPC datagram nested deeper than 100 levels is refused before decoding.
- `src/dht.rs`: the queue of nodes to contact is bounded (1024); a node is dropped when it is full.
- `src/dht.rs`: at most 256 `get_peers` requests in flight.
- `src/dht.rs`: per-request tracing spans at debug level instead of error.
- `src/dht.rs`: the UDP reader skips `ConnectionReset` instead of stopping (Windows, error 10054).
- `src/dht.rs`: `SIO_UDP_CONNRESET` off on the DHT socket (Windows).
- `src/dht.rs`: `DhtConfig::bind_device` pins the socket with `SO_BINDTODEVICE`, and fails where that is not supported.
- `src/dht.rs`: the node id is 20 random bytes (no client prefix), and the transaction id counter starts at a random value instead of 0.
- `src/routing_table.rs`, `src/dht.rs`: the routing table keeps one non-bad node per IP address; a node that answers a find_node or a ping under another id than the one it was listed with is removed, and gets no announce after a get_peers.
- `src/dht.rs`: a query to a node found by a lookup is sent once (it was sent twice, the first answer unused).
- `src/peer_store.rs`: announced peers expire after 30 minutes (`garbage_collect_peers` is implemented, it was `todo!()`), one info-hash keeps at most 100 (the oldest makes room), and a `get_peers` reply carries at most the 50 most recent.
- `src/scrape.rs` (new), `src/bprotocol.rs`, `src/dht.rs`, `src/lib.rs`: BEP 33 scrape. `get_peers` carries an optional `scrape`, a response the optional `BFsd` / `BFpe` filters; `DhtState::get_peers_scrape` runs the usual search and, apart from it, asks the eight closest answering nodes for filters (at most every 10 minutes per search, 60 a minute per node, only when the caller says the swarm needs it) and reports the estimate to a callback. The search's own requests never carry `scrape`; an incoming `scrape` that is not an integer 0-255 reads as absent.
- `src/dht.rs`: the queries we are sent are answered at most 30 in a burst then 10 a second per source IP (a token bucket, at most 4096 sources kept, the idlest dropped first); beyond that the query gets no reply. Our own requests are not limited.
- `src/dht.rs`: an address another node lists in `nodes` or `values` is neither queried nor reported when its port is 0, or it is multicast, broadcast, `0.0.0.0/8` or `240.0.0.0/4`; the local machine and private networks (loopback, RFC 1918, link local, 100.64.0.0/10) only when the node that listed it is on one too. The BEP 42 tie between node id and IP is not enforced.
- `src/dht.rs`: BEP 33 requests use independent wakeups and merge the filters in arrival order.

## librqbit-dualstack-sockets 0.7.0

- Upstream: https://static.crates.io/crates/librqbit-dualstack-sockets/librqbit-dualstack-sockets-0.7.0.crate
- sha256 of the .crate: `f7189f1ff66ca75055137a38b062ba7df9691d071b7172e5090997c62eb4b4de`
- `Cargo.toml`: `windows-sys` 0.59 under `cfg(windows)`, `Win32_System_IO` included.
- `src/socket.rs`: `SIO_UDP_CONNRESET` off on new UDP sockets (Windows).

## Checking it

From the repository root:

```sh
mkdir -p /tmp/prov && for p in librqbit-dht-5.3.1 librqbit-dualstack-sockets-0.7.0; do
  curl -fsSL "https://static.crates.io/crates/${p%-*}/$p.crate" -o "/tmp/prov/$p.crate"
  sha256sum "/tmp/prov/$p.crate" && tar xzf "/tmp/prov/$p.crate" -C /tmp/prov
  diff -ru -x target -x .git "/tmp/prov/$p" "third_party/${p%-*}"
done
```

A change to either crate updates this file in the same commit. CI checks it
(`.github/scripts/vendored_guard.py`, job `vendored`): the `.crate` must have the
sha256 above, a file that differs from it must be listed here, and the files
that differ are pinned by content in `third_party/vendored.sha256`
(`python3 .github/scripts/vendored_guard.py --update` rewrites it after a
deliberate patch). The commands above are the same check by hand.
