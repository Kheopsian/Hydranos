import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { Torrent, TorrentPage, TorrentStats } from "../src/api/types";
import { moved, REACH, SPAN, spanFor, torrentList } from "../src/state/list";

function row(n: number, over: Partial<Torrent> = {}): Torrent {
  return {
    info_hash: `h${n}`,
    agent: "local-hoard",
    name: `torrent ${n}`,
    state: "seeding",
    total_size: 1,
    progress: 1,
    checking_progress: null,
    check_queued: false,
    files_absent: false,
    torrent_error: false,
    tracker_error_class: "",
    tracker_host: "",
    category: "",
    save_path: "/data",
  tags: null,
    num_seeds: 0,
    num_peers: 0,
    added_time: 1,
    upload_rate: 0,
    download_rate: 0,
    ratio: 0,
    ...over,
  };
}

const figures = (n: number, over: Partial<TorrentStats> = {}): TorrentStats => ({
  info_hash: `h${n}`,
  status: 3,
  upload_rate: 7,
  download_rate: 0,
  peers_connected: 2,
  progress: 1,
  checking_progress: null,
  check_queued: false,
  ...over,
});

/** A daemon of `size` torrents that answers when told to. */
function daemon(size: number) {
  const asked: { query: URLSearchParams; answer: () => Promise<void>; refuse: () => Promise<void> }[] = [];
  const ask = (query: URLSearchParams) =>
    new Promise<TorrentPage>((resolve, reject) => {
      const from = Number(query.get("offset"));
      const rows = Array.from({ length: Math.max(0, Math.min(SPAN, size - from)) }, (_, i) =>
        row(from + i),
      );
      const settled = () => vi.advanceTimersByTimeAsync(0);
      asked.push({
        query: new URLSearchParams(query),
        answer: () => (resolve({ total: size, filtered: size, rows, facets: null }), settled()).then(() => {}),
        refuse: () => (reject(new Error("down")), settled()).then(() => {}),
      });
    });
  return { ask, asked, last: () => asked[asked.length - 1]! };
}

