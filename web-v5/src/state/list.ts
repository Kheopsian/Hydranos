import { batch, signal } from "@preact/signals";
import type { Facets, Torrent, TorrentPage, TorrentStats } from "../api/types";
import { asQuery, type Filters } from "./filters";

export const SORTS = [
  "added_time",
  "name",
  "total_size",
  "tracker_host",
  "category",
  "num_peers",
  "upload_rate",
  "ratio",
  "progress",
  "download_rate",
  "total_upload",
  "total_download",
  "completed_time",
  "seeding_time",
  "link_count",
  "external_links",
] as const;
export type SortKey = (typeof SORTS)[number];
export interface Sort {
  key: SortKey;
  ascending: boolean;
}

/**
 * How far down a list goes. With several engines or nodes, the daemon merges
 * their first rows, and each of them gives 5,000 at most: past that, rows would
 * silently be missing.
 */
export const REACH = 5000;
/** Rows held at once: what is on screen, and some on both sides. */
export const SPAN = 200;

/** Orders that follow figures which move all the time. */
const MOVING: readonly SortKey[] = ["num_peers", "upload_rate", "ratio", "progress", "download_rate"];
const REFRESH_MS = 20_000;
/** For an order that moves, and after a failure. */
const REFRESH_SOON_MS = 5_000;
/** The daemon walks the whole library for a page: a burst of adds asks once. */
const CHANGED_MS = 2_000;

/** Where the held rows should start for `first` to `last` to be on screen. */
export function spanFor(first: number, last: number): number {
  const start = Math.round(((first + last) / 2 - SPAN / 2) / 50) * 50;
  return Math.min(Math.max(0, start), REACH - SPAN);
}

const ERROR = 4;
const STATES: Record<number, string> = { 1: "checking_files", 2: "downloading", 3: "seeding" };

/**
 * A row after a `stats_snapshot`. The engine's status is coarser than the
 * row's state: it says "halted" for stopped and queued alike, and "downloading"
 * for a torrent that only seeds. Those keep what the page said.
 */
export function moved(row: Torrent, now: TorrentStats): Torrent {
  let state = STATES[now.status] ?? row.state;
  if (now.checking_progress !== null || now.check_queued) state = "checking_files";
  else if (row.state === "seed_only" && now.status >= 2) state = row.state;
  return {
    ...row,
    state,
    torrent_error: now.status === ERROR,
    files_absent: row.files_absent && !(now.status in STATES),
    upload_rate: now.upload_rate,
    download_rate: now.download_rate,
    num_peers: now.peers_connected,
    progress: now.progress,
    checking_progress: now.checking_progress,
    check_queued: now.check_queued,
  };
}

/** The engine halted a torrent the row shows at work: only a page says how. */
const halted = (row: Torrent, now: TorrentStats) =>
  !(now.status in STATES) &&
  now.checking_progress === null &&
  !now.check_queued &&
  (row.state === "error"
    ? now.status !== ERROR
    : row.state === "seed_only" || Object.values(STATES).includes(row.state));

type Ask = (query: URLSearchParams) => Promise<TorrentPage>;

/**
 * A list the daemon sorts and pages. It holds the rows around what is on
 * screen, and asks again as the screen moves, as time passes, and when the
 * library changes. One request at a time.
 *
 * `kept` are filters it starts with. A `brief` one is read often, without the
 * figures of the filters.
 */
