import { expect, test } from "vitest";
import type { Engine } from "../src/api/types";
import { layer } from "../src/pages/overview/graph";
import { byRole, history } from "../src/state/roles";

function engine(id: string, role: string, upload: number, ratio: [number, number] | null): Engine {
  return {
    id,
    role,
    listening: true,
    stats: {
      torrents: 10,
      with_peers: 1,
      uploading: 1,
      upload_rate: upload,
      download_rate: 1,
      peers: 2,
      seed_size: ratio ? 100 : null,
    },
    figures: { ratio_uploaded: ratio?.[0] ?? null, ratio_base: ratio?.[1] ?? null },
  };
}

const fleet = [
  engine("race", "race", 5, null),
  engine("hoard", "hoard", 10, [100, 100]),
  engine("vpn2", "hoard", 30, [900, 300]),
];

test("the engines of a role are added up, the ratio from the sums", () => {
  const { race, hoard } = byRole(fleet);
  expect(hoard).toMatchObject({ engines: 2, torrents: 20, upload: 40, peers: 4, seedSize: 200 });
  expect(hoard.ratio).toBe(2.5);
  expect(race).toMatchObject({ upload: 5, seedSize: null, ratio: null });
});

test("a role without an engine is all zeros", () => {
  expect(byRole([]).race).toMatchObject({ engines: 0, torrents: 0, upload: 0, ratio: null });
});

test("extra engines join the history of their role, by time", () => {
  const samples = [
    { ts: 60, race_upload_rate: 3, hoard_upload_rate: 4 },
    { ts: 30, race_upload_rate: 1, hoard_upload_rate: 2 },
  ];
  const extra = { vpn2: [{ ts: 60, upload_rate: 10 }, { ts: 90, upload_rate: 99 }] };
  expect(history(samples, extra, fleet)).toEqual([
    { ts: 30, race: 1, hoard: 2 },
    { ts: 60, race: 3, hoard: 14 },
  ]);
});

test("a layer closes on the axis under its first and last points", () => {
  const points = [
    { ts: 0, race: 0, hoard: 5 },
    { ts: 10, race: 0, hoard: 10 },
  ];
  const { line, area } = layer(points, (p) => p.hoard, 0, 10, 10);
  expect(line).toBe("M0.0,50.0L1000.0,0.0");
  expect(area).toBe("M0.0,50.0L1000.0,0.0L1000.0,100L0.0,100Z");
});
