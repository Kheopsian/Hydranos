import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { TorrentList } from "../src/state/list";
import type { Selection } from "../src/state/selection";
import { grown, run, tasks } from "../src/state/tasks";

const list = { changed: vi.fn() } as unknown as TorrentList;
const all: Selection = { by: "filters", filters: [], matched: 5, except: new Map() };
const reply = (status: number, body: unknown) => new Response(JSON.stringify(body), { status });
const progress = (over: object) =>
  reply(200, { total: 5, done: 5, tally: { ok: 5 }, failed: 0, errors: [], finished: true, cancelled: false, ...over });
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
  expect(await run("stop", all, list)).toBe(true);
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
  await run("remove", all, list);
  await vi.advanceTimersByTimeAsync(60_000);
  expect(tasks.value).toHaveLength(1);
});

test("a filter that matches more than was confirmed asks first", async () => {
  const grew = () => reply(409, { error: "grew", reason: "grew", count: 9, expected: 5 });
  asked.mockResolvedValueOnce(grew());
  const refused = run("remove", all, list);
  await vi.advanceTimersByTimeAsync(0);
  expect(grown.value?.count).toBe(9);
  grown.value?.answer(false);
  expect(await refused).toBe(false);
  expect(asked).toHaveBeenCalledOnce();

  asked
    .mockResolvedValueOnce(grew())
    .mockResolvedValueOnce(reply(202, { job: "j3", total: 9 }))
    .mockResolvedValue(progress({}));
  const accepted = run("remove", all, list);
  await vi.advanceTimersByTimeAsync(0);
  grown.value?.answer(true);
  expect(await accepted).toBe(true);
  expect(JSON.parse(String(asked.mock.calls[2]?.[1]?.body)).selection.expect).toBe(9);
});

test("a refusal and a forgotten task both say why", async () => {
  asked.mockResolvedValueOnce(reply(400, { error: "bad" }));
  expect(await run("stop", all, list)).toBe(false);
  expect(tasks.value[0]?.trouble).toBe("bad");
  asked.mockResolvedValueOnce(reply(202, { job: "j4", total: 5 })).mockResolvedValueOnce(reply(404, { error: "gone" }));
  await run("stop", all, list);
  await vi.advanceTimersByTimeAsync(500);
  expect(tasks.value[1]).toMatchObject({ finished: true, trouble: "gone" });
});
