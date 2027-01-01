import { expect, test } from "vitest";
import { momentAt, raceOf, type RaceEvent, type Snapshot, thin } from "../src/state/timeline";

const event = (event: string, ts: number, more: Partial<RaceEvent> = {}): RaceEvent => ({
  ts, event, size: 1000, download_time: 0, upload_total: 5, download_total: 10, ...more,
});
/** `peers` as { ip: progress }, each sending 10. */
const look = (ts: number, progress: number, peers: Record<string, number> = {}): Snapshot => ({
  ts, progress, download_rate: ts,
  peers_json: JSON.stringify(Object.entries(peers).map(([ip, p]) => ({ ip, client: "", dl_speed: 10, progress: p }))),
});

test("the place counts the racers seen whole before it, not the seeds", () => {
  const race = raceOf({
    events: [event("added", 102), event("completed", 130, { download_time: 30, upload_total: 5, download_total: 10 })],
    snapshots: [
      look(105, 0.1, { seed: 1, a: 0.5, b: 0.2, silent: 0 }),
      look(110, 0.4, { seed: 1, a: 1, b: 0.6, late_seed: 1 }),
      look(120, 0.8, { a: 1, b: 1, c: 0.3 }),
    ],
  }, 100);
  expect(race?.place).toEqual({ n: 3, of: 4 });
  expect([race?.first, race?.before]).toEqual([10, 20]);
  expect(race?.finish).toEqual({ took: 30, average: 1000 / 30, ratio: 0.5 });
  expect(race?.drawn.map((r) => r.finished)).toEqual([10, 20, null]);
  expect(race?.peak).toBe(120);
  expect(race?.missed).toBe(false);
});

test("a race that ended between two looks has no peak to tell", () => {
  const race = raceOf({ events: [event("added", 100), event("completed", 101, { download_time: 1 })], snapshots: [{ ...look(101, 0.5), download_rate: 0 }] }, 100);
  expect(race).toMatchObject({ peak: 0, missed: true, finish: { average: 1000 } });
});

test("added again, it is a new race, and what comes after its finish is left out", () => {
  const race = raceOf({
    events: [event("added", 0), event("completed", 50, { download_time: 50 }), event("added", 1000),
      event("completed", 1020, { download_time: 21 }), event("completed", 9000, { download_time: 8001 })],
    snapshots: [look(10, 0.5, { old: 0.5 }), look(1005, 0.5), look(8990, 0.9)],
  }, 999);
  expect(race?.moments.map((m) => m.at)).toEqual([6]);
  expect(race?.finish?.took).toBe(21);
  expect(race?.place).toBeNull();
});

test("a race still on has no place, and an unreadable look has no peers", () => {
  const race = raceOf({ events: [event("added", 10)], snapshots: [look(15, 0.2, { a: 0.4 }), { ...look(20, 0.3), peers_json: "{" }] }, 9);
  expect(race?.finish).toBeNull();
  expect(race?.place).toBeNull();
  expect(race?.others).toBe(1);
  expect(race?.moments[1]?.senders).toEqual([]);
  expect(raceOf({ events: [], snapshots: [] }, 0)).toBeNull();
});

test("a long race is thinned and keeps its end; a moment is the closest one", () => {
  const all = Array.from({ length: 1001 }, (_, i) => i);
  expect(thin(all, 100).length).toBeLessThanOrEqual(101);
  expect(thin(all, 100).at(-1)).toBe(1000);
  const race = raceOf({ events: [event("added", 0)], snapshots: [look(5, 0.1), look(10, 0.2), look(15, 0.3)] }, 0);
  expect(momentAt(race?.moments ?? [], 11)?.at).toBe(10);
});

test("a racer that comes back keeps its line, and two clients of one address are two", () => {
  const at = (ts: number, peers: [client: string, progress: number][]) => ({
    ...look(ts, 0.5),
    peers_json: JSON.stringify(peers.map(([client, progress]) => ({ ip: "one", client, dl_speed: 1, progress }))),
  });
  const race = raceOf(
    { events: [event("added", 0)], snapshots: [at(5, [["seed", 1], ["a", 0.2]]), at(10, [["a", 0]]), at(15, [["a", 0.6]])] },
    0,
  );
  expect(race?.others).toBe(1);
  expect(race?.first).toBeNull();
  expect(race?.drawn[0]?.points.map((p) => p.progress)).toEqual([0.2, 0.6]);
});

test("files found on the disk are no race, and an older race is not this one", () => {
  const events = [event("added", 100), event("completed", 112, { download_time: 12, download_total: 0 })];
  const race = raceOf({ events, snapshots: [look(105, 0.5)] }, 100);
  expect([race?.found, race?.finish, race?.place]).toEqual([true, null, null]);
  expect(raceOf({ events, snapshots: [] }, 5000)).toBeNull();
});
