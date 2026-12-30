import type { Facets } from "../api/types";

/** `search` and `state` hold one value each, the others any number. */
export type Field = "search" | "state" | "error_class" | "tracker" | "category" | "tag";

export interface Filter {
  field: Field;
  value: string;
  /** Keep the torrents that do not match. */
  not?: boolean;
}
export type Filters = readonly Filter[];

/** Without a tracker, a category or a tag. */
export const NONE = "__none__";

const SINGLE: readonly Field[] = ["search", "state"];

const same = (a: Filter, b: Filter) => a.field === b.field && a.value === b.value;

/** Whether a value is asked for, left out, or neither. */
export function held(filters: Filters, field: Field, value: string): "in" | "out" | undefined {
  const mine = filters.find((f) => same(f, { field, value }));
  return mine && (mine.not ? "out" : "in");
}

export const without = (filters: Filters, gone: Filter): Filters =>
  filters.filter((f) => !same(f, gone));

/** Put a filter on, or take it off when it is already there. */
export function toggled(filters: Filters, next: Filter): Filters {
  const now = held(filters, next.field, next.value);
  const rest = SINGLE.includes(next.field)
    ? filters.filter((f) => f.field !== next.field)
    : without(filters, next);
  return now === (next.not ? "out" : "in") ? rest : [...rest, next];
}

/** The filters as the daemon reads them, on a page and on a selection. */
export function asQuery(filters: Filters): Record<string, string> {
  const query: Record<string, string> = {};
  for (const { field, value, not } of filters) {
    const name = not ? `${field}_not` : field;
    query[name] = SINGLE.includes(field) || !query[name] ? value : `${query[name]},${value}`;
  }
  return query;
}

export interface Option {
  field: Field;
  value: string;
  count: number;
}

const FAMILIES = { tracker: "no_tracker", category: "uncategorized", tag: "untagged" } as const;
export type Family = keyof typeof FAMILIES;

function counts(facets: Facets | null, field: Family): Map<string, number> {
  const found = new Map(Object.entries(facets?.[field] ?? {}));
  const none = facets?.[FAMILIES[field]];
  if (none) found.set(NONE, none);
  return found;
}

/**
 * The values of a family, the largest of `whole` first: the counts of the
 * unfiltered library as the page opened. Counts that move do not move the
 * values under the pointer, and a value stays listed when its count falls to 0.
 */
export function options(
  facets: Facets | null,
  whole: Facets | null,
  filters: Filters,
  field: Family,
): Option[] {
  const now = counts(facets, field);
  const first = counts(whole, field);
  const values = new Set([...first.keys(), ...now.keys()]);
  // One that is on must stay, or it could not be taken off.
  for (const f of filters) if (f.field === field) values.add(f.value);
  return [...values]
    .map((value) => ({ field, value, count: now.get(value) ?? 0 }))
    .sort(
      (a, b) => (first.get(b.value) ?? 0) - (first.get(a.value) ?? 0) || a.value.localeCompare(b.value),
    );
}
