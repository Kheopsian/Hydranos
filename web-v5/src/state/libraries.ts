import { api } from "../api/client";
import { onFrame, status } from "../api/stream";
import type { Role, TorrentPage, TorrentStats } from "../api/types";
import { torrentList } from "./list";
import { torrentPicks } from "./selection";

interface Frame {
  mode: string;
}

/** The torrents of a role, whatever engine has them. Kept between visits, so a page opens on what it last showed. */
function library(role: Role) {
  const list = torrentList((query) => api<TorrentPage>(`/api/${role}/page?${query}`));
  return {
    role,
    list,
    picks: torrentPicks(list, role),
    /** Follow its engines while the page is open. Returns the way to stop. */
    watch(): () => void {
      const changed = ({ mode }: Frame) => {
        if (mode === role) list.changed();
      };
      const stops = [
        list.watch(),
        onFrame("library_changed", changed),
        onFrame("torrent_removed", changed),
        onFrame<Frame & { torrents: TorrentStats[] }>("stats_snapshot", ({ mode, torrents }) => {
          if (mode !== role) return;
          // The frame names the role, not the engine, and two engines of a role
          // can hold the same torrent. With several, the figures come with the page.
          const engines = status.value?.engines.filter((e) => e.role === role) ?? [];
          const [only] = engines;
          if (only && engines.length === 1) list.apply(`local-${only.id}`, torrents);
        }),
      ];
      return () => {
        for (const stop of stops) stop();
      };
    },
  };
}
export type Library = ReturnType<typeof library>;

export const libraries: Readonly<Record<Role, Library>> = { race: library("race"), hoard: library("hoard") };
