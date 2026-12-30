import { computed, effect, signal, untracked } from "@preact/signals";
import type { Role, Torrent } from "../api/types";
import { asQuery, type Filters } from "./filters";
import { REACH, type TorrentList } from "./list";

/** One copy of a torrent: two engines can hold the same one. */
export interface Picked {
  hash: string;
  agent: string;
  name: string;
  size: number;
  category: string;
  tags: readonly string[];
  folder: string;
  /** Null while it is checked: its row does not say. */
  stopped: boolean | null;
  /** Nothing to download, or it never will. */
  done: boolean;
}
type Rows = ReadonlyMap<string, Picked>;

/** Its engine here, or null when another node holds it. */
export const engineOf = ({ agent }: Pick<Picked, "agent">) => (agent.startsWith("local-") ? agent.slice(6) : null);

/**
 * What can be done with the trackers of a selection: edit those of one torrent,
 * or change an address in several. Addresses are not sent to other nodes.
 */
export function trackersOf(s: Selection): "one" | "several" | null {
  if (s.by === "filters") return "several";
  const here = [...s.rows.values()].some((r) => engineOf(r) !== null);
  return !here ? null : s.rows.size === 1 ? "one" : "several";
}

export type Selection =
  | { by: "rows"; rows: Rows }
  /** Every torrent the filters match, seen or not, but those taken out. */
  | { by: "filters"; filters: Filters; matched: number; except: Rows; put?: Put };

/** Labels given to all of a selection by filters, until the counts say the same. */
interface Put {
  category?: string;
  tags: ReadonlyMap<string, boolean>;
}
/** A label that was put on, or a tag taken off. */
export type Label = { category: string } | { tag: string; on: boolean };

export const NOTHING: Selection = { by: "rows", rows: new Map() };

export const idOf = (row: Torrent) => `${row.agent} ${row.info_hash}`;
const picked = (row: Torrent): Picked => ({
  hash: row.info_hash,
  agent: row.agent,
  name: row.name,
  size: row.total_size,
  category: row.category,
  tags: row.tags ?? [],
  folder: row.save_path,
  stopped: row.state === "checking_files" ? null : row.state === "stopped",
  done: row.progress >= 1 || row.seed_only === true || row.state === "seed_only",
});
const asRows = (rows: readonly Torrent[]): Rows => new Map(rows.map((r) => [idOf(r), picked(r)]));

export const countOf = (s: Selection) =>
  s.by === "rows" ? s.rows.size : Math.max(0, s.matched - s.except.size);

export const has = (s: Selection, row: Torrent) =>
  s.by === "rows" ? s.rows.has(idOf(row)) : !s.except.has(idOf(row));

/** Take a torrent in, or out when it is in. */
export function flipped(s: Selection, row: Torrent): Selection {
  const some = new Map(s.by === "rows" ? s.rows : s.except);
  const was = some.delete(idOf(row));
  if (!was) some.set(idOf(row), picked(row));
  if (s.by === "rows") return { by: "rows", rows: some };
  // One that comes back did not get the labels the others did.
  return { ...s, except: some, put: was ? undefined : s.put };
}

/** The selection once `changed` got a label, for the next menu to say so. */
function labelled(value: Selection, changed: Selection, label: Label): Selection {
  if (value.by === "filters") {
    if (changed.by !== "filters" || changed.filters !== value.filters) return value;
    // Taken back in since: it did not get the label.
    if ([...changed.except.keys()].some((id) => !value.except.has(id))) return value;
    const put: Put = value.put ?? { tags: new Map() };
    return {
      ...value,
      put:
        "tag" in label
          ? { ...put, tags: new Map(put.tags).set(label.tag, label.on) }
          : { ...put, category: label.category },
    };
  }
  if (changed.by !== "rows") return value;
  const next = (row: Picked): Picked => {
    if (!("tag" in label)) return { ...row, category: label.category };
    const others = row.tags.filter((x) => x !== label.tag);
    return { ...row, tags: label.on ? [...others, label.tag] : others };
  };
  const rows = [...value.rows].map(([id, row]) => [id, changed.rows.has(id) ? next(row) : row] as const);
  return { by: "rows", rows: new Map(rows) };
}

