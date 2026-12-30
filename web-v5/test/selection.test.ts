import { expect, test, vi } from "vitest";
import type { Torrent, TorrentPage } from "../src/api/types";
import { torrentList } from "../src/state/list";
import { asBody, countOf, has, torrentPicks } from "../src/state/selection";

const row = (n: number, agent = "local-hoard") =>
  ({ info_hash: `h${n}`, agent, name: `torrent ${n}`, total_size: n }) as Torrent;

function setup(size: number) {
  const ask = vi.fn(async (q: URLSearchParams): Promise<TorrentPage> => {
    const from = Number(q.get("offset"));
    const n = Math.min(Number(q.get("limit")), size - from);
    return { total: size, filtered: size, rows: Array.from({ length: n }, (_, i) => row(from + i)), facets: null };
  });
  const list = torrentList(ask);
  list.rows.value = Array.from({ length: Math.min(200, size) }, (_, i) => row(i));
  list.filtered.value = size;
  return { ask, list, picks: torrentPicks(list) };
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
