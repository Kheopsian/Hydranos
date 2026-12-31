import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { followLog, issueLink, joined, log, logFailed, type LogFilter, type LogLine, logQuery, logText, MOST, withLines } from "../src/state/logs";

const NONE: LogFilter = { level: "", module: "", since: "", text: "" };
const line = (seq: number, msg = `m${seq}`): LogLine => ({ ts: "2026-12-31T14:29:58.204Z", level: "INFO", module: "hydranos::rss", msg, seq });

class Source {
  static open: Source[] = [];
  heard = new Map<string, (event: { data: string }) => void>();
  onerror: (() => void) | null = null;
  closed = false;
  constructor(readonly url: string) {
    Source.open.push(this);
  }
  addEventListener(name: string, listener: (event: { data: string }) => void) {
    this.heard.set(name, listener);
  }
  close() {
    this.closed = true;
  }
  tell(l: LogLine) {
    this.heard.get("log")?.({ data: JSON.stringify(l) });
  }
}

let asked: string[];
let answer: () => Response;
const settle = (ms = 0) => vi.advanceTimersByTimeAsync(ms);
beforeEach(() => {
  vi.useFakeTimers();
  Source.open = [];
  asked = [];
  log.value = logFailed.value = null;
  answer = () => new Response(JSON.stringify({ entries: [line(7)], last_seq: 9, modules: ["hydranos::rss"] }));
  for (const store of ["localStorage", "sessionStorage"]) vi.stubGlobal(store, { getItem: () => null });
  vi.stubGlobal("document", { hidden: false, addEventListener: () => {}, removeEventListener: () => {} });
  vi.stubGlobal("EventSource", Source);
  vi.stubGlobal("fetch", async (url: string) => {
    if (url.startsWith("/api/logs")) asked.push(url);
    return url.startsWith("/api/logs") ? answer() : new Response("{}");
  });
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

test("a period is for the lines there are, not those to come", () => {
  const all: LogFilter = { level: "WARN", module: "hydranos::rss", since: "1h", text: " a&b " };
  expect(logQuery(all)).toBe("level=WARN&module=hydranos%3A%3Arss&q=a%26b&since=1h");
  expect(logQuery(all, 0)).toBe("level=WARN&module=hydranos%3A%3Arss&q=a%26b&after=0");
  expect(logQuery(NONE)).toBe("");
});

test("new lines follow the old ones, once each and up to a limit", () => {
  const old = { lines: [line(1), line(2)], modules: ["hydranos::rss"], of: "" };
  expect(withLines(old, [line(2)])).toBe(old);
  const next = withLines(old, [line(2), { ...line(3), module: "hydranos::api" }]);
  expect(next.lines.map((l) => l.seq)).toEqual([1, 2, 3]);
  expect(next.modules).toEqual(["hydranos::api", "hydranos::rss"]);
  const many = withLines(old, Array.from({ length: MOST }, (_, i) => line(i + 3)));
  expect([many.lines.length, many.lines[0]?.seq]).toEqual([MOST, 3]);
});

test("it goes on after the last line, and reads all again when the stream ends", async () => {
  const stop = followLog(NONE, true);
  await settle();
  expect(Source.open.map((s) => s.url)).toEqual(["/api/logs/stream?after=9"]);
  Source.open[0]?.tell(line(10));
  Source.open[0]?.tell(line(11));
  expect(log.value?.lines).toHaveLength(1);
  await settle(200);
  expect(log.value?.lines.map((l) => l.seq)).toEqual([7, 10, 11]);
  // It restarted, and counts from 1.
  answer = () => new Response(JSON.stringify({ entries: [line(1)], last_seq: 1, modules: [] }));
  Source.open[0]?.onerror?.();
  await settle(3000);
  expect([Source.open[0]?.closed, Source.open[1]?.url]).toEqual([true, "/api/logs/stream?after=1"]);
  expect(log.value?.lines.map((l) => l.seq)).toEqual([1]);
  stop();
  Source.open[1]?.tell(line(2));
  await settle(5000);
  expect(log.value?.lines).toHaveLength(1);
  expect(asked).toHaveLength(2);
});

test("read again, it keeps what the daemon holds no more", () => {
  const read = (lines: LogLine[], of = "") => ({ lines, modules: [], of });
  const old = read([line(1), line(2), line(3)]);
  expect(joined(old, read([line(3), line(4)])).lines.map((l) => l.seq)).toEqual([1, 2, 3, 4]);
  // A gap, another filter, and a daemon that restarted.
  expect(joined(old, read([line(9)])).lines).toHaveLength(1);
  expect(joined(old, read([line(3)], "level=WARN")).lines).toHaveLength(1);
  expect(joined(old, read([line(2), { ...line(3), ts: "2027" }])).lines).toHaveLength(2);
  expect(joined(null, old)).toBe(old);
});

test("what was held and is now older than the period goes", () => {
  const at = (seq: number, ts: string) => ({ ...line(seq), ts });
  const read = (...lines: LogLine[]) => ({ lines, modules: [], of: "since=5m" });
  const old = read(at(1, "2026-12-31T14:20:00Z"), at(2, "2026-12-31T14:26:00Z"));
  const now = read(at(2, "2026-12-31T14:26:00Z"), at(3, "2026-12-31T14:29:00Z"));
  expect(joined(old, now, "5m").lines.map((l) => l.seq)).toEqual([2, 3]);
  expect(joined(old, now).lines).toHaveLength(3);
});

test("lines of another filter do not stand for those that could not be read", async () => {
  followLog(NONE, false)();
  followLog(NONE, false);
  await settle();
  answer = () => new Response("{}", { status: 500 });
  followLog(NONE, false);
  await settle();
  expect(log.value?.lines).toHaveLength(1);
  followLog({ ...NONE, level: "ERROR" }, false);
  await settle();
  expect(log.value).toBeNull();
});

test("not live, it is read once", async () => {
  answer = () => new Response(JSON.stringify({ error: "no" }), { status: 500 });
  followLog(NONE, false);
  await settle(10_000);
  expect([asked.length, Source.open.length, logFailed.value]).toEqual([1, 0, "no"]);
});

test("the text to keep, and the issue", () => {
  expect(logText([line(1), line(2)])).toBe("2026-12-31 14:29:58.204  INFO  rss                  m1\n2026-12-31 14:29:58.204  INFO  rss                  m2");
  const link = new URL(issueLink("5.0.0"));
  expect(link.pathname).toBe("/Kheopsian/Hydranos/issues/new");
  expect(link.searchParams.get("body")).toContain("**Version:** 5.0.0");
});
