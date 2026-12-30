import { api } from "../api/client";
import { onFrame, status } from "../api/stream";
import type { TorrentPage, TorrentStats } from "../api/types";
import { torrentList } from "./list";
import { torrentPicks } from "./selection";

/** Kept between visits, so the page opens on what it last showed. */
export const hoard = torrentList((query) => api<TorrentPage>(`/api/hoard/page?${query}`));
export const hoardPicks = torrentPicks(hoard, "hoard");

interface Frame {
  mode: string;
}

/** Follow the hoard engines while the page is open. Returns the way to stop. */
export function watchHoard(): () => void {
  const changed = ({ mode }: Frame) => {
    if (mode === "hoard") hoard.changed();
  };
  const stops = [
    hoard.watch(),
    onFrame("library_changed", changed),
    onFrame("torrent_removed", changed),
    onFrame<Frame & { torrents: TorrentStats[] }>("stats_snapshot", ({ mode, torrents }) => {
      if (mode !== "hoard") return;
      // The frame names the role, not the engine, and two hoard engines can
      // hold the same torrent. With several, the figures come with the page.
      const engines = status.value?.engines.filter((e) => e.role === "hoard") ?? [];
      const [only] = engines;
      if (only && engines.length === 1) hoard.apply(`local-${only.id}`, torrents);
    }),
  ];
  return () => {
    for (const stop of stops) stop();
  };
}
