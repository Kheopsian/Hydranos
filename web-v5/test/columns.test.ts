import { expect, test, vi } from "vitest";
import type { Torrent } from "../src/api/types";
import { choose, chosen, ordered, shifted, USUAL } from "../src/state/columns";
import { receive } from "../src/state/settings";

const sent = vi.hoisted(() => vi.fn(async (_path: string, _init?: RequestInit) => ({})));
vi.mock("../src/api/client", () => ({ api: sent, access: { value: "signed_in" } }));
const { columnsOf } = await import("../src/ui/torrents/columns");

/** What the hoard list draws in a column. */
function cell(id: string, row: Partial<Torrent>) {
  receive({ columns_hoard: [id] });
  return columnsOf("hoard").columns[0]?.cell(row as Torrent);
}

test("each library has its own columns, and what this version does not know is left out", () => {
  receive({});
  expect(chosen("hoard")).toBeNull();
  expect(ordered("hoard").slice(0, USUAL.length)).toEqual(USUAL);
  receive({ columns_hoard: ["ratio", "moon", "links", "ratio"], columns_race: ["links", "size"] });
  expect(chosen("hoard")).toEqual(["ratio", "links"]);
  expect(chosen("race")).toEqual(["size"]);
  expect(ordered("hoard").slice(0, 3)).toEqual(["ratio", "links", "size"]);
  expect(ordered("race")).not.toContain("links_outside");
});

test("no column at all is a choice too, and the usual ones come back", async () => {
  receive({});
  await choose("race", []);
  expect(chosen("race")).toEqual([]);
  await choose("race", null);
  expect(chosen("race")).toBeNull();
  expect(JSON.parse(String(sent.mock.lastCall?.[1]?.body))).toEqual({ columns_race: null });
});

test("a column moves one step, and not past the ends", () => {
  expect(shifted(["size", "ratio", "tags"], "tags", -1)).toEqual(["size", "tags", "ratio"]);
  expect(shifted(["size", "ratio"], "size", -1)).toEqual(["size", "ratio"]);
  expect(shifted(["size", "ratio"], "ratio", 1)).toEqual(["size", "ratio"]);
});

test("the hardlinks of a file do not count the file itself", () => {
  const links = (link_count: number) => cell("links", { link_count, links_checked_at: 1 });
  expect([links(0), links(1), links(3)]).toEqual(["0", "0", "2"]);
  expect(cell("links", {})).toBe("–");
});

test("a swarm no tracker counted is not a swarm of 0", () => {
  for (const [id, field] of [["seeds", "num_seeds"], ["swarm_seeds", "swarm_seeds"], ["swarm_leechers", "swarm_leechers"]] as const) {
    expect(cell(id, { [field]: 0, swarm_counted: false })).toBe("–");
    expect(cell(id, { [field]: 0, swarm_counted: true })).toBe("0");
    // An older node does not say.
    expect(cell(id, { [field]: 7 })).toBe("7");
  }
});
