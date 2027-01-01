import { expect, test, vi } from "vitest";
import { choose, chosen, ordered, shifted, USUAL } from "../src/state/columns";
import { receive } from "../src/state/settings";

const sent = vi.hoisted(() => vi.fn(async (_path: string, _init?: RequestInit) => ({})));
vi.mock("../src/api/client", () => ({ api: sent }));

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
