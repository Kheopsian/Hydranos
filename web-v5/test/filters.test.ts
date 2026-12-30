import { expect, test } from "vitest";
import type { Facets } from "../src/api/types";
import { asQuery, type Filters, held, NONE, options, toggled } from "../src/state/filters";

const facets = (over: Partial<Facets>): Facets => ({
  all: 0,
  active: 0,
  torrent_error: 0,
  pinned: 0,
  uncategorized: 0,
  untagged: 0,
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
  const found = options(facets({ category: { a: 2, b: 9 }, uncategorized: 5 }), [], "category");
  expect(found.map((o) => o.value)).toEqual(["b", NONE, "a"]);
});

test("a filtered value stays listed when nothing has it any more", () => {
  const found = options(facets({ tag: { keep: 1 } }), [{ field: "tag", value: "gone" }], "tag");
  expect(found.map((o) => [o.value, o.count])).toEqual([["keep", 1], ["gone", 0]]);
});
