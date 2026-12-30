import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { changesOf, limitOf, numberOf, readForced, readLimits, readOrder } from "../src/state/limits";
import type { Picked } from "../src/state/selection";

const row = (hash: string, agent = "local-hoard") => ({ hash, agent }) as Picked;
const answers = vi.fn<(path: string) => unknown>();

beforeEach(() => {
  const store = { getItem: () => null, setItem() {}, removeItem() {} };
  vi.stubGlobal("sessionStorage", store);
  vi.stubGlobal("localStorage", store);
  vi.stubGlobal("fetch", async (path: string) => new Response(JSON.stringify(answers(path))));
});
afterEach(() => {
  vi.unstubAllGlobals();
  answers.mockReset();
});

test("limits go to the daemon's numbers and back", () => {
  expect([0, 512].map((v) => limitOf("limits", v).mode)).toEqual(["none", "own"]);
  expect([-2, -1, 1.5].map((v) => limitOf("share_limits", v).mode)).toEqual(["engine", "none", "own"]);
  for (const v of [-2, -1, 1.5]) expect(numberOf("ratio_limit", limitOf("share_limits", v))).toBe(v);
  for (const v of [0, 512]) expect(numberOf("up_kib", limitOf("limits", v))).toBe(v);
});

test("what could be read another way is not sent", () => {
  // A limit of 0 or 1 minute instead of 1,440 would have the torrent removed.
  for (const amount of ["", " ", "abc", "-5", "0", "0.5", "1,440", "1 440", "1e3"])
    for (const key of ["down_kib", "seeding_time_limit"] as const)
      expect(numberOf(key, { mode: "own", amount })).toBeNull();
  expect(numberOf("seeding_time_limit", { mode: "own", amount: " 1440 " })).toBe(1440);
  expect(numberOf("ratio_limit", { mode: "own", amount: "1,5" })).toBe(1.5);
  expect(numberOf("ratio_limit", { mode: "own", amount: "0" })).toBeNull();
});

test("only what was changed is sent, and a small limit is not lifted", async () => {
  answers.mockReturnValue({
    copies: [
      { engine: "race", upload_limit: 1024, download_limit: 1024 },
      { engine: "hoard", upload_limit: 512, download_limit: 0 },
    ],
  });
  const was = await readLimits("limits", row("a"));
  expect(was).toEqual({ up_kib: { mode: "own", amount: "0.5" }, down_kib: { mode: "none", amount: "" } });
  if (!was) return;
  expect(changesOf(was, was)).toEqual({});
  expect(changesOf(was, { ...was, down_kib: { mode: "own", amount: "300" } })).toEqual({ down_kib: 300 });
  expect(changesOf(was, { ...was, down_kib: { mode: "own", amount: "" } })).toBeNull();
  expect(changesOf({}, { up_kib: { mode: "keep", amount: "9" } })).toEqual({});
  expect(await readLimits("limits", row("a", "nas-hoard"))).toBeNull();
});

test("a setting some torrents have is mixed, and unknown when one cannot be read", async () => {
  answers.mockImplementation((path) => ({
    copies: [{ engine: "hoard", sequential: true, first_last_piece: path.includes("/a/"), seed_only: false }],
  }));
  expect(await readOrder([row("a"), row("b")])).toEqual({
    sequential: true,
    first_last_piece: "mixed",
    seed_only: false,
  });
  expect(await readOrder([row("a"), row("b", "nas-hoard")])).toBeNull();
  expect(await readOrder(Array.from({ length: 51 }, (_, i) => row(`h${i}`)))).toBeNull();
});

test("forced torrents are read from each engine", async () => {
  answers.mockImplementation((path) => ({ pinned: path.includes("/hoard/") ? ["a"] : [] }));
  expect(await readForced([row("a")])).toBe(true);
  expect(await readForced([row("a"), row("a", "local-vpn1")])).toBe("mixed");
  expect(await readForced([row("a", "nas-hoard")])).toBeNull();
});
