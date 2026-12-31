import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { Field } from "../src/state/filters";
import type { Selection, TorrentPicks } from "../src/state/selection";
import { questions, run, tasks } from "../src/state/tasks";

const list = { changed: vi.fn() };
const picks = { list, view: "hoard", drop: vi.fn(), relabel: vi.fn() } as unknown as TorrentPicks;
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

test("one that has more to say stays longer, then leaves too", async () => {
  asked.mockResolvedValueOnce(reply(202, { job: "j1", total: 5 })).mockResolvedValueOnce(progress({ tally: { ok: 3, cooldown: 2 } }));
  await run("reannounce", all, picks);
  await vi.advanceTimersByTimeAsync(10_000);
  expect(tasks.value).toHaveLength(1);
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
  expect(questions.value[0]?.count).toBe(9);
  questions.value[0]?.answer(false);
  expect(await refused).toBe(false);
  expect(asked).toHaveBeenCalledOnce();

  asked
    .mockResolvedValueOnce(grew())
    .mockResolvedValueOnce(reply(202, { job: "j3", total: 9 }))
    .mockResolvedValue(progress({}));
  const accepted = run("remove", all, picks);
  await vi.advanceTimersByTimeAsync(0);
  questions.value[0]?.answer(true);
  expect(await accepted).toBe(true);
  expect(JSON.parse(String(asked.mock.calls[2]?.[1]?.body)).selection.expect).toBe(9);
});

test("the second question says it too when files here are deleted in the end", async () => {
  asked
    .mockResolvedValueOnce(reply(409, { error: "grew", reason: "grew", count: 9, expected: 5 }))
    .mockResolvedValueOnce(reply(409, { error: "grew", reason: "grew", count: 9, expected: 5 }));
  for (const [then, deletes] of [["remove", true], ["keep", false]] as const) {
    const started = run("handoff", all, picks, { node: "nas", engine: "hoard", then });
    await vi.advanceTimersByTimeAsync(10);
    expect(questions.value[0]).toMatchObject({ kind: "grown", deletes });
    questions.value[0]?.answer(false);
    expect(await started).toBe(false);
  }
});

test("a torrent that left its engine is no longer selected", async () => {
  const rows: Selection = { by: "rows", rows: new Map() };
  for (const [action, kept] of [["move-engine", false], ["node-move", false], ["copy", true], ["handoff", true]] as const) {
    asked.mockResolvedValueOnce(reply(202, { job: "j", total: 1 })).mockResolvedValue(progress({}));
    await run(action, rows, picks);
    expect(vi.mocked(picks.drop).mock.calls.length).toBe(kept ? 0 : 1);
    vi.mocked(picks.drop).mockClear();
  }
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
  expect(questions.value).toMatchObject([
    { action: "stop", deletes: false },
    { action: "remove", deletes: true },
  ]);
  questions.value[0]?.answer(false);
  expect(await stop).toBe(false);
  expect(questions.value).toHaveLength(1);
  questions.value[0]?.answer(false);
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
  await vi.advanceTimersByTimeAsync(10_000);
  expect(tasks.value[1]).toMatchObject({ finished: true, total: 0 });
});

test("a new tracker address keeps the selection unless a filter looks at the tracker", async () => {
  asked.mockImplementation(async (path) =>
    path.includes("/jobs/") ? progress({}) : reply(202, { job: "j", total: 5 }),
  );
  for (const [field, dropped] of [["category", false], ["tracker", true], ["state", true]] as const) {
    vi.mocked(picks.drop).mockClear();
    const by: Selection = { by: "filters", filters: [{ field, value: "x" }], matched: 5, except: new Map() };
    await run("replace-announce", by, picks, { from: "http://a", to: "http://b" });
    expect(picks.drop).toHaveBeenCalledTimes(dropped ? 1 : 0);
  }
});

