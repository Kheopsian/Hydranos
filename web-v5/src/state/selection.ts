import { effect, signal } from "@preact/signals";
import type { Torrent } from "../api/types";
import { asQuery, type Filters } from "./filters";
import type { TorrentList } from "./list";

/** One copy of a torrent: two engines can hold the same one. */
export interface Picked {
  hash: string;
  agent: string;
  name: string;
  size: number;
}
type Rows = ReadonlyMap<string, Picked>;

export type Selection =
  | { by: "rows"; rows: Rows }
  /** Every torrent the filters match, seen or not, but those taken out. */
  | { by: "filters"; filters: Filters; matched: number; except: Rows };

export const NOTHING: Selection = { by: "rows", rows: new Map() };

export const idOf = (row: Torrent) => `${row.agent} ${row.info_hash}`;
const picked = (row: Torrent): Picked => ({
  hash: row.info_hash,
  agent: row.agent,
  name: row.name,
  size: row.total_size,
});
const asRows = (rows: readonly Torrent[]): Rows => new Map(rows.map((r) => [idOf(r), picked(r)]));

export const countOf = (s: Selection) =>
  s.by === "rows" ? s.rows.size : Math.max(0, s.matched - s.except.size);

export const has = (s: Selection, row: Torrent) =>
  s.by === "rows" ? s.rows.has(idOf(row)) : !s.except.has(idOf(row));

/** Take a torrent in, or out when it is in. */
export function flipped(s: Selection, row: Torrent): Selection {
  const some = new Map(s.by === "rows" ? s.rows : s.except);
  if (!some.delete(idOf(row))) some.set(idOf(row), picked(row));
  return s.by === "rows" ? { by: "rows", rows: some } : { ...s, except: some };
}

/** The selection as the daemon reads it. `expect` is the count the user saw. */
export function asBody(s: Selection, view: string) {
  const items = (rows: Rows) => [...rows.values()].map(({ hash, agent }) => ({ hash, agent }));
  if (s.by === "rows") return { items: items(s.rows) };
  return {
    filter: new URLSearchParams(asQuery(s.filters)).toString(),
    view,
    expect: countOf(s),
    exclude: items(s.except),
  };
}

/** What is selected in a list, and the row the keyboard is on. */
export function torrentPicks(list: TorrentList) {
  const now = signal<Selection>(NOTHING);
  /** A place in the list, or null before the keyboard or a press reached it. */
  const cursor = signal<number | null>(null);
  /** On a phone, rows get a box to tick once the user asks to select. */
  const picking = signal(false);
  /** Where a range starts. The list moves under it, so it is found by its id. */
  let anchor: { id: string; place: number } | null = null;
  /** A range that waits for its rows is dropped when the user goes on. */
  let turn = 0;

  const at = (place: number) => list.rows.peek()[place - list.offset.peek()];
  const settle = (place: number, row: Torrent) => {
    turn++;
    cursor.value = place;
    anchor = { id: idOf(row), place };
  };
  const anchorPlace = () => {
    if (!anchor) return null;
    const { id } = anchor;
    const held = list.rows.peek().findIndex((r) => idOf(r) === id);
    return held < 0 ? anchor.place : held + list.offset.peek();
  };

  const clear = () => {
    turn++;
    now.value = NOTHING;
    picking.value = false;
    anchor = null;
  };

  // Other filters hide what was selected: an action must not reach it.
  effect(() => {
    list.filters.value;
    clear();
    cursor.value = null;
  });

  return {
    now,
    cursor,
    picking,
    clear,

    only(place: number, row: Torrent) {
      settle(place, row);
      now.value = { by: "rows", rows: asRows([row]) };
    },

    flip(place: number, row: Torrent) {
      settle(place, row);
      now.value = flipped(now.value, row);
    },

    /** Select from the last pressed row to this one. */
    async to(place: number) {
      const mine = ++turn;
      const from = anchorPlace() ?? place;
      cursor.value = place;
      if (!anchor) {
        const row = at(place);
        if (row) anchor = { id: idOf(row), place };
      }
      const rows = await list.between(Math.min(from, place), Math.max(from, place));
      if (rows && mine === turn) now.value = { by: "rows", rows: asRows(rows) };
    },

    /** Move the cursor without selecting. */
    move(place: number) {
      cursor.value = place;
    },

    /** Take in or out the row the cursor is on. */
    flipCursor() {
      const place = cursor.value;
      const row = place === null ? undefined : at(place);
      if (place !== null && row) this.flip(place, row);
    },

    /** Every torrent the filters match. */
    all() {
      const matched = list.filtered.value;
      // The count is still that of the previous filters.
      if (!matched || list.stale.value) return;
      turn++;
      now.value = { by: "filters", filters: list.filters.value, matched, except: new Map() };
    },
  };
}
export type TorrentPicks = ReturnType<typeof torrentPicks>;
