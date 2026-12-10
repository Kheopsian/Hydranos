# Web UI notes

What the pages do not say by themselves.

## Adding torrents from the browser

Drop one or more `.torrent` files anywhere on the page, or use **Add Torrent**.
Dropping opens the form with a preview; nothing is uploaded until you press
**Add Torrent**.

- **Destination engine.** *From category* follows the category's placement,
  including its targets, spread and remote nodes. Choosing a local engine
  overrides it for every torrent in the form: files, server paths and magnets.
  Remote nodes are not in this list.
- **Destination folder.** With a category, leave it empty to use the category's
  folder, or each destination node's own. A path typed there overrides both.
  Without a category a folder is required; choosing an engine does not choose
  one.

## Trackers: "presence unconfirmed"

The announce succeeded, but the peer list the tracker returned does not include
you. This is not an error: trackers may leave out the peer that is asking.

## The exit-IP panel

The exit-IP badge opens a panel with one row per engine: the way out it is
configured to use (VPN, proxy, interface or direct route) beside the IPv4 and
IPv6 addresses measured.

The path is what the configuration says. A measured address proves neither that
peers can connect in nor that nothing leaks: `POST /api/network/check` is the
leak test, and `GET /api/port-forward` says whether peers get in (see
[`API.md`](API.md)).
