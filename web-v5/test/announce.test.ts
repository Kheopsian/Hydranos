import { expect, test } from "vitest";
import { cleaned, once } from "../src/state/detail";
import { hostTyped, smallOnes, stacked, type TrackerFigures, type TrackerRow, trackersOf } from "../src/state/announce";

const row = (host: string, more: Partial<TrackerRow> = {}) => ({ host, torrents: 1, status: "ok", interval_seen_at: null, ...more }) as TrackerRow;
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
  expect(one).toMatchObject({ standing: "red", errors: 6, unlisted: { engine: "race", family: "v6" }, upload: 7, uploaded: 70, downloaded: 7 });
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

test("a tracker that answered once is not one that never did", () => {
  const rows = [row("a", { status: "error", interval_seen_at: 5 }), row("b", { status: "never", interval_seen_at: 5 }), row("c", { status: "never", muted: true })];
  expect(trackersOf(rows, {}, []).map((x) => x.standing)).toEqual(["ok", "ok", "muted"]);
});

test("what could not be read is not taken for nothing", () => {
  const [one] = trackersOf([row("SECRET@a.example.org")], null, null);
  expect(one).toMatchObject({ errors: null, upload: null, uploaded: null, name: "a.example.org" });
});

test("the daemon's marks are left out of what a tracker said", () => {
  expect(once(cleaned("v4: <url>): operation timed out | v6: <url>): operation timed out"))).toBe("operation timed out");
  expect(cleaned("<url> 429 Too Many Requests:")).toBe("429 Too Many Requests");
  expect(once("v4: a | v6: b")).toBe("v4: a | v6: b");
});

test("only small trackers with nothing set by hand are offered for hiding", () => {
  const plain = { ip_mode: "auto", passkey_set: false, hidden: false };
  const all = trackersOf(
    [
      row("a", plain),
      row("b", { ...plain, passkey_set: true }),
      row("c", { ...plain, ip_mode: "v4" }),
      row("d", { ...plain, hidden: true }),
      row("e", { ...plain, torrents: 2 }),
    ],
    {},
    [],
  );
  expect(smallOnes(all, 2)).toEqual(["a"]);
});

test("a host is read from an address, and nothing else of it is kept", () => {
  expect(hostTyped("https://user:pw@Tracker.Example.org:443/SECRET/announce?passkey=x")).toBe("tracker.example.org");
  expect(hostTyped(" tracker.example.org ")).toBe("tracker.example.org");
  for (const wrong of ["", "a b", "https://", "-x"]) expect(hostTyped(wrong), wrong).toBe("");
});