/** The selection as the daemon reads it. `expect` is the count the user saw. */
export function asBody(s: Selection, view: Role) {
  const items = (rows: Rows) => [...rows.values()].map(({ hash, agent }) => ({ hash, agent }));
  if (s.by === "rows") return { items: items(s.rows) };
  return {
    filter: new URLSearchParams(asQuery(s.filters)).toString(),
    view,
    expect: countOf(s),
    exclude: items(s.except),
  };
}

/** A row the user went to. The list moves under it, so it is known by its id. */
interface Spot {
  place: number;
  /** Null while the row there is not read yet. */
  id: string | null;
}

/** What is selected in a list, and the row the keyboard is on. `view` is the list's name for the daemon. */
export function torrentPicks(list: TorrentList, view: Role) {
  const now = signal<Selection>(NOTHING);
  const spot = signal<Spot | null>(null);
  /** The place of the keyboard, or null before it or a press reached the list. */
  const cursor = computed(() => spot.value?.place ?? null);
  /** On a phone, rows get a box to tick once the user asks to select. */
  const picking = signal(false);
  /** Where a range starts. */
  let anchor: Spot | null = null;
  /** A range that waits for its rows is dropped when the user goes on. */
  let turn = 0;

  const at = (place: number) => list.rows.peek()[place - list.offset.peek()];
  const spotAt = (place: number): Spot => {
    const row = at(place);
    return { place, id: row ? idOf(row) : null };
  };
  /** Where it is now, or where it was when its row is not held. */
  const found = (from: Spot): Spot => {
    const held = list.rows.peek().findIndex((r) => idOf(r) === from.id);
    return held < 0 ? from : { ...from, place: held + list.offset.peek() };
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
    untracked(clear);
  });
  effect(() => {
    list.filters.value;
    list.sort.value;
    spot.value = null;
  });
  // The keyboard stays on its torrent when others come above it.
  effect(() => {
    list.rows.value;
    list.offset.value;
    const was = spot.peek();
    if (!was) return;
    const next = was.id === null ? was : found(was);
    // Gone, or read at last: the row now in its place.
    const there = at(next.place);
    const id = there ? idOf(there) : next.id;
    if (next.place !== was.place || id !== was.id) spot.value = { place: next.place, id };
  });

  // What is selected follows its rows: a move or another client changes them.
  effect(() => {
    list.pages.value;
    untracked(() => {
      const { value } = now;
      if (value.by !== "rows" || !value.rows.size) return;
      const read = asRows(list.rows.value.filter((row) => value.rows.has(idOf(row))));
      // The rows are all there is: one that is not in them left for the other
      // role, or was removed. With filters, it may only have changed state.
      const all =
        !list.filters.value.length &&
        !list.stale.value &&
        list.offset.value === 0 &&
        list.rows.value.length === list.filtered.value;
      if (all && !read.size) clear();
      else if (all || read.size) now.value = { by: "rows", rows: all ? read : new Map([...value.rows, ...read]) };
    });
  });

  /**
   * The rows from one spot to another. Places alone would be wrong once the
   * list moved: the ends must be the rows the user went to.
   */
  const range = async (from: Spot, to: Spot): Promise<readonly Torrent[] | null> => {
    const between = (rows: readonly Torrent[]) => {
      const ends = [from, to].map((s) => (s.id === null ? -1 : rows.findIndex((r) => idOf(r) === s.id)));
      const [a = -1, b = -1] = ends;
      return a < 0 || b < 0 ? null : rows.slice(Math.min(a, b), Math.max(a, b) + 1);
    };
    const first = Math.min(from.place, to.place);
    const last = Math.max(from.place, to.place);
    const near = await list.between(first, last);
    if (!near) return null;
    // The far end was never on screen: the keyboard jumped there.
    if (to.id === null) {
      const end = near[to.place - first];
      if (!end) return [];
      to = { ...to, id: idOf(end) };
    }
    const rows = between(near);
    if (rows) return rows;
    const all = await list.between(0, REACH - 1);
    return all && (between(all) ?? all.filter((r) => idOf(r) === to.id));
  };

  /** Rows of the previous order or filters are only there to be read. */
  const ready = () => !list.stale.peek();

  return {
    list,
    view,
    /** The daemon keeps tags and forced downloads for Hoard alone. */
    marks: view === "hoard",
    now,
    cursor,
    picking,
    clear,

    /**
     * Drop what was acted on. The user may have taken rows in or out since: a
     * selection by the same filters goes too, and of rows, those that are left stay.
     */
    drop(selection: Selection) {
      const { value } = now;
      if (selection.by === "filters") {
        if (value.by === "filters" && value.filters === selection.filters) clear();
        return;
      }
      if (value.by !== "rows") return;
      const rows = new Map([...value.rows].filter(([id]) => !selection.rows.has(id)));
      if (!rows.size) clear();
      else if (rows.size < value.rows.size) now.value = { by: "rows", rows };
    },

    /** These torrents got a label: the next menu must say so for those still selected. */
    relabel(changed: Selection, label: Label) {
      now.value = labelled(now.value, changed, label);
    },

    only(place: number, row: Torrent) {
      if (!ready()) return;
      turn++;
      anchor = spot.value = { place, id: idOf(row) };
      now.value = { by: "rows", rows: asRows([row]) };
    },

    flip(place: number, row: Torrent) {
      if (!ready()) return;
      turn++;
      anchor = spot.value = { place, id: idOf(row) };
      now.value = flipped(now.value, row);
    },

    /** Select from the last row pressed, or reached with the keyboard, to this one. */
    async to(place: number) {
      if (!ready()) return;
      const mine = ++turn;
      const goal = spotAt(place);
      spot.value = goal;
      anchor = found(anchor ?? goal);
      const rows = await range(anchor, goal);
      if (rows && mine === turn && ready()) now.value = { by: "rows", rows: asRows(rows) };
    },

    /** Move the keyboard without selecting. A range then starts from there. */
    move(place: number) {
      anchor = spot.value = spotAt(place);
    },

    /** Take in or out the row the keyboard is on. */
    flipCursor() {
      const place = cursor.value;
      const row = place === null ? undefined : at(place);
      if (place !== null && row) this.flip(place, row);
    },

    /** Every torrent the filters match. */
    all() {
      const matched = list.filtered.value;
      // The count is still that of the previous filters.
      if (!matched || !ready()) return;
      turn++;
      now.value = { by: "filters", filters: list.filters.value, matched, except: new Map() };
    },
  };
}
export type TorrentPicks = ReturnType<typeof torrentPicks>;

/** The open torrent as a selection of its own, whatever the list has selected. */
export function onePick(picks: TorrentPicks, dropped: () => void) {
  const now = signal<Selection>(NOTHING);
  return {
    ...picks,
    now,
    /** Its row, each time it is read. */
    follow(row: Torrent) {
      const next = picked(row);
      const was = now.value.by === "rows" ? now.value.rows.get(idOf(row)) : undefined;
      if (JSON.stringify(was) !== JSON.stringify(next)) now.value = { by: "rows", rows: asRows([row]) };
    },
    drop(selection: Selection) {
      picks.drop(selection);
      dropped();
    },
    relabel(changed: Selection, label: Label) {
      picks.relabel(changed, label);
      now.value = labelled(now.value, changed, label);
    },
  } satisfies TorrentPicks & { follow: unknown };
}
