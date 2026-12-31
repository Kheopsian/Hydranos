import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { linkSpeed } from "../src/format";
import { canTest, measured, ofTheWeek, readSpeedTests, runSpeedTest, speedTests, testDone, testFailed, testing } from "../src/state/speed-test";

const run = (ts: number) => ({ ts, ul_mbps: 900, dl_mbps: 9400, ul_torrent_mbps: 0, dl_torrent_mbps: 0 });
let answers: Record<string, [number, unknown]>;
beforeEach(() => {
  speedTests.value = testFailed.value = null;
  for (const store of ["localStorage", "sessionStorage"]) vi.stubGlobal(store, { getItem: () => null });
  vi.stubGlobal("fetch", async (url: string) => {
    const [status, body] = answers[url.replace("/api/vpn-speedtest/", "").split("?")[0] ?? ""] ?? [404, {}];
    return new Response(JSON.stringify(body), { status });
  });
});
afterEach(() => vi.unstubAllGlobals());

test("the latest comes first, and stays when it is older than a week", async () => {
  answers = { latest: [200, { ...run(2), enabled: true }], history: [200, [run(1), run(2)]] };
  await readSpeedTests();
  expect(speedTests.value?.map((r) => r.ts)).toEqual([2, 1]);
  answers.history = [200, []];
  await readSpeedTests();
  expect(speedTests.value?.map((r) => r.ts)).toEqual([2]);
  answers.latest = [200, { enabled: false }];
  await readSpeedTests();
  expect([speedTests.value, canTest.value]).toEqual([[], false]);
});

test("one at a time, and a failure says why", async () => {
  answers = { run: [200, run(3)] };
  const first = runSpeedTest();
  expect(testing.value).toBe(true);
  await runSpeedTest();
  await first;
  expect([testing.value, speedTests.value, testDone.value]).toEqual([false, [run(3)], run(3)]);
  answers.run = [502, { error: "iperf3: refused" }];
  await runSpeedTest();
  expect(testFailed.value).toEqual({ reason: "iperf3: refused" });
  answers.run = [400, { error: "speedtest not configured" }];
  await runSpeedTest();
  expect(testFailed.value).toEqual({ known: "none_set" });
  answers.run = [409, { error: "a speedtest is already running" }];
  await runSpeedTest();
  expect([testFailed.value, testing.value, speedTests.value?.length]).toEqual([{ known: "busy" }, false, 1]);
  // Until the other one is done.
  answers = { latest: [200, { ...run(3), enabled: true }], history: [200, [run(3)]] };
  await readSpeedTests();
  expect(testFailed.value).toEqual({ known: "busy" });
  answers.history = [200, [run(3), run(4)]];
  await readSpeedTests();
  expect(testFailed.value).toBeNull();
});

test("one from before is not of the week", () => {
  expect(ofTheWeek([run(1_000_000), run(100)], 1_000_100).map((r) => r.ts)).toEqual([1_000_000]);
});

test("writes the speed of a link", () => {
  expect([linkSpeed(9142), linkSpeed(812.4), linkSpeed(measured(0))]).toEqual(["9.1 Gbps", "812 Mbps", "–"]);
});
