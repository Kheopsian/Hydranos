import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { Engine } from "../src/api/types";
import { active, canStop, ended, failureOf, graduateAgain, HardLinks, inFolderOf, type Job, placeOf, readJobs, readJobsAnew, stopJob, unsettled } from "../src/state/jobs";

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
let read: string[];
let sent: { method: string; url: string; body?: unknown }[];
beforeEach(() => {
  active.value = ended.value = null;
  answers = {};
  sent = [];
  read = [];
  for (const store of ["localStorage", "sessionStorage"]) vi.stubGlobal(store, { getItem: () => null });
  vi.stubGlobal("fetch", async (url: string, init: RequestInit = {}) => {
    const method = init.method ?? "GET";
    if (method !== "GET") sent.push({ method, url, body: init.body && JSON.parse(String(init.body)) });
    else read.push(url);
    const [status, body] = answers[`${method} ${url.split("&")[0]}`] ?? (url.includes("unsettled") ? [200, []] : null) ?? [404, { error: "gone" }];
    return new Response(JSON.stringify(body), { status });
  });
});
afterEach(() => vi.unstubAllGlobals());

test("one that ends between the two reads is only once there", async () => {
  answers = { "GET /api/jobs?active=1": [200, [job("a", { state: "running" }), job("b", { state: "queued" })]], "GET /api/jobs?active=0": [200, [job("a", { state: "done" })]] };
  await readJobs();
  expect([active.value?.map((j) => j.id), ended.value?.map((j) => j.id)]).toEqual([["b"], ["a"]]);
});

test("a slow read is waited for, and the next one asks anew", async () => {
  answers = { "GET /api/jobs?active=1": [200, [job("a", { state: "running" })]], "GET /api/jobs?active=0": [200, []] };
  const slow = readJobs();
  expect(readJobs()).toBe(slow);
  const anew = readJobsAnew();
  await slow;
  expect(active.value).toHaveLength(1);
  await anew;
  expect(read.filter((url) => url.includes("active=1"))).toHaveLength(2);
});

test("the failures are those the daemon says are not settled", async () => {
  answers = { "GET /api/jobs?active=1": [200, []], "GET /api/jobs?active=0": [200, []], "GET /api/jobs?unsettled=1": [200, [job("old")]] };
  await readJobs();
  expect(unsettled.value.map((j) => j.id)).toEqual(["old"]);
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
  answers = { "POST /api/torrents/aa/graduate?engine=race": [409, { error: "moving would break hardlinks", reason: "hardlinks" }] };
  await expect(graduateAgain(job("a"), "/new", false)).rejects.toBeInstanceOf(HardLinks);
  answers = { "POST /api/torrents/aa/graduate?engine=race": [200, {}] };
  await graduateAgain(job("a"), "/new", true);
  expect(sent.at(-1)?.body).toEqual({ engine: "vpn1", category: "isos", save_path: "/new", allow_breaking_hardlinks: true });
});

test("a category whose folder changed no longer leads to where the files were to go", () => {
  expect(inFolderOf("/data/films/", "/data/films", "a.mkv")).toBe(true);
  // In a folder of its own there, named like its file.
  expect(inFolderOf("/data/films", "/data/films/a", "a.mkv")).toBe(true);
  expect(inFolderOf("D:\\films", "D:\\films\\a.mkv", "a.mkv")).toBe(true);
  expect(inFolderOf("/data/films", "/data/films/other", "a.mkv")).toBe(false);
  expect(inFolderOf("/data/films", "/data/films-old", "a.mkv")).toBe(false);
  expect(inFolderOf("", "/data/films", "a.mkv")).toBe(false);
});
