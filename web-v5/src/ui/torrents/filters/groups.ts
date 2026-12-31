import type { Facets } from "../../../api/types";
import { type Key, t } from "../../../i18n";
import type { Mark } from "../../../state/activity";
import type { TorrentList } from "../../../state/list";
import { type Family, type Field, type Filter, type Filters, held, NONE, options } from "../../../state/filters";
import { mask } from "../../../state/private";

/** One value to filter on. */
export interface Choice {
  field: Field;
  /** Empty for "All", which takes the filter off. */
  value: string;
  name: string;
  mark?: Mark;
  count: number | null;
}

interface Fixed {
  field: "state" | "error_class";
  value: string;
  label: Key;
  mark?: Mark;
  count: (f: Facets) => number;
  /** Not in every library: listed only when a torrent has it. */
  rare?: boolean;
}

const state = (value: string) => (f: Facets) => f.state[value] ?? 0;
const fault = (value: string) => (f: Facets) => f.error_class[value] ?? 0;

const STATUS: readonly Fixed[] = [
  { field: "state", value: "", label: "filter.all", count: (f) => f.all },
  {
    field: "state",
    value: "seeding",
    label: "filter.seeding",
    count: (f) => state("seeding")(f) + state("seed_only")(f),
  },
  { field: "state", value: "__active__", label: "filter.active", mark: "up", count: (f) => f.active },
  { field: "state", value: "downloading", label: "filter.downloading", mark: "down", count: state("downloading") },
  { field: "state", value: "stopped", label: "filter.stopped", mark: "stopped", count: state("stopped") },
  { field: "state", value: "queued", label: "filter.queued", count: state("queued"), rare: true },
  { field: "state", value: "__pinned__", label: "filter.forced", count: (f) => f.pinned },
  { field: "state", value: "checking_files", label: "filter.checking", count: state("checking_files") },
];
const ACT: readonly Fixed[] = [
  { field: "error_class", value: "dead", label: "filter.dead", mark: "dead", count: fault("dead") },
  { field: "error_class", value: "auth", label: "filter.auth", mark: "dead", count: fault("auth"), rare: true },
  // The daemon reads this one as a status, so it takes the place of another.
  { field: "state", value: "__error__", label: "filter.errors", mark: "error", count: (f) => f.torrent_error },
  { field: "error_class", value: "other", label: "filter.other", mark: "error", count: fault("other"), rare: true },
];
const CLEARS: readonly Fixed[] = [
  { field: "error_class", value: "unreachable", label: "filter.unreachable", count: fault("unreachable") },
  { field: "error_class", value: "throttled", label: "filter.throttled", count: fault("throttled") },
];
const FIXED = [...STATUS, ...ACT, ...CLEARS];

export type GroupId = "status" | "act" | "clears" | Family;
export interface Group {
  id: GroupId;
  label: Key;
  /** Its name on a menu, where it is about one value. */
  menu: Key;
  choices: Choice[];
}

const NAMES: Record<Family, { label: Key; menu: Key; none: Key }> = {
  tracker: { label: "filter.trackers", menu: "torrent.tracker", none: "filter.no_tracker" },
  category: { label: "filter.categories", menu: "torrent.category", none: "filter.no_category" },
  tag: { label: "torrent.tags", menu: "torrent.tags", none: "filter.no_tag" },
};

function nameOf(field: Field, value: string): string {
  const fixed = FIXED.find((f) => f.field === field && f.value === value);
  if (fixed) return t(fixed.label);
  const none = value === NONE && field in NAMES ? NAMES[field as Family].none : undefined;
  if (none) return t(none);
  if (field === "tracker" || field === "category" || field === "tag") return mask[field](value);
  // A whole hash says nothing more than its start.
  return field === "search" && /^[0-9a-f]{40,}$/i.test(value) ? `${value.slice(0, 12)}…` : value;
}

/** A filter in words, for its chip. */
export function said({ field, value, not }: Filter): string {
  const name = nameOf(field, value);
  return not ? t("filter.not", { name }) : name;
}

/** What each kind of filter is about, for its chip. */
export const ABOUT: Record<Field, Key | undefined> = {
  search: "torrent.name",
  state: "filter.status",
  error_class: undefined,
  tracker: "torrent.tracker",
  category: "torrent.category",
  tag: "torrent.tags",
};

const fixed = (list: readonly Fixed[], facets: Facets | null, filters: Filters): Choice[] =>
  list
    .map((f) => ({ ...f, name: t(f.label), count: facets && f.count(facets) }))
    .filter((f) => !f.rare || f.count || held(filters, f.field, f.value));

export function groups(list: TorrentList): Group[] {
  const facets = list.facets.value;
  const filters = list.filters.value;
  const family = (id: Family): Group => ({
    id,
    label: NAMES[id].label,
    menu: NAMES[id].menu,
    choices: options(facets, list.whole.value, filters, id).map((o) => ({ ...o, name: nameOf(id, o.value) })),
  });
  const all: Group[] = [
    { id: "status", label: "filter.status", menu: "filter.status", choices: fixed(STATUS, facets, filters) },
    { id: "act", label: "filter.act", menu: "filter.act", choices: fixed(ACT, facets, filters) },
    { id: "clears", label: "filter.clears", menu: "filter.clears", choices: fixed(CLEARS, facets, filters) },
    family("tracker"),
    family("category"),
    family("tag"),
  ];
  return all.filter((g) => g.choices.length);
}

/** How many torrents a group is about. One with two of its faults counts twice. */
export const sum = (group: Group | undefined) =>
  group?.choices.reduce((n, c) => n + (c.count ?? 0), 0) ?? 0;
