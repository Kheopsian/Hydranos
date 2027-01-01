import type { Role } from "../api/types";
import { save, settings } from "./settings";

/** What a list can show of a torrent after its name, in the order it is offered. */
export const OFFERED = [
  "size", "tracker", "category", "tags", "seeds", "peers", "added", "activity", "ratio",
  "progress", "download", "uploaded", "downloaded", "completed", "seeding_time",
  "swarm_seeds", "swarm_leechers", "folder", "links", "links_outside", "engine",
] as const;
export type ColumnId = (typeof OFFERED)[number];

/** Shown until someone chooses, as far as the screen has room. */
export const USUAL: readonly ColumnId[] = OFFERED.slice(0, 9);

/** The daemon counts the links of Hoard alone. */
const offeredTo = (role: Role) => OFFERED.filter((id) => role === "hoard" || !id.startsWith("links"));

const nameOf = (role: Role) => `columns_${role}`;

/** The columns someone chose, in their order. Null when nobody did. */
export function chosen(role: Role): readonly ColumnId[] | null {
  const held = settings.value[nameOf(role)];
  if (!Array.isArray(held)) return null;
  const known: readonly string[] = offeredTo(role);
  // Another version may know others.
  return [...new Set(held)].filter((id): id is ColumnId => known.includes(id));
}

export const choose = (role: Role, ids: readonly ColumnId[] | null) => save(nameOf(role), ids);

/** All of them, those on show first. */
export function ordered(role: Role): ColumnId[] {
  const shown = chosen(role) ?? USUAL;
  return [...shown, ...offeredTo(role).filter((id) => !shown.includes(id))];
}

/** One step up (-1) or down (1). */
export function shifted(ids: readonly ColumnId[], id: ColumnId, by: -1 | 1): ColumnId[] {
  const at = ids.indexOf(id);
  const next = [...ids];
  const other = next[at + by];
  if (at < 0 || !other) return next;
  next[at + by] = id;
  next[at] = other;
  return next;
}
