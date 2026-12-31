import { beforeEach, expect, test, vi } from "vitest";
import { announcesOf, BARS, cache, eventBars, type Measured, moved, noteCache, readPast, smooth, stepOf, verdict, volumes } from "../src/state/benchmark";
import { byteUnit, pathOf, topOf } from "../src/ui/chart";

const sample = (ts: number, more: Partial<Measured> = {}): Measured => ({ ts, race_upload_rate: 0, hoard_upload_rate: 0, ...more });
const side = (avg: number) => ({ avg, max: avg, p95: avg });

test("adds up what was sent, and a hole counts as one step", () => {
  const points = [0, 10, 20, 30, 1000, 1010].map((ts) => ({ ts, race: 2, hoard: 1 }));
  const bars = volumes(points, 0, 2000);
  expect(bars).toHaveLength(BARS);
  expect(bars.reduce((n, b) => n + b.race, 0)).toBe(100);
  expect(bars[0]).toEqual({ race: 60, hoard: 30 });
  expect(bars[10]).toEqual({ race: 40, hoard: 20 });
});

test("counts the race events in their part of the span, the last second with them", () => {
  const bars = eventBars([{ ts: 0, event: "added" }, { ts: 100, event: "completed" }, { ts: 50, event: "other" }], 0, 100);
  expect(bars[0]).toEqual([1, 0, 0]);
  expect(bars[BARS - 1]).toEqual([0, 1, 0]);
  expect(bars.flat().reduce((a, b) => a + b)).toBe(2);
});

test("smooths over the time before a point", () => {
  const points = [0, 100, 200, 300].map((ts, i) => ({ ts, value: i * 10 }));
  expect(smooth(points, 100).map((p) => p.value)).toEqual([0, 5, 15, 25]);
});

test("smoothing never ends under 0", () => {
  const points = [0.1, 0.7, 0.2, 0, 0, 0].map((value, ts) => ({ ts, value }));
  expect(smooth(points, 1).every((p) => p.value >= 0)).toBe(true);
});

test("the shortest span asks for points that the other engines match", async () => {
  const asked: string[] = [];
  for (const store of ["localStorage", "sessionStorage"]) vi.stubGlobal(store, { getItem: () => null });
  vi.stubGlobal("fetch", async (url: string) => (asked.push(url), new Response("[]")));
  await readPast("15m", []);
  await readPast("30d", []);
  vi.unstubAllGlobals();
  expect(asked.map((u) => /points=(\d+)/.exec(u)?.[1])).toEqual(["150", "150", undefined, "600", "600", undefined]);
});

test("the usual step does not mind a hole", () => {
  expect(stepOf([0, 5, 10, 900, 905].map((ts) => ({ ts })))).toBe(5);
  expect(stepOf([])).toBe(0);
});

test("judges the announces by the last minute", () => {
  const now = { hoard_announce_concurrency: 10, hoard_announce_needed: 100, hoard_announce_rate: 80 };
  const got = announcesOf([sample(0, { ...now, hoard_announce_rate: 900 }), sample(290, now), sample(295, { ...now, hoard_announce_late: 5, hoard_announce_lag_p90: 400 })]);
  expect(got).toMatchObject({ rate: 80, pace: "bad", late: 5, delay: "bad" });
  expect(announcesOf([sample(0)])).toBeNull();
  expect(announcesOf([])).toBeNull();
  expect(announcesOf([sample(0, { ...now, hoard_announce_rate: 99 })])).toMatchObject({ pace: "good", delay: "good" });
});

const counters = (hits: number, reads: number, issued = 0, wasted = 0) => ({ hits, reads, prefetch_issued: issued, prefetch_wasted: wasted, bytes: 0, budget_bytes: 0 });
beforeEach(() => noteCache(counters(-1, 0), 0));

test("the read cache is that of the last minute, and starts again with the daemon", () => {
  noteCache(counters(1000, 1000), 1_000_000);
  noteCache(counters(1090, 1010, 10, 1), 1_030_000);
  expect(cache.value).toEqual({ hit: 0.9, wasted: 0.1 });
  noteCache(counters(5, 5), 1_031_000);
  expect(cache.value).toEqual({ hit: null, wasted: null });
});

test("says what got better", () => {
  expect(moved({ p1: side(100), p2: side(120) })).toBeCloseTo(0.2);
  expect(moved({ p1: side(0), p2: side(5) })).toBeNull();
  expect(moved({ p1: side(0), p2: side(0) })).toBe(0);
  expect(verdict("race_upload_rate", 0.2)).toBe("better");
  expect(verdict("iowait_pct", 0.2)).toBe("worse");
  expect(verdict("arc_size_bytes", 0.2)).toBeNull();
  expect(verdict("race_upload_rate", 0.005)).toBeNull();
  expect(verdict("race_upload_rate", null)).toBeNull();
});

test("rounds the top of the scale", () => {
  expect(topOf(312)).toBe(400);
  expect(topOf(100)).toBe(100);
  expect(topOf(300 * 2 ** 20, byteUnit(300 * 2 ** 20))).toBe(400 * 2 ** 20);
  expect(topOf(0)).toBeGreaterThan(0);
});

test("breaks the line where nothing was measured", () => {
  const points = [0, 10, 20, 500, 510].map((ts) => ({ ts, value: 1 }));
  expect(pathOf(points, 0, 1000, 1, 10).match(/M/g)).toHaveLength(2);
  expect(pathOf([{ ts: 0, value: null }, { ts: 10, value: 1 }], 0, 1000, 1, 10)).toBe("M10.0,0.0");
});