let hidden = false;
beforeEach(() => {
  vi.useFakeTimers();
  hidden = false;
  vi.stubGlobal("document", {
    get hidden() {
      return hidden;
    },
    addEventListener() {},
    removeEventListener() {},
  });
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

test("the held rows surround the screen and stay within reach", () => {
  expect(spanFor(0, 30)).toBe(0);
  expect(spanFor(1000, 1030)).toBe(900);
  expect(spanFor(REACH - 10, REACH)).toBe(REACH - SPAN);
});

test("scrolling out of the held rows asks for those around the screen", async () => {
  const d = daemon(1_000_000);
  const list = torrentList(d.ask);
  const stop = list.watch();
  await d.last().answer();
  list.show(10, 50);
  expect(d.asked).toHaveLength(1);

  list.show(1000, 1040);
  list.show(2000, 2040);
  expect(d.asked).toHaveLength(2);
  await d.last().answer();
  // The screen went on while the first answer was on its way.
  expect(d.asked).toHaveLength(3);
  await d.last().answer();
  expect(list.offset.value).toBe(1900);
  expect(list.rows.value[120]?.name).toBe("torrent 2020");
  expect(d.asked).toHaveLength(3);
  stop();
});

test("an answer to the previous order is dropped", async () => {
  const d = daemon(500);
  const list = torrentList(d.ask);
  const stop = list.watch();
  await d.last().answer();

  list.sortBy({ key: "ratio", ascending: false });
  list.sortBy({ key: "name", ascending: true });
  expect(list.stale.value).toBe(true);
  await d.last().answer();
  expect(list.stale.value).toBe(true);
  expect(d.last().query.get("sort")).toBe("name");
  expect(d.last().query.get("order")).toBe("asc");
  await d.last().answer();
  expect(list.stale.value).toBe(false);
  stop();
});

test("a daemon that sends fewer rows than it counts is not asked in a loop", async () => {
  const asked: string[] = [];
  const list = torrentList(async (q) => {
    asked.push(q.toString());
    return { total: 900, filtered: 900, rows: [row(1)], facets: null };
  });
  const stop = list.watch();
  await vi.advanceTimersByTimeAsync(0);
  list.show(0, 40);
  await vi.advanceTimersByTimeAsync(100);
  expect(asked).toHaveLength(1);
  stop();
});

test("a failure keeps the rows and is tried again later", async () => {
  const d = daemon(10);
  const list = torrentList(d.ask);
  const stop = list.watch();
  await d.last().answer();
  await vi.advanceTimersByTimeAsync(20_000);
  await d.last().refuse();
  expect(list.failed.value).toBe(true);
  expect(list.rows.value).toHaveLength(10);
  expect(d.asked).toHaveLength(2);
  await vi.advanceTimersByTimeAsync(5_000);
  expect(d.asked).toHaveLength(3);
  await d.last().answer();
  expect(list.failed.value).toBe(false);
  stop();
});

test("many changes in a row ask once, and a hidden or closed page never", async () => {
  const d = daemon(10);
  const list = torrentList(d.ask);
  const stop = list.watch();
  await d.last().answer();
  for (let i = 0; i < 50; i++) list.changed();
  await vi.advanceTimersByTimeAsync(2_000);
  expect(d.asked).toHaveLength(2);
  await d.last().answer();

  hidden = true;
  list.changed();
  await vi.advanceTimersByTimeAsync(60_000);
  expect(d.asked).toHaveLength(2);

  hidden = false;
  stop();
  list.changed();
  await vi.advanceTimersByTimeAsync(60_000);
  expect(d.asked).toHaveLength(2);
});

test("filters are asked for from the top, with fresh counts; a scroll asks for rows only", async () => {
  const d = daemon(5000);
  const list = torrentList(async (q) => {
    const page = await d.ask(q);
    return { ...page, facets: q.has("facets") ? ({ all: 1 } as TorrentPage["facets"]) : null };
  });
  const stop = list.watch();
  await d.last().answer();
  expect(list.facets.value?.all).toBe(1);
  list.show(1000, 1030);
  expect(d.last().query.has("facets")).toBe(false);
  await d.last().answer();
  expect(list.facets.value?.all).toBe(1);

  list.filterBy([{ field: "tracker", value: "a.example", not: true }]);
  expect(list.stale.value).toBe(true);
  expect(Object.fromEntries(d.last().query)).toMatchObject({
    tracker_not: "a.example",
    offset: "0",
    facets: "1",
  });
  await d.last().answer();
  expect(list.stale.value).toBe(false);
  stop();
});

test("a change during a request is asked for soon after it", async () => {
  const d = daemon(10);
  const list = torrentList(d.ask);
  const stop = list.watch();
  await vi.advanceTimersByTimeAsync(300);
  list.changed();
  await d.last().answer();
  await vi.advanceTimersByTimeAsync(2_000);
  expect(d.asked).toHaveLength(2);
  stop();
});

test("a page does not undo live figures newer than it", async () => {
  const d = daemon(3);
  const list = torrentList(d.ask);
  const stop = list.watch();
  await d.last().answer();
  list.retry();
  list.apply("local-hoard", [figures(1)]);
  await d.last().answer();
  expect(list.rows.value[1]?.upload_rate).toBe(7);
  stop();
});

test("a torrent that works again is no longer in error", () => {
  const failed = row(1, { state: "error", torrent_error: true, files_absent: true });
  expect(moved(failed, figures(1))).toMatchObject({
    state: "seeding",
    torrent_error: false,
    files_absent: false,
  });
  expect(moved(row(1), figures(1, { status: 4 })).torrent_error).toBe(true);
});

test("live figures reach the copy they are about", async () => {
  const d = daemon(3);
  const list = torrentList(d.ask);
  const stop = list.watch();
  await d.last().answer();
  list.apply("local-other", [figures(1)]);
  expect(list.rows.value[1]?.upload_rate).toBe(0);
  list.apply("local-hoard", [figures(1)]);
  expect(list.rows.value[1]).toMatchObject({ upload_rate: 7, num_peers: 2 });
  expect(list.rows.value[2]?.upload_rate).toBe(0);
  stop();
});

test("a torrent halted by the engine asks the page why", async () => {
  const d = daemon(3);
  const list = torrentList(d.ask);
  const stop = list.watch();
  await d.last().answer();
  list.apply("local-hoard", [figures(1)]);
  await vi.advanceTimersByTimeAsync(2_000);
  expect(d.asked).toHaveLength(1);
  list.apply("local-hoard", [figures(1, { status: 0 })]);
  await vi.advanceTimersByTimeAsync(2_000);
  expect(d.asked).toHaveLength(2);
  stop();
});

test("the engine's coarse status does not overwrite what the page said", () => {
  expect(moved(row(1, { state: "stopped" }), figures(1, { status: 0 })).state).toBe("stopped");
  expect(moved(row(1, { state: "queued" }), figures(1, { status: 0 })).state).toBe("queued");
  expect(moved(row(1, { state: "seed_only" }), figures(1, { status: 2 })).state).toBe("seed_only");
  expect(moved(row(1, { state: "stopped" }), figures(1, { status: 3 })).state).toBe("seeding");
  const checked = figures(1, { status: 0, checking_progress: 0.4 });
  expect(moved(row(1, { state: "stopped" }), checked).state).toBe("checking_files");
});