export function torrentList(ask: Ask, { kept = [], brief = false }: { kept?: Filters; brief?: boolean } = {}) {
  const sort = signal<Sort>({ key: "added_time", ascending: false });
  const filters = signal<Filters>(kept);
  const facets = signal<Facets | null>(null);
  /** The first facets of this visit without a filter: they order the filters. */
  const whole = signal<Facets | null>(null);
  let settled = false;
  const rows = signal<readonly Torrent[]>([]);
  /** The place of `rows[0]` in the list. */
  const offset = signal(0);
  /** Pages read so far. Live figures change `rows` too, but not the labels in them. */
  const pages = signal(0);
  /** Null until the first answer. */
  const filtered = signal<number | null>(null);
  /** The whole library, other nodes included. Null until the first answer. */
  const total = signal<number | null>(null);
  const failed = signal(false);
  /** The rows are still those of the previous order or filters. */
  const stale = signal(false);

  let screen = { first: 0, last: 0 };
  let watched = false;
  let busy = false;
  let again = false;
  /** The library changed while the daemon was answering. */
  let missed = false;
  let doneAt = 0;
  /** Live figures newer than the page on its way, which would undo them. */
  let late: [agent: string, stats: readonly TorrentStats[]][] = [];
  let answered = "";
  /** What the facets were counted for, and when. */
  let counted = { question: "", at: 0 };
  let timer: ReturnType<typeof setTimeout> | undefined;

  const question = () => {
    const { key, ascending } = sort.value;
    return new URLSearchParams({ sort: key, order: ascending ? "asc" : "desc", ...asQuery(filters.value) });
  };

  /** Whether the screen has its rows, or asking would bring the same ones. */
  const inHand = () => {
    if (filtered.value === null) return false;
    if (spanFor(screen.first, screen.last) === offset.value) return true;
    const last = Math.min(screen.last, filtered.value, REACH);
    return screen.first >= offset.value && last <= offset.value + rows.value.length;
  };

  const plan = (wait: number) => {
    clearTimeout(timer);
    if (watched) timer = setTimeout(load, wait);
  };

  const load = async () => {
    if (!watched || document.hidden) return;
    if (busy) {
      again = true;
      return;
    }
    busy = true;
    again = false;
    missed = false;
    clearTimeout(timer);
    late = [];
    const query = question();
    const asked = query.toString();
    const from = spanFor(screen.first, screen.last);
    query.set("offset", String(from));
    query.set("limit", String(SPAN));
    // A scroll asks for rows only.
    if (!brief && (counted.question !== asked || Date.now() - counted.at >= REFRESH_SOON_MS)) query.set("facets", "1");
    try {
      const page = await ask(query);
      // An answer to the previous question is dropped; `again` is set by then.
      if (asked === question().toString()) {
        answered = asked;
        batch(() => {
          rows.value = page.rows;
          offset.value = from;
          pages.value++;
          filtered.value = page.filtered;
          total.value = page.total;
          if (page.facets) {
            facets.value = page.facets;
            if (!settled && !filters.value.length) {
              whole.value = page.facets;
              settled = true;
            }
            counted = { question: asked, at: Date.now() };
          }
          failed.value = false;
          stale.value = false;
          for (const [agent, stats] of late) apply(agent, stats);
        });
      }
    } catch {
      failed.value = true;
    } finally {
      busy = false;
      doneAt = Date.now();
    }
    if (again || (!failed.value && !inHand())) void load();
    else if (missed && !failed.value) plan(CHANGED_MS);
    else plan(failed.value || brief || MOVING.includes(sort.value.key) ? REFRESH_SOON_MS : REFRESH_MS);
  };

  /** Another question: its answer starts from the top. */
  const reask = () => {
    stale.value = question().toString() !== answered;
    screen = { first: 0, last: screen.last - screen.first };
    void load();
  };

  /** The library changed: ask soon, but not for each change. */
  const changed = () => {
    if (busy) missed = true;
    else plan(Math.max(0, doneAt + CHANGED_MS - Date.now()));
  };

  const apply = (agent: string, stats: readonly TorrentStats[]) => {
    const now = new Map(stats.map((s) => [s.info_hash, s]));
    let touched = false;
    let ask = false;
    const next = rows.value.map((row) => {
      const figures = row.agent === agent ? now.get(row.info_hash) : undefined;
      if (!figures) return row;
      touched = true;
      ask ||= halted(row, figures);
      return moved(row, figures);
    });
    if (touched) rows.value = next;
    if (ask) changed();
  };

  return {
    sort,
    filters,
    facets,
    whole,
    rows,
    offset,
    pages,
    filtered,
    total,
    failed,
    stale,

    sortBy(next: Sort) {
      sort.value = next;
      reask();
    },

    filterBy(next: Filters) {
      filters.value = next;
      reask();
    },

    /** The rows on screen, `last` excluded. */
    show(first: number, last: number) {
      screen = { first, last };
      if (!busy && filtered.value !== null && !inHand()) void load();
    },

    /** The rows from one place to another, both included. Null when they cannot be read. */
    async between(first: number, last: number): Promise<readonly Torrent[] | null> {
      const start = first - offset.value;
      if (start >= 0 && last - offset.value < rows.value.length)
        return rows.value.slice(start, last - offset.value + 1);
      const query = question();
      query.set("offset", String(first));
      query.set("limit", String(last - first + 1));
      try {
        return (await ask(query)).rows;
      } catch {
        // Said under the list, until it can be read again.
        failed.value = true;
        plan(REFRESH_SOON_MS);
        return null;
      }
    },

    retry: () => void load(),

    changed,

    apply(agent: string, stats: readonly TorrentStats[]) {
      if (busy) late.push([agent, stats]);
      apply(agent, stats);
    },

    /** Keep the list fresh while a page shows it. Returns the way to stop. */
    watch() {
      watched = true;
      settled = false;
      const seen = () => void load();
      document.addEventListener("visibilitychange", seen);
      void load();
      return () => {
        watched = false;
        clearTimeout(timer);
        document.removeEventListener("visibilitychange", seen);
      };
    },
  };
}
export type TorrentList = ReturnType<typeof torrentList>;
