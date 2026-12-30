import { beforeAll, expect, test } from "vitest";
import type { Facets } from "../src/api/types";
import { loadLanguage } from "../src/i18n";
import { asQuery, type Filters, held, NONE, options, toggled } from "../src/state/filters";
import { torrentList } from "../src/state/list";
import { groups, said, sum } from "../src/ui/torrents/filters/groups";

beforeAll(async () => {
  (globalThis as { document?: unknown }).document = { documentElement: {} };
  await loadLanguage("en");
});

const facets = (over: Partial<Facets>): Facets => ({
  all: 0,
  active: 0,
  torrent_error: 0,
  pinned: 0,
  uncategorized: 0,
  untagged: 0,
  no_tracker: 0,
  state: {},
  category: {},
  tracker: {},
  tag: {},
  error_class: {},
  ...over,
});

test("a second press takes a filter off", () => {
  const on = toggled([], { field: "tag", value: "keep" });
  expect(held(on, "tag", "keep")).toBe("in");
  expect(toggled(on, { field: "tag", value: "keep" })).toEqual([]);
});

test("leaving out a value that was asked for turns it over", () => {
  const on = toggled([], { field: "tag", value: "keep" });
  const out = toggled(on, { field: "tag", value: "keep", not: true });
  expect(out).toHaveLength(1);
  expect(held(out, "tag", "keep")).toBe("out");
});

test("a list has one state at a time, and several trackers", () => {
  let filters: Filters = [];
  for (const value of ["stopped", "downloading"]) filters = toggled(filters, { field: "state", value });
  for (const value of ["a.example", "b.example"]) filters = toggled(filters, { field: "tracker", value });
  filters = toggled(filters, { field: "category", value: NONE, not: true });
  expect(asQuery(filters)).toEqual({
    state: "downloading",
    tracker: "a.example,b.example",
    category_not: "__none__",
  });
});

test("options come largest first, with those that have none", () => {
  const whole = facets({ category: { a: 2, b: 9 }, uncategorized: 5 });
  expect(options(whole, whole, [], "category").map((o) => o.value)).toEqual(["b", NONE, "a"]);
});

test("counts that move leave the options in place", () => {
  const whole = facets({ tracker: { a: 2, b: 9 }, no_tracker: 1 });
  const found = options(facets({ tracker: { a: 7, c: 9 } }), whole, [], "tracker");
  expect(found.map((o) => [o.value, o.count])).toEqual([["b", 0], ["a", 7], [NONE, 0], ["c", 9]]);
});

test("a filtered value stays listed when nothing has it any more", () => {
  const found = options(facets({ tag: { keep: 1 } }), null, [{ field: "tag", value: "gone" }], "tag");
  expect(found.map((o) => [o.value, o.count])).toEqual([["gone", 0], ["keep", 1]]);
});

const list = (over: Partial<Facets>) => {
  const list = torrentList(() => Promise.reject(new Error("not asked")));
  list.facets.value = facets(over);
  return list;
};

test("rare faults are listed when a torrent has them, or when they are filtered on", () => {
  const act = (l: ReturnType<typeof list>) => groups(l).find((g) => g.id === "act");
  const names = (l: ReturnType<typeof list>) => act(l)?.choices.map((c) => c.name);
  expect(names(list({}))).toEqual(["Dead on the tracker", "Torrent errors"]);
  const some = list({ torrent_error: 2, error_class: { dead: 3, other: 1, unreachable: 50 } });
  expect(names(some)).toEqual(["Dead on the tracker", "Torrent errors", "Other tracker errors"]);
  expect(sum(act(some))).toBe(6);
  const on = list({});
  on.filterBy([{ field: "error_class", value: "auth" }]);
  expect(names(on)).toContain("Refused by the tracker");
});

test("seeding counts the torrents that only seed", () => {
  const status = groups(list({ state: { seeding: 4, seed_only: 3 } }))[0];
  expect(status?.choices.find((c) => c.value === "seeding")?.count).toBe(7);
});

test("a filter is named in words", () => {
  expect(said({ field: "tag", value: NONE })).toBe("Untagged");
  expect(said({ field: "category", value: "books", not: true })).toBe("not books");
});
