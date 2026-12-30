import { beforeAll, expect, test, vi } from "vitest";
import type { Detail, Torrent, TrackerState } from "../src/api/types";
import { loadLanguage } from "../src/i18n";
import { announces, cleaned, hostOf, narrower, placeIn, rowOf } from "../src/state/detail";
import { torrentList } from "../src/state/list";
import { onePick, torrentPicks } from "../src/state/selection";

beforeAll(async () => {
  (globalThis as { document?: unknown }).document = { documentElement: {} };
  await loadLanguage("en");
});

const HASH = "a".repeat(40);

test("an address names one copy of a torrent", () => {
  expect(placeIn(`#/hoard/${HASH}/local-hoard`)).toEqual({ hash: HASH, agent: "local-hoard" });
  expect(placeIn(`#/hoard/${HASH.toUpperCase()}/my%20node-hoard`)).toEqual({ hash: HASH, agent: "my node-hoard" });
  for (const address of ["", "#/hoard", `#/hoard/${HASH}`, "#/hoard/nope/local-hoard", `#/hoard/${HASH}/%E0%A4%A`])
    expect(placeIn(address)).toBeNull();
});

test("nothing of a passkey is shown", () => {
  expect(hostOf("https://tracker.example.org:443/SECRET/announce?passkey=SECRET")).toBe("tracker.example.org");
  expect(hostOf("udp://user:SECRET@open.example.com:80")).toBe("open.example.com");
  expect(hostOf("http://[2001:db8::1]:80/SECRET")).toBe("[2001:db8::1]");
  expect(hostOf("SECRET")).toBe("?");
  expect(cleaned("error sending request for url (https://t.example.org/SECRET/announce): timed out")).not.toContain("SECRET");
});

test("a tracker nobody has spoken to is not said to work", () => {
  const of = (status: "ok" | "error" | "never", next_announce: number): TrackerState => ({
    url: "",
    endpoints: [{ status, message: "", last_announce: -1, next_announce }],
  });
  expect(announces(of("never", -1)).text).toBe("Not announced yet");
  expect(announces({ url: "", endpoints: [] }).text).toBe("Not announced yet");
  expect(announces(of("ok", 2280)).text).toBe("Working, 38 min to next");
  expect(announces(of("ok", 5)).text).toBe("Working, 1 min to next");
  expect(announces(of("ok", 0)).text).toBe("Working, announcing now");
  expect(announces(of("error", -1))).toMatchObject({ bad: true, text: "Error" });
});

test("the narrower limit holds, and 0 is none", () => {
  expect([narrower(0, 0), narrower(5, 0), narrower(0, 7), narrower(5, 7), narrower(9, 7)]).toEqual([0, 5, 7, 5, 7]);
});

const at = { hash: HASH, agent: "local-hoard" };
const held = { info_hash: HASH, agent: "local-hoard", name: "old", files_absent: true, tags: ["b"], category: "" } as Torrent;
const detail = { name: "new", state: "stopped", progress: 1, tag_since: { b: 1, a: 2 }, category: "books" } as unknown as Detail;

test("the details complete the row of the list", () => {
  expect(rowOf(at, null)).toBeNull();
  expect(rowOf(at, null, held)).toBe(held);
  expect(rowOf(at, detail, held)).toMatchObject({ name: "new", tags: ["a", "b"], files_absent: true });
  expect(rowOf(at, detail)).toMatchObject({ info_hash: HASH, files_absent: false });
});

test("the open torrent is acted on alone, whatever the list has selected", () => {
  const list = torrentList(async () => ({ total: 0, filtered: 0, rows: [], facets: null }));
  const picks = torrentPicks(list, "hoard");
  const other = { ...held, info_hash: "b".repeat(40) };
  picks.only(0, other);
  const dropped = vi.fn();
  const one = onePick(picks, dropped);
  const row = rowOf(at, detail);
  if (!row) throw new Error("no row");
  one.follow(row);
  const before = one.now.value;
  // Read again, and nothing changed: what is open for it must not start over.
  one.follow({ ...row });
  expect(one.now.value).toBe(before);
  one.relabel(before, { category: "videos" });
  const names = (s: typeof before) => (s.by === "rows" ? [...s.rows.values()].map((r) => r.category) : null);
  expect(names(one.now.value)).toEqual(["videos"]);
  expect(names(picks.now.value)).toEqual([""]);
  one.drop(before);
  expect(dropped).toHaveBeenCalledOnce();
  expect(names(picks.now.value)).toEqual([""]);
});
