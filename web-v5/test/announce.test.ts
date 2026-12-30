import { expect, test } from "vitest";
import { stacked, type TrackerFigures, type TrackerRow, trackersOf } from "../src/state/announce";

const row = (host: string, more: Partial<TrackerRow> = {}) => ({ host, torrents: 1, status: "ok", ...more }) as TrackerRow;
const figures = (engine: string, tracker: string, n: number) =>
  ({ engine, tracker, upload_rate: n, download_rate: 0, cum_uploaded: n * 10, cum_downloaded: n, seed_size: n }) as TrackerFigures;

test("the worst an engine says of a tracker holds, and its errors add up", () => {
  const [one] = trackersOf(
    [row("a")],
    {
      hoard: { hosts: { a: { severity: "amber", errors: [{ class: "dns", count: 1 }, { class: "timeout", count: 5 }] } } },
      race: { hosts: { a: { severity: "red", verify: { verdict: "v6_missing" } } } },
      // The daemon puts its totals beside the engines.
      badges: {},
    },
    [figures("hoard", "a", 3), figures("race", "a", 4), figures("race", "b", 9)],
  );
  expect(one).toMatchObject({ standing: "red", errors: 6, unlisted: "v6", upload: 7, uploaded: 70, downloaded: 7 });
  expect(one?.faults).toEqual([{ engine: "hoard", classes: [{ class: "timeout", count: 5 }, { class: "dns", count: 1 }] }]);
});

test("without an alert, a tracker stands as its last answer", () => {
  const got = trackersOf([row("a"), row("b", { status: "error" }), row("c", { status: "never" }), row("d")], {
    hoard: { hosts: { b: { severity: "none" }, d: { severity: "muted" } } },
  }, []);
  expect(got.map((x) => x.standing)).toEqual(["ok", "failing", "never", "muted"]);
});

test("the engines of a role are added up in the graph", () => {
  const role = (engine: string) => (engine === "race" ? "race" : "hoard");
  const rows = [["vpn1", 2, 5], ["hoard", 1, 3], ["hoard", 2, 4], ["race", 2, 7]] as const;
  expect(stacked(rows.map(([engine, ts, upload_rate]) => ({ engine, ts, upload_rate })), role)).toEqual([
    { ts: 1, race: 0, hoard: 3 },
    { ts: 2, race: 7, hoard: 9 },
  ]);
});
