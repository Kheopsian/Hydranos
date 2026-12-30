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

/** Without a category, or without a tag. */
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

const FAMILIES = { tracker: undefined, category: "uncategorized", tag: "untagged" } as const;
export type Family = keyof typeof FAMILIES;

/**
 * The values of a family, the largest first. A value that is filtered on stays
 * listed when no torrent has it any more, or it could not be taken off.
 */
export function options(facets: Facets | null, filters: Filters, field: Family): Option[] {
  const counts = new Map(Object.entries(facets?.[field] ?? {}));
  const none = FAMILIES[field];
  if (none && facets?.[none]) counts.set(NONE, facets[none]);
  for (const f of filters) if (f.field === field && !counts.has(f.value)) counts.set(f.value, 0);
  return [...counts]
    .map(([value, count]) => ({ field, value, count }))
    .sort((a, b) => b.count - a.count || a.value.localeCompare(b.value));
}
