import { batch, computed, signal } from "@preact/signals";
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
  /** The typing paused while the daemon was answering. */
  let due = false;

  const wanted = () => {
    const now = text.value.trim();
    // The daemon drops signs, and would match everything.
    return now.replace(/[^\p{L}\p{N}]/gu, "").length < SHORTEST ? "" : now;
  };

  const run = async () => {
    const search = wanted();
    if (busy) {
      due = true;
      return;
    }
    if (!search) return;
    busy = true;
    due = false;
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
      if (wanted() === search)
        batch(() => {
          found.value = null;
          failed.value = true;
        });
    } finally {
      busy = false;
    }
    if (due && wanted() !== search) void run();
  };

  return {
    text,
    /** Null until there is something to show. Kept while the next text is searched. */
    found,
    failed,
    /** Neither an answer nor a failure yet for the text in the box. */
    waiting: computed(() => wanted() !== "" && !failed.value && found.value?.text !== wanted()),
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
