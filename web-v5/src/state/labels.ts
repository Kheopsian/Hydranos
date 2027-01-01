import { signal } from "@preact/signals";
import { api } from "../api/client";
import type { Facets } from "../api/types";
import type { Selection } from "./selection";

export interface Category {
  name: string;
  save_path: string;
  mode: "race" | "hoard";
  /** The category it moves to after the race. */
  graduate_to?: string;
  /** What another category sends here is deleted once it has seeded enough. */
  transit?: boolean;
  /** What is added to it never downloads. */
  seed_only?: boolean;
  /** Files that what is added to it does not download, such as "*.nfo". */
  skip_files?: string[];
  /** With any of these, each new torrent goes to one of several engines. */
  targets?: string[];
  spread?: string;
  reserve_bytes?: number;
}

/** Where torrents can go after the race: a Hoard category that has a folder. */
export const homesIn = (known: readonly Category[]) => known.filter((c) => c.mode === "hoard" && c.save_path).map((c) => c.name);

/** An old one keeps its mode as it was sent. The daemon takes "Hoard" for hoard, and anything else for race. */
export const asRead = (c: Category): Category => ({
  ...c,
  mode: (c.mode ?? "").trim().toLowerCase() === "hoard" ? "hoard" : "race",
});

/** Null until they are read. The last ones stay while they are read again. */
export const categories = signal<readonly Category[] | null>(null);
export const tags = signal<readonly string[] | null>(null);
export const unread = signal(false);

/** Read them when a menu opens: another client can change them. */
export async function readLabels(): Promise<void> {
  try {
    const [cats, names] = await Promise.all([api<Category[]>("/api/categories"), api<string[]>("/api/tags")]);
    categories.value = cats.map(asRead);
    tags.value = names;
    unread.value = false;
  } catch {
    unread.value = true;
  }
}

/** Some have it: a press gives it to all. */
export type Ticked = boolean | "mixed";

/** Whether the selected torrents have a label, as far as this page can tell. No category is "". */
export function worn(now: Selection, facets: Facets | null, field: "tag" | "category", value: string): Ticked {
  if (now.by === "rows") {
    const some = [...now.rows.values()];
    const having = some.filter((r) => (field === "tag" ? r.tags.includes(value) : r.category === value));
    return having.length === 0 ? false : having.length === some.length || "mixed";
  }
  const { put } = now;
  if (field === "category" && put?.category !== undefined) return put.category === value;
  const on = field === "tag" ? put?.tags.get(value) : undefined;
  if (on !== undefined) return on;
  const mine = now.filters.filter((f) => f.field === field);
  // It is what they were selected for.
  if (mine.length === 1 && !mine[0]?.not && mine[0]?.value === value) return true;
  const n = (value === "" ? facets?.uncategorized : facets?.[field][value]) ?? 0;
  // A family is counted without its own filters.
  return n === 0 ? false : (!mine.length && n === now.matched) || "mixed";
}
