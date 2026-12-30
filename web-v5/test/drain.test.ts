import { expect, test } from "vitest";
import { type Drain, draftOf, heldBy, markOf, policyOf, quotaOf, type RaceDisk } from "../src/state/drain";

const disk = (more: Partial<RaceDisk> = {}) =>
  ({
    id: "/data/race", quota: null, enabled: true, high_watermark: 90, low_watermark: 75,
    inherited: true, trim_after_drain: false, ...more,
  }) as RaceDisk;

test("only what changed is sent", () => {
  const d = disk();
  expect(policyOf(d, draftOf(d))).toEqual({});
  expect(policyOf(d, { ...draftOf(d), quota: "1500", trim: true })).toEqual({ quota_gb: 1500, trim_after_drain: true });
  expect(policyOf(d, { ...draftOf(d), high: "85", inherited: false })).toEqual({
    high_watermark: 85,
  });
  // The daemon stores 2.01 GB one byte short.
  const cut = disk({ quota: 2009999999 });
  expect([draftOf(cut).quota, policyOf(cut, draftOf(cut))]).toEqual(["2.01", {}]);
  // No marks in the config: the rest can still be saved.
  const none = disk({ high_watermark: 0, low_watermark: 0 });
  expect(policyOf(none, { ...draftOf(none), trim: true })).toEqual({ trim_after_drain: true });
  const own = disk({ inherited: false, quota: 5e11 });
  expect(policyOf(own, { ...draftOf(own), inherited: true, quota: "" })).toEqual({ inherit: true, quota_gb: 0 });
});

test("marks that would drain for ever, and what is no number, are not sent", () => {
  const d = disk();
  for (const wrong of [{ low: "90" }, { low: "95" }, { high: "101" }, { low: "0" }, { high: "8.5" }, { high: "" }, { quota: "1 TB" }])
    expect(policyOf(d, { ...draftOf(d), inherited: false, ...wrong }), JSON.stringify(wrong)).toBeNull();
  expect([markOf(" 80 "), quotaOf("1,5"), quotaOf(""), quotaOf("-1")]).toEqual([80, 1.5e9, 0, null]);
});

test("a disk is held by what its last drain of the day left, once", () => {
  const line = (timestamp: number, stuck: number, volume = "/a") => ({ timestamp, volume, stuck, unfinished: 0 }) as Drain;
  const now = 1_000_000;
  expect([...heldBy([line(now - 60, 2), line(now - 120, 3)], now)].map(([v, d]) => [v, d.stuck])).toEqual([["/a", 2]]);
  // The last one cleared it, or it is too old to tell.
  expect(heldBy([line(now - 120, 3), line(now - 60, 0)], now).size).toBe(0);
  expect(heldBy([line(now - 90_000, 3)], now).size).toBe(0);
});
