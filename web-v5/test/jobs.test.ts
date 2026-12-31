import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { Engine } from "../src/api/types";
import { active, canStop, ended, failureOf, graduateAgain, HardLinks, type Job, placeOf, readJobs, stopJob, unsettled } from "../src/state/jobs";

const job = (id: string, part: Partial<Job> = {}): Job => ({
  id,
  type: "graduate",
  state: "failed",
  info_hash: "aa",
  params: { from_engine: "race", to_engine: "vpn1", to_category: "isos" },
  progress_bytes: 0,
  total_bytes: 1,
  created_at: 100,
  updated_at: 200,
  ...part,
});
const engines = [{ id: "race", role: "race" }, { id: "vpn1", role: "hoard" }] as Engine[];

let answers: Record<string, [number, unknown]>;
let sent: { method: string; url: string; body?: unknown }[];
beforeEach(() => {
  active.value = ended.value = null;
  sent = [];
  for (const store of ["localStorage", "sessionStorage"]) vi.stubGlobal(store, { getItem: () => null });
  vi.stubGlobal("fetch", async (url: string, init: RequestInit = {}) => {
    const method = init.method ?? "GET";
    if (method !== "GET") sent.push({ method, url, body: init.body && JSON.parse(String(init.body)) });
    const [status, body] = answers[`${method} ${url.split("&")[0]}`] ?? [404, { error: "gone" }];
    return new Response(JSON.stringify(body), { status });
  });
});
afterEach(() => vi.unstubAllGlobals());

test("one that ends between the two reads is only once there", async () => {
  answers = { "GET /api/jobs?active=1": [200, [job("a", { state: "running" }), job("b", { state: "queued" })]], "GET /api/jobs?active=0": [200, [job("a", { state: "done" })]] };
  await readJobs();
  expect([active.value?.map((j) => j.id), ended.value?.map((j) => j.id)]).toEqual([["b"], ["a"]]);
});

test("a failure is settled by something newer for the same torrent, or a week", () => {
  const failed = job("a");
  const old = [failed, job("other", { info_hash: "bb" })];
  const ids = (jobs: Job[]) => jobs.map((j) => j.id);
  expect(ids(unsettled(old, [], 300))).toEqual(["a", "other"]);
  expect(ids(unsettled(old, [job("new", { type: "move_data", state: "queued", created_at: 150 })], 300))).toEqual(["other"]);
  expect(ids(unsettled([...old, job("before", { state: "done", created_at: 50 })], [], 300))).toEqual(["a", "other"]);
  // Being sent to a node says nothing of where the files are here.
  expect(ids(unsettled(old, [job("sent", { type: "handoff", created_at: 150 })], 300))).toEqual(["a", "other"]);
  expect(unsettled(old, [], 200 + 8 * 86_400)).toEqual([]);
});

test("why it failed, as the daemon says it", () => {
  expect(failureOf(job("a", { error: "2048 bytes to copy, 12 free at /mnt; nothing was moved" }))).toEqual({ room: { need: 2048, free: 12 }, reason: "2048 bytes to copy, 12 free at /mnt", unmoved: true });
  expect(failureOf(job("a", { error: "/x already holds another file; the copies were removed, nothing moved" }))).toEqual({ reason: "/x already holds another file", unmoved: true });
  expect(failureOf(job("a", { error: "the engine refused it at /x: no; put back" })).unmoved).toBe(false);
});

test("what can be stopped, and where its torrent is", () => {
  expect((["queued", "running", "waiting", "cancelling", "done"] as const).map((state) => canStop(job("a", { state })))).toEqual([true, true, true, false, false]);
  expect(canStop(job("a", { state: "running", type: "move_data" }))).toBe(false);
  expect(placeOf(job("a"), engines)).toEqual({ page: "race", hash: "aa", agent: "local-race" });
  expect(placeOf(job("a", { type: "move_data", params: { engine: "vpn1" } }), engines)?.page).toBe("hoard");
  expect(placeOf(job("a", { params: { from_engine: "gone" } }), engines)).toBeNull();
});

test("stopping one that has just ended is no failure", async () => {
  answers = { "DELETE /api/jobs/a": [409, { error: "the job is already done" }], "GET /api/jobs?active=1": [200, []], "GET /api/jobs?active=0": [200, [job("a", { state: "done" })]] };
  await stopJob(job("a"));
  answers["GET /api/jobs?active=1"] = [200, [job("a", { state: "running" })]];
  answers["GET /api/jobs?active=0"] = [200, []];
  await expect(stopJob(job("a"))).rejects.toThrow("already done");
});

test("moving again goes to the same engine and category", async () => {
  answers = { "POST /api/torrents/aa/graduate": [409, { error: "moving would break hardlinks", reason: "hardlinks" }] };
  await expect(graduateAgain(job("a"), "/new", false)).rejects.toBeInstanceOf(HardLinks);
  answers = { "POST /api/torrents/aa/graduate": [200, {}] };
  await graduateAgain(job("a"), "/new", true);
  expect(sent.at(-1)?.body).toEqual({ engine: "vpn1", category: "isos", save_path: "/new", allow_breaking_hardlinks: true });
});
