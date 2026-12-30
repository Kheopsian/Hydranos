import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { Selection, TorrentPicks } from "../src/state/selection";
import { grown, run, tasks } from "../src/state/tasks";

const list = { changed: vi.fn() };
const picks = { list, view: "hoard", drop: vi.fn() } as unknown as TorrentPicks;
const all: Selection = { by: "filters", filters: [], matched: 5, except: new Map() };
const reply = (status: number, body: unknown) => new Response(JSON.stringify(body), { status });
const progress = (over: object) =>
  reply(200, { id: "sel01", action: "stop", total: 5, done: 5, tally: { ok: 5 }, failed: 0, errors: [], finished: true, cancelled: false, ...over });
const asked = vi.fn<(path: string, init?: RequestInit) => Promise<Response>>();

beforeEach(() => {
  vi.useFakeTimers();
  vi.stubGlobal("fetch", asked);
  const store = { getItem: () => null, setItem() {}, removeItem() {} };
  vi.stubGlobal("sessionStorage", store);
  vi.stubGlobal("localStorage", store);
  tasks.value = [];
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.clearAllMocks();
  asked.mockReset();
});

test("an action that went well leaves by itself, and the list is read again", async () => {
  asked.mockResolvedValueOnce(reply(202, { job: "j1", total: 5 })).mockResolvedValueOnce(progress({}));
  expect(await run("stop", all, picks)).toBe(true);
  await vi.advanceTimersByTimeAsync(500);
  expect(tasks.value[0]).toMatchObject({ done: 5, finished: true });
  expect(list.changed).toHaveBeenCalled();
  await vi.advanceTimersByTimeAsync(5000);
  expect(tasks.value).toEqual([]);
});

test("one with failures stays until it is closed", async () => {
  asked
    .mockResolvedValueOnce(reply(202, { job: "j2", total: 5 }))
    .mockResolvedValueOnce(progress({ tally: { ok: 4, failed: 1 }, failed: 1, errors: ["no"] }));
  await run("remove", all, picks);
  await vi.advanceTimersByTimeAsync(60_000);
  expect(tasks.value).toHaveLength(1);
});

test("a filter that matches more than was confirmed asks first", async () => {
  const grew = () => reply(409, { error: "grew", reason: "grew", count: 9, expected: 5 });
  asked.mockResolvedValueOnce(grew());
  const refused = run("remove", all, picks);
  await vi.advanceTimersByTimeAsync(0);
  expect(grown.value[0]?.count).toBe(9);
  grown.value[0]?.answer(false);
  expect(await refused).toBe(false);
  expect(asked).toHaveBeenCalledOnce();

  asked
    .mockResolvedValueOnce(grew())
    .mockResolvedValueOnce(reply(202, { job: "j3", total: 9 }))
    .mockResolvedValue(progress({}));
  const accepted = run("remove", all, picks);
  await vi.advanceTimersByTimeAsync(0);
  grown.value[0]?.answer(true);
  expect(await accepted).toBe(true);
  expect(JSON.parse(String(asked.mock.calls[2]?.[1]?.body)).selection.expect).toBe(9);
});

test("a refusal and a forgotten task both say why", async () => {
  asked.mockResolvedValueOnce(reply(400, { error: "bad" }));
  expect(await run("stop", all, picks)).toBe(false);
  expect(tasks.value[0]?.trouble).toBe("bad");
  asked.mockResolvedValueOnce(reply(202, { job: "j4", total: 5 })).mockResolvedValueOnce(reply(404, { error: "gone" }));
  await run("stop", all, picks);
  await vi.advanceTimersByTimeAsync(500);
  expect(tasks.value[1]).toMatchObject({ finished: true, trouble: "gone" });
});

test("what the filters match is no longer selected once an action started on it", async () => {
  asked.mockResolvedValueOnce(reply(202, { job: "j5", total: 5 })).mockResolvedValue(progress({}));
  await run("stop", all, picks);
  expect(picks.drop).toHaveBeenCalledWith(all);
  const rows: Selection = { by: "rows", rows: new Map() };
  asked.mockResolvedValueOnce(reply(202, { job: "j6", total: 0 }));
  await run("stop", rows, picks);
  expect(picks.drop).toHaveBeenCalledOnce();
});

test("two questions wait for their own answers, and say what they are about", async () => {
  const grew = () => reply(409, { error: "grew", count: 9 });
  asked.mockResolvedValueOnce(grew()).mockResolvedValueOnce(grew());
  const stop = run("stop", all, picks);
  const remove = run("remove", all, picks, { delete_files: true });
  await vi.advanceTimersByTimeAsync(0);
  expect(grown.value).toMatchObject([
    { action: "stop", deletes: false },
    { action: "remove", deletes: true },
  ]);
  grown.value[0]?.answer(false);
  expect(await stop).toBe(false);
  expect(grown.value).toHaveLength(1);
  grown.value[0]?.answer(false);
  expect(await remove).toBe(false);
  expect(asked).toHaveBeenCalledTimes(2);
  expect(tasks.value).toEqual([]);
});

test("an action goes on while the daemon does not answer", async () => {
  asked.mockResolvedValueOnce(reply(202, { job: "j7", total: 5 })).mockRejectedValue(new Error("down"));
  await run("remove", all, picks);
  await vi.advanceTimersByTimeAsync(10_000);
  expect(tasks.value[0]).toMatchObject({ finished: false, trouble: "down" });
  asked.mockReset();
  asked.mockResolvedValue(progress({}));
  await vi.advanceTimersByTimeAsync(1500);
  expect(tasks.value[0]).toMatchObject({ finished: true, trouble: undefined });
});

test("a request without an answer may have started, and one that found nothing says so", async () => {
  asked.mockRejectedValueOnce(new TypeError("Failed to fetch"));
  expect(await run("stop", all, picks)).toBe(false);
  expect(tasks.value[0]).toMatchObject({ finished: true, unsure: true });
  asked
    .mockResolvedValueOnce(reply(202, { job: "j8", total: 0 }))
    .mockResolvedValue(progress({ total: 0, done: 0, tally: {} }));
  await run("start", all, picks);
  await vi.advanceTimersByTimeAsync(20_000);
  expect(tasks.value[1]).toMatchObject({ finished: true, total: 0 });
});
