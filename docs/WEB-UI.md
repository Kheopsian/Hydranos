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

## Finding torrents and tracker errors

Click **Uploaded** in Race or Hoard to sort by cumulative bytes sent.
In Hoard, select **Include files** to search original and renamed file paths.
This is off by default to avoid scanning large file lists on every refresh.
With it enabled, a search like `films favourites mkv` can match a category, a tag
and a file name on the same torrent. Click a filter heading to fold it.
A dot marks a group with active filters. The browser remembers each fold.

Click the red count (**Action needed**) or the amber count (**Connection**)
beside Trackers to show only the affected hosts. Hover over a count for details.
A host in both groups counts once under **Action needed**.
Click **All trackers** to reset. Open an error breakdown and select **Show
the torrents** to filter Hoard by engine, tracker and current error classes.
An error from the last hour may have cleared, and a failed address check
can affect the tracker without any torrent currently reporting an error.

## Trackers: "presence unconfirmed"

The tracker's peer list did not confirm your address: it was not in the list, or
the check could not tell. This is not an error by itself: trackers may leave out
the peer that is asking.

## The exit-IP panel

The exit-IP badge opens a panel with one row per engine: the way out it is
configured to use (VPN, proxy, interface or direct route) beside the IPv4 and
IPv6 addresses measured.

The path is what the configuration says. A measured address proves neither that
peers can connect in nor that nothing leaks: `POST /api/network/check` is the
leak test, and `GET /api/port-forward` says whether peers get in (see
[`API.md`](API.md)).

## Hoard storage volumes

The Hoard tab shows up to three physical volumes beside the engine buttons, or
one on mobile. Unavailable volumes come first, then the least free space;
usage from 90% is highlighted. The +N button expands the remaining volumes.
Volumes used only by race categories are omitted. Incognito mode hides paths.
Measurements refresh every 30 seconds while Hoard is open, without scanning
the torrent catalogue.

To add a disk, mount it and register its path in `download_roots`. The figures
cover the whole filesystem, independently of drain quotas. ZFS datasets and
btrfs subvolumes appear as separate volumes. Uncreated category folders are
skipped; missing configured roots remain unavailable. If an unmounted disk
leaves an existing empty mountpoint, its figures describe the parent filesystem.
Keep data disks mounted while using these paths. See
[`GET /api/storage/volumes`](API.md#physical-storage-volumes) for probe limits
and the shared cache.

## Default add folder

Choose an engine in Add Torrent, enter its usual folder as seen inside the container, then use "Set as default for {engine}". The setting is shared by browsers and survives a restart. "Clear {engine} default" removes it. No existing torrent is moved.

Leaving the folder empty uses the category's folder first. Without a category, the selected engine's configured default is displayed and sent on submission. A manually entered folder takes priority. Switching engines updates the displayed default while preserving a manual entry. The same rules apply to dropped files, single or bulk uploads, server paths and magnets. If no default exists, a folder or category remains required.

The default-folder actions are hidden until an engine is selected, and both buttons and the default-folder hint name that engine. The engine list refreshes automatically whenever Add Torrent opens; there is no separate refresh button.