test("labels keep the selection unless its filters look at them", async () => {
  asked.mockImplementation(async (path) =>
    path.includes("/jobs/") ? progress({}) : reply(202, { job: "j9", total: 5 }),
  );
  const by = (field: Field): Selection => ({
    by: "filters",
    filters: [{ field, value: "x" }],
    matched: 5,
    except: new Map(),
  });
  const tag = { tags: ["keep"], op: "add" as const };
  await run("tags", by("tracker"), picks, tag, "keep");
  await run("category", by("tag"), picks, { category: "a" }, "a");
  for (const action of ["limits", "share_limits", "download_order", "seed_only"] as const)
    await run(action, by("category"), picks);
  expect(picks.drop).not.toHaveBeenCalled();
  // Torrents enter and leave a state by themselves.
  for (const field of ["tag", "search", "state", "error_class"] as const)
    await run("tags", by(field), picks, tag, "keep");
  await run("category", by("tracker"), picks, { category: "a", move_files: true }, "a");
  await run("seed_only", by("state"), picks, { seed_only: true });
  expect(picks.drop).toHaveBeenCalledTimes(6);
});

test("a label is shown once every torrent has it", async () => {
  const params = { tags: ["keep"], op: "add" as const };
  const go = async (end: object) => {
    asked.mockResolvedValueOnce(reply(202, { job: "t", total: 5 })).mockResolvedValueOnce(progress(end));
    await run("tags", all, picks, params, "keep");
    expect(picks.relabel).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(500);
  };
  await go({ tally: { ok: 4, not_here: 1 } });
  await go({ tally: { ok: 2 }, done: 2, cancelled: true });
  await go({ tally: { ok: 3, unchanged: 2 } });
  expect(picks.relabel).toHaveBeenCalledExactlyOnceWith(all, { tag: "keep", on: true });
});

test("a cancelled move does not ask to go on", async () => {
  const consent = { items: [{ hash: "h1", agent: "local-hoard" }], files: 2, bytes: 9 };
  asked
    .mockResolvedValueOnce(reply(202, { job: "k", total: 5 }))
    .mockResolvedValueOnce(progress({ done: 1, cancelled: true, tally: { needs_consent: 1 }, consent }));
  await run("location", all, picks, { location: "/b" }, "/b");
  await vi.advanceTimersByTimeAsync(500);
  expect(questions.value).toEqual([]);
  expect(tasks.value[0]?.tally).toEqual({ left_in_place: 1 });
});

test("moves that would break hard links are asked about once, then done again for those only", async () => {
  const consent = { items: [{ hash: "h1", agent: "local-hoard", mode: "hoard" }], files: 2, bytes: 9 };
  const waits = () => progress({ tally: { moving: 4, needs_consent: 1 }, consent });
  const params = { location: "/data" };
  asked.mockResolvedValueOnce(reply(202, { job: "a", total: 5 })).mockResolvedValueOnce(waits());
  await run("location", all, picks, params, "/data");
  await vi.advanceTimersByTimeAsync(500);
  expect(questions.value).toMatchObject([{ kind: "links", count: 1, files: 2, bytes: 9 }]);
  questions.value[0]?.answer(false);
  await vi.advanceTimersByTimeAsync(0);
  expect(tasks.value[0]?.tally).toEqual({ moving: 4, left_in_place: 1 });
  expect(asked).toHaveBeenCalledTimes(2);

  asked
    .mockResolvedValueOnce(reply(202, { job: "b", total: 5 }))
    .mockResolvedValueOnce(waits())
    .mockResolvedValueOnce(reply(202, { job: "c", total: 1 }))
    .mockResolvedValue(progress({ total: 1, done: 1, tally: { moving: 1 } }));
  await run("location", all, picks, params, "/data");
  await vi.advanceTimersByTimeAsync(500);
  questions.value[0]?.answer(true);
  await vi.advanceTimersByTimeAsync(0);
  expect(JSON.parse(String(asked.mock.calls[4]?.[1]?.body))).toEqual({
    selection: { items: [{ hash: "h1", agent: "local-hoard" }] },
    params: { location: "/data", allow_breaking_hardlinks: true },
  });
});
