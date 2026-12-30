import { expect, test } from "vitest";
import type { Torrent } from "../src/api/types";
import { secondsLeft, underWay } from "../src/state/running";

const row = (more: Partial<Torrent>) =>
  ({ state: "downloading", progress: 0.5, total_size: 1000, download_rate: 10, added_time: 1, info_hash: "a", ...more }) as Torrent;

test("only what still downloads is under way, the latest first", () => {
  const late = row({ added_time: 5 });
  const early = row({});
  const twin = row({ info_hash: "b" });
  expect(underWay([twin, early, row({ state: "seeding", progress: 1 }), row({ progress: 1 }), late])).toEqual([late, early, twin]);
});

test("the time left is unknown without a speed", () => {
  expect(secondsLeft(row({}))).toBe(50);
  expect(secondsLeft(row({ download_rate: 0 }))).toBeNull();
});
