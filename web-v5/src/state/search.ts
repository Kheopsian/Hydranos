import { batch, signal } from "@preact/signals";
import type { TorrentPage } from "../api/types";

/** Rows shown for each engine role; the rest is a press away. */
export const FOUND = 5;
/** One letter matches most of a library. */
const SHORTEST = 2;
/** The daemon walks the whole library for a search: wait for the typing to pause. */
const PAUSE_MS = 250;

export interface Found {
  /** What was searched, which the box may have moved on from. */
  text: string;
  race: TorrentPage;
  hoard: TorrentPage;
}
type Ask = (role: "race" | "hoard", query: URLSearchParams) => Promise<TorrentPage>;

/** Search every torrent as the user types. One search at a time, the last text wins. */
export function torrentSearch(ask: Ask) {
  const text = signal("");
  const found = signal<Found | null>(null);
  const failed = signal(false);
  let timer: ReturnType<typeof setTimeout> | undefined;
  let busy = false;

  const wanted = () => {
    const now = text.value.trim();
    return now.length < SHORTEST ? "" : now;
  };

  const run = async () => {
    const search = wanted();
    if (busy || !search) return;
    busy = true;
    const query = new URLSearchParams({
      search,
      limit: String(FOUND),
      sort: "added_time",
      order: "desc",
    });
    try {
      const [race, hoard] = await Promise.all([ask("race", query), ask("hoard", query)]);
      if (wanted() === search)
        batch(() => {
          found.value = { text: search, race, hoard };
          failed.value = false;
        });
    } catch {
      if (wanted() === search) failed.value = true;
    } finally {
      busy = false;
    }
    if (wanted() !== search) void run();
  };

  return {
    text,
    /** Null until there is something to show. Kept while the next text is searched. */
    found,
    failed,
    type(next: string) {
      const before = wanted();
      text.value = next;
      if (wanted() === before) return;
      clearTimeout(timer);
      failed.value = false;
      if (wanted()) timer = setTimeout(run, PAUSE_MS);
      else found.value = null;
    },
  };
}
