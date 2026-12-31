import { expect, test, vi } from "vitest";
import type { Torrent } from "../src/api/types";

const heard = new Map<string, ((data: unknown) => void)[]>();
vi.mock("../src/api/stream", () => ({
  status: { value: { engines: [{ id: "race", role: "race" }, { id: "hoard", role: "hoard" }] } },
  onFrame: (name: string, on: (data: unknown) => void) => {
    heard.set(name, [...(heard.get(name) ?? []), on]);
    return () => {};
  },
}));
vi.mock("../src/api/client", () => ({ api: () => new Promise(() => {}) }));
vi.stubGlobal("document", { hidden: false, addEventListener() {}, removeEventListener() {} });
const { libraries } = await import("../src/state/libraries");

test("the figures of a role stay out of the other list", () => {
  const stops = Object.values(libraries).map((l) => l.watch());
  for (const { role, list } of Object.values(libraries))
    list.rows.value = [{ info_hash: "h", agent: `local-${role}`, state: "seeding", upload_rate: 0, progress: 1 } as Torrent];
  const torrents = [{ info_hash: "h", status: 3, upload_rate: 7, download_rate: 0, peers_connected: 1, progress: 1 }];
  for (const on of heard.get("stats_snapshot") ?? []) on({ mode: "race", torrents });
  expect(libraries.race.list.rows.value[0]?.upload_rate).toBe(7);
  expect(libraries.hoard.list.rows.value[0]?.upload_rate).toBe(0);
  for (const stop of stops) stop();
});
