import { signal } from "@preact/signals";
import { api, ApiError, send } from "../api/client";

/** One run, in megabits per second. */
export interface SpeedTest {
  ts: number;
  ul_mbps: number;
  dl_mbps: number;
  /** What the torrents moved meanwhile: the test only gets the rest of the line. */
  ul_torrent_mbps: number;
  dl_torrent_mbps: number;
}

/** The latest first, over seven days, or the last one when it is older. Null until read. */
export const speedTests = signal<readonly SpeedTest[] | null>(null);
/** False when the settings have it off. */
export const canTest = signal(true);
/** Kept here: a run goes on when the page is left. */
export const testing = signal(false);
/** Why the last one did not go through, in the words of the daemon when there are no others. */
export const testFailed = signal<{ known: "busy" | "none_set" } | { reason: string } | null>(null);
/** What was asked for here and is done. */
export const testDone = signal<SpeedTest | null>(null);

const WEEK = 7 * 86_400;
export const ofTheWeek = (tests: readonly SpeedTest[], now = Date.now() / 1000) => tests.filter((r) => r.ts > now - WEEK);

export async function readSpeedTests(): Promise<void> {
  const [latest, week] = await Promise.all([api<Partial<SpeedTest> & { enabled: boolean }>("/api/vpn-speedtest/latest"), api<SpeedTest[]>("/api/vpn-speedtest/history?hours=168")]);
  canTest.value = latest.enabled;
  const all = [...week].reverse();
  // The last one stays shown when it is older than a week.
  if (!all.length && latest.ts) all.push(latest as SpeedTest);
  // The one that was running is done.
  const failed = testFailed.value;
  if (failed && "known" in failed && failed.known === "busy" && (all[0]?.ts ?? 0) > (speedTests.value?.[0]?.ts ?? 0)) testFailed.value = null;
  speedTests.value = all;
}

export async function runSpeedTest(): Promise<void> {
  if (testing.value) return;
  testing.value = true;
  testFailed.value = testDone.value = null;
  try {
    const done = await send<SpeedTest>("POST", "/api/vpn-speedtest/run");
    speedTests.value = [done, ...(speedTests.value ?? []).filter((r) => r.ts !== done.ts)];
    testDone.value = done;
  } catch (e) {
    const reason = e instanceof Error ? e.message : String(e);
    if (e instanceof ApiError && e.status === 409) testFailed.value = { known: "busy" };
    else if (e instanceof ApiError && e.status === 400 && reason.includes("not configured")) testFailed.value = { known: "none_set" };
    else testFailed.value = { reason };
  } finally {
    testing.value = false;
  }
}

/** 0 is no speed of a link: that direction was not measured. */
export const measured = (mbps: number): number | null => (mbps > 0 ? mbps : null);
