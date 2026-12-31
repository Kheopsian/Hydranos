import { expect, test, vi } from "vitest";
import type { Facets, Torrent, TorrentPage } from "../src/api/types";
import { worn } from "../src/state/labels";
import { torrentList } from "../src/state/list";
import { asBody, countOf, has, type Picked, type Selection, torrentPicks, trackersOf } from "../src/state/selection";

const row = (n: number, agent = "local-hoard") =>
  ({ info_hash: `h${n}`, agent, name: `torrent ${n}`, total_size: n, category: "", tags: null }) as Torrent;

function setup(size: number) {
  const ask = vi.fn(async (q: URLSearchParams): Promise<TorrentPage> => {
    const from = Number(q.get("offset"));
    const n = Math.min(Number(q.get("limit")), size - from);
    return { total: size, filtered: size, rows: Array.from({ length: n }, (_, i) => row(from + i)), facets: null };
  });
  const list = torrentList(ask);
  list.rows.value = Array.from({ length: Math.min(200, size) }, (_, i) => row(i));
  list.filtered.value = size;
  return { ask, list, picks: torrentPicks(list, "hoard") };
}
const hashes = (picks: ReturnType<typeof torrentPicks>) => {
  const now = picks.now.value;
  return now.by === "rows" ? [...now.rows.values()].map((r) => r.hash) : null;
};

test("a range goes from the last pressed row, in both directions", async () => {
  const { picks } = setup(10);
  picks.only(5, row(5));
  await picks.to(7);
  expect(hashes(picks)).toEqual(["h5", "h6", "h7"]);
  await picks.to(4);
  expect(hashes(picks)).toEqual(["h4", "h5"]);
});

test("a range follows its first row when the list moves", async () => {
  const { list, picks } = setup(10);
  picks.only(1, row(1));
  list.rows.value = [row(99), ...list.rows.value];
  await picks.to(4);
  expect(hashes(picks)).toEqual(["h1", "h2", "h3"]);
});

test("a range asks for the rows it does not hold, and is dropped if the user goes on", async () => {
  const { ask, picks } = setup(5000);
  picks.only(0, row(0));
  await picks.to(999);
  expect(ask).toHaveBeenCalledOnce();
  expect(countOf(picks.now.value)).toBe(1000);
  const late = picks.to(1500);
  picks.only(3, row(3));
  await late;
  expect(hashes(picks)).toEqual(["h3"]);
});

test("the two copies of a torrent are two rows", () => {
  const { picks } = setup(10);
  picks.flip(1, row(1));
  picks.flip(2, row(1, "local-vpn1"));
  expect(countOf(picks.now.value)).toBe(2);
  picks.flip(1, row(1));
  expect(has(picks.now.value, row(1))).toBe(false);
  expect(has(picks.now.value, row(1, "local-vpn1"))).toBe(true);
});

test("all that match is sent as the filter, with the count the user saw", () => {
  const { list, picks } = setup(61);
  list.filters.value = [{ field: "error_class", value: "dead" }];
  picks.all();
  picks.flip(2, row(2));
  expect(countOf(picks.now.value)).toBe(60);
  expect(asBody(picks.now.value, "hoard")).toEqual({
    filter: "error_class=dead",
    view: "hoard",
    expect: 60,
    exclude: [{ hash: "h2", agent: "local-hoard" }],
  });
});

test("other filters drop the selection, and all is refused until their count is known", () => {
  const { list, picks } = setup(61);
  picks.all();
  list.filters.value = [{ field: "state", value: "stopped" }];
  expect(countOf(picks.now.value)).toBe(0);
  list.stale.value = true;
  picks.all();
  expect(countOf(picks.now.value)).toBe(0);
});

test("a range still starts on its torrent when that one is no longer held and the list moved", async () => {
  const { ask, list, picks } = setup(5000);
  picks.only(5, row(5));
  list.offset.value = 1000;
  list.rows.value = Array.from({ length: 200 }, (_, i) => row(1000 + i));
  // Three torrents arrive on top.
  ask.mockImplementation(async (q) => {
    const from = Number(q.get("offset"));
    const n = Math.min(Number(q.get("limit")), 5000 - from);
    return { total: 5000, filtered: 5000, facets: null, rows: Array.from({ length: n }, (_, i) => row(from + i - 3)) };
  });
  list.offset.value = 1003;
  await picks.to(1005);
  const got = hashes(picks);
  expect(got?.[0]).toBe("h5");
  expect(got?.at(-1)).toBe("h1002");
  expect(got).toHaveLength(998);
});

test("a range whose start is gone holds only the row pressed", async () => {
  const { list, picks } = setup(150);
  picks.only(5, row(777));
  await picks.to(8);
  expect(hashes(picks)).toEqual(["h8"]);
  list.sort.value = { key: "name", ascending: true };
  expect(picks.cursor.value).toBeNull();
});

test("rows of the previous filters cannot be selected", async () => {
  const { list, picks } = setup(10);
  list.filters.value = [{ field: "state", value: "stopped" }];
  list.stale.value = true;
  picks.only(1, row(1));
  picks.flip(2, row(2));
  await picks.to(4);
  expect(countOf(picks.now.value)).toBe(0);
});

test("the keyboard stays on its torrent, and a range starts from it", async () => {
  const { list, picks } = setup(20);
  picks.only(2, row(2));
  picks.move(10);
  await picks.to(11);
  expect(hashes(picks)).toEqual(["h10", "h11"]);
  picks.move(5);
  list.rows.value = [row(99), ...list.rows.value];
  expect(picks.cursor.value).toBe(6);
  picks.clear();
  picks.flipCursor();
  expect(hashes(picks)).toEqual(["h5"]);
});

