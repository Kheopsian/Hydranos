import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { limitOf, numberOf, readForced, readLimits, readOrder } from "../src/state/limits";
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
  expect([-2, -1, 0, 1.5].map((v) => limitOf("share_limits", v).mode)).toEqual(["engine", "none", "own", "own"]);
  for (const v of [-2, -1, 0, 1.5]) expect(numberOf("ratio_limit", limitOf("share_limits", v))).toBe(v);
  for (const v of [0, 512]) expect(numberOf("up_kib", limitOf("limits", v))).toBe(v);
  expect(numberOf("up_kib", { mode: "keep", amount: "9" })).toBeUndefined();
});

test("what makes no sense is not sent", () => {
  // 0 KiB/s would mean no limit, the opposite of what was typed.
  for (const amount of ["", " ", "abc", "-5", "0", "0.4"])
    expect(numberOf("down_kib", { mode: "own", amount })).toBeNull();
  expect(numberOf("seeding_time_limit", { mode: "own", amount: "90.7" })).toBe(90);
});

test("the limits read are those of the selected copy", async () => {
  answers.mockReturnValue({
    copies: [
      { engine: "race", up_kib: 1, down_kib: 1 },
      { engine: "hoard", up_kib: 0, down_kib: 300 },
    ],
  });
  expect(await readLimits("limits", row("a"))).toEqual({
    up_kib: { mode: "none", amount: "" },
    down_kib: { mode: "own", amount: "300" },
  });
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
