import { beforeAll, expect, test } from "vitest";
import type { Torrent } from "../src/api/types";
import { loadLanguage } from "../src/i18n";
import { activity } from "../src/state/activity";

beforeAll(async () => {
  (globalThis as { document?: unknown }).document = { documentElement: {} };
  await loadLanguage("en");
});

const idle = {
  state: "seeding",
  progress: 1,
  checking_progress: null,
  check_queued: false,
  files_absent: false,
  torrent_error: false,
  tracker_error_class: "",
  upload_rate: 0,
  download_rate: 0,
} as Torrent;
const said = (over: Partial<Torrent>) => activity({ ...idle, ...over });

test("moving torrents show their speed", () => {
  expect(said({})).toEqual({ mark: "idle", text: "Idle" });
  expect(said({ upload_rate: 1024 })).toEqual({ mark: "up", text: "1.00 KiB/s" });
  const down = { state: "downloading", progress: 0.7096 };
  expect(said({ ...down, download_rate: 2048 }).text).toBe("70.9%, 2.00 KiB/s");
  expect(said(down)).toEqual({ mark: "down", text: "70.9%" });
});

test("what needs a person is said first, what clears on its own is not", () => {
  expect(said({ tracker_error_class: "dead", upload_rate: 9 }).mark).toBe("dead");
  expect(said({ tracker_error_class: "auth" }).text).toBe("Refused by tracker");
  expect(said({ tracker_error_class: "throttled" }).mark).toBe("idle");
  expect(said({ tracker_error_class: "unreachable", upload_rate: 9 }).mark).toBe("up");
  expect(said({ state: "error", torrent_error: true, tracker_error_class: "dead" }).mark).toBe("error");
  expect(said({ state: "queued", files_absent: true }).text).toBe("Disk not mounted");
});

test("a fault the daemon does not recognise is not passed off as idle", () => {
  expect(said({ tracker_error_class: "other" })).toEqual({ mark: "error", text: "Tracker error" });
  expect(said({ tracker_error_class: "other", upload_rate: 9 }).mark).toBe("up");
});

test("one tracker that does not know it is said when nothing moves", () => {
  const unknown = { tracker_message_class: "dead" };
  expect(said(unknown)).toEqual({ mark: "error", text: "Unknown to a tracker" });
  expect(said({ tracker_message_class: "auth" }).text).toBe("Refused by a tracker");
  expect(said({ ...unknown, upload_rate: 9 }).mark).toBe("up");
  expect(said({ ...unknown, state: "downloading", progress: 0 }).text).toBe("0.0%, Unknown to a tracker");
  expect(said({ ...unknown, state: "downloading", progress: 0, download_rate: 9 }).mark).toBe("down");
  // Every tracker said so: that is the verdict.
  expect(said({ ...unknown, tracker_error_class: "dead" }).text).toBe("Dead on tracker");
  expect(said({ tracker_message_class: "throttled" }).mark).toBe("idle");
});

test("a torrent that is not complete says so", () => {
  expect(said({ state: "stopped", progress: 0.4 }).text).toBe("Stopped, 40.0%");
  expect(said({ state: "queued", progress: 0.4 }).text).toBe("Queued, 40.0%");
  expect(said({ state: "seed_only", progress: 0.4 }).text).toBe("Seed only");
});

test("a torrent the user stopped reads stopped, except while it is checked", () => {
  expect(said({ state: "stopped", torrent_error: true }).mark).toBe("stopped");
  expect(said({ state: "checking_files", checking_progress: 0.25 }).text).toBe("Checking, 25.0%");
  expect(said({ state: "checking_files", check_queued: true }).mark).toBe("waiting");
});