test("what was acted on goes, even when the user took rows in or out since", () => {
  const { picks } = setup(61);
  picks.all();
  const all = picks.now.value;
  picks.flip(2, row(2));
  picks.drop(all);
  expect(countOf(picks.now.value)).toBe(0);

  picks.only(1, row(1));
  const one = picks.now.value;
  picks.flip(2, row(2));
  picks.drop(one);
  expect(hashes(picks)).toEqual(["h2"]);
  picks.all();
  picks.drop(one);
  expect(countOf(picks.now.value)).toBe(61);
});

test("labels put on at the same time are all kept, on those still selected", () => {
  const { picks } = setup(10);
  picks.only(1, row(1));
  picks.flip(2, row(2));
  const before = picks.now.value;
  picks.flip(2, row(2));
  picks.flip(3, row(3));
  for (const tag of ["a", "b"]) picks.relabel(before, { tag, on: true });
  const now = picks.now.value;
  expect(now.by === "rows" && [...now.rows.values()].map((r) => [r.hash, r.tags])).toEqual([
    ["h1", ["a", "b"]],
    ["h3", []],
  ]);
});

test("what is selected follows its rows when a page is read", () => {
  const { list, picks } = setup(3);
  picks.only(1, row(1));
  list.rows.value = [row(0), { ...row(1), category: "books", save_path: "/b" }];
  list.pages.value++;
  const now = picks.now.value;
  expect(now.by === "rows" && [...now.rows.values()][0]).toMatchObject({ category: "books", folder: "/b" });
});

test("a torrent taken back in did not get the label", () => {
  const { picks } = setup(61);
  picks.all();
  picks.flip(2, row(2));
  const sent = picks.now.value;
  picks.relabel(sent, { tag: "a", on: true });
  expect(worn(picks.now.value, null, "tag", "a")).toBe(true);
  picks.flip(2, row(2));
  expect(worn(picks.now.value, null, "tag", "a")).toBe(false);
  picks.relabel(sent, { tag: "a", on: true });
  expect(worn(picks.now.value, null, "tag", "a")).toBe(false);
});

test("a tick says all, some or none, for rows and for filters", () => {
  const { list, picks } = setup(61);
  picks.only(1, { ...row(1), tags: ["a", "b"], category: "x" });
  picks.flip(2, { ...row(2), tags: ["a"], category: "x" });
  expect(["a", "b", "c"].map((x) => worn(picks.now.value, null, "tag", x))).toEqual([true, "mixed", false]);
  expect(worn(picks.now.value, null, "category", "x")).toBe(true);

  const facets = { uncategorized: 0, category: { x: 61 }, tag: { a: 61, b: 4 } } as unknown as Facets;
  picks.all();
  expect(["a", "b", "c"].map((x) => worn(picks.now.value, facets, "tag", x))).toEqual([true, "mixed", false]);
  expect(worn(picks.now.value, facets, "category", "x")).toBe(true);
  // Counted without the tag filter: 61 have "a", but not the same 61.
  list.filters.value = [{ field: "tag", value: "b" }];
  picks.all();
  expect(["a", "b"].map((x) => worn(picks.now.value, facets, "tag", x))).toEqual(["mixed", true]);
});

test("a checked torrent may be stopped, and one that only seeds has nothing to download", () => {
  const { picks } = setup(5);
  const of = (over: Partial<Torrent>) => {
    picks.only(1, { ...row(1), progress: 0.5, state: "downloading", ...over });
    const now = picks.now.value;
    const [one] = now.by === "rows" ? now.rows.values() : [];
    return [one?.stopped, one?.done];
  };
  expect(of({})).toEqual([false, false]);
  expect(of({ state: "stopped" })).toEqual([true, false]);
  expect(of({ state: "checking_files" })).toEqual([null, false]);
  expect(of({ state: "stopped", seed_only: true })).toEqual([true, true]);
});

test("trackers are changed here only", () => {
  const rows = (...agents: string[]): Selection => ({
    by: "rows",
    rows: new Map(agents.map((agent, i) => [String(i), { agent } as Picked])),
  });
  expect(trackersOf(rows("local-hoard"))).toBe("one");
  expect(trackersOf(rows("nas-hoard"))).toBeNull();
  expect(trackersOf(rows("nas-hoard", "nas-race"))).toBeNull();
  expect(trackersOf(rows("nas-hoard", "local-hoard"))).toBe("several");
});

test("a torrent that left the list is no longer selected, unless filters may hide it", () => {
  const { list, picks } = setup(3);
  const without = (n: number) => {
    list.rows.value = list.rows.value.filter((r) => r.info_hash !== `h${n}`);
    list.filtered.value = list.rows.value.length;
    list.pages.value++;
  };
  picks.only(0, row(0));
  picks.flip(1, row(1));
  without(0);
  expect(hashes(picks)).toEqual(["h1"]);
  list.filters.value = [{ field: "state", value: "seeding" }];
  picks.only(0, row(1));
  without(1);
  expect(hashes(picks)).toEqual(["h1"]);
  list.filters.value = [];
  picks.only(0, row(2));
  // The list goes on past what is held.
  list.rows.value = [];
  list.filtered.value = 900;
  list.pages.value++;
  expect(hashes(picks)).toEqual(["h2"]);
  list.filtered.value = 0;
  list.pages.value++;
  expect(countOf(picks.now.value)).toBe(0);
});
