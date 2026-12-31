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

/** The latest first, over seven days. Null until read. */
export const speedTests = signal<readonly SpeedTest[] | null>(null);
/** False when the settings name no server, or have it off. */
export const canTest = signal(true);
/** Kept here: a run goes on when the page is left. */
export const testing = signal(false);
/** Why the last one did not go through. "" is another one that was running. */
export const testFailed = signal<string | null>(null);

export async function readSpeedTests(): Promise<void> {
  const [latest, week] = await Promise.all([api<Partial<SpeedTest> & { enabled: boolean }>("/api/vpn-speedtest/latest"), api<SpeedTest[]>("/api/vpn-speedtest/history?hours=168")]);
  canTest.value = latest.enabled;
  const all = [...week].reverse();
  // The last one stays shown when it is older than a week.
  if (!all.length && latest.ts) all.push(latest as SpeedTest);
  speedTests.value = all;
}

export async function runSpeedTest(): Promise<void> {
  if (testing.value) return;
  testing.value = true;
  testFailed.value = null;
  try {
    const done = await send<SpeedTest>("POST", "/api/vpn-speedtest/run");
    speedTests.value = [done, ...(speedTests.value ?? []).filter((r) => r.ts !== done.ts)];
  } catch (e) {
    testFailed.value = e instanceof ApiError && e.status === 409 ? "" : e instanceof Error ? e.message : String(e);
  } finally {
    testing.value = false;
  }
}

/** Above 0 when it was measured: a direction that failed is written as 0. */
export const measured = (mbps: number): number | null => (mbps > 0 ? mbps : null);
