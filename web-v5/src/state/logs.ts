import { signal } from "@preact/signals";
import { api, ensureSession } from "../api/client";

export type Level = "" | "INFO" | "WARN" | "ERROR";
export const LEVELS: readonly Level[] = ["", "INFO", "WARN", "ERROR"];
export const PERIODS = ["", "5m", "1h", "24h"] as const;
export interface LogFilter {
  /** This level and those above it. */
  level: Level;
  module: string;
  since: (typeof PERIODS)[number];
  text: string;
}
export interface LogLine {
  ts: string;
  level: string;
  module: string;
  msg: string;
  /** Its place since the daemon started. */
  seq: number;
}
export interface Log {
  /** Oldest first. */
  lines: readonly LogLine[];
  modules: readonly string[];
  /** The query that these answer. */
  of: string;
}

/** Null until it is read. */
export const log = signal<Log | null>(null);
export const logFailed = signal<string | null>(null);

/** What the daemon is asked. A period says nothing to the lines still to come. */
export function logQuery({ level, module, since, text }: LogFilter, after?: number): string {
  const asked = new URLSearchParams();
  if (level) asked.set("level", level);
  if (module) asked.set("module", module);
  if (text.trim()) asked.set("q", text.trim());
  if (after === undefined) since && asked.set("since", since);
  else asked.set("after", String(after));
  return asked.toString();
}

/** The daemon holds 2,000. A page that is left open holds more, up to here. */
export const MOST = 5000;
export function withLines(old: Log, fresh: readonly LogLine[]): Log {
  const last = old.lines.at(-1)?.seq ?? 0;
  const added = fresh.filter((l) => l.seq > last);
  if (!added.length) return old;
  const modules = new Set([...old.modules, ...added.map((l) => l.module)]);
  return { ...old, lines: [...old.lines, ...added].slice(-MOST), modules: modules.size > old.modules.length ? [...modules].sort() : old.modules };
}

const PERIOD_MS = { "": Infinity, "5m": 300_000, "1h": 3_600_000, "24h": 86_400_000 } as const;
/** What was just read, after what was held when it follows from it: the page holds more than the daemon. */
export function joined(old: Log | null, now: Log, since: LogFilter["since"] = ""): Log {
  const last = old?.lines.at(-1);
  // A daemon that restarted counts from 1 again: the time tells the two apart.
  if (!old || !last || old.of !== now.of || !now.lines.some((l) => l.seq === last.seq && l.ts === last.ts)) return now;
  const { lines } = withLines(old, now.lines);
  // Counted from the newest line: the clock of the daemon is not that of this device.
  const oldest = Date.parse(now.lines.at(-1)?.ts ?? "") - PERIOD_MS[since];
  return { ...old, lines: since ? lines.filter((l) => Date.parse(l.ts) >= oldest) : lines, modules: now.modules };
}

const AGAIN_MS = 3000;
/** Lines can come by the hundred: they are shown together. */
const TOGETHER_MS = 200;

/** Reads what fits the filter, then what comes, when `live`. Returns the way to stop. */
export function followLog(filter: LogFilter, live: boolean): () => void {
  let stopped = false;
  let source: EventSource | null = null;
  let again: ReturnType<typeof setTimeout> | undefined;
  let soon: ReturnType<typeof setTimeout> | undefined;
  let fresh: LogLine[] = [];
  // One that ends late, after another began, does nothing.
  let turn = 0;

  const close = () => {
    turn++;
    clearTimeout(again);
    clearTimeout(soon);
    soon = undefined;
    fresh = [];
    source?.close();
    source = null;
  };
  const of = logQuery(filter);
  const start = async () => {
    close();
    const mine = turn;
    try {
      const got = await api<{ entries: LogLine[]; last_seq: number; modules: string[] }>(`/api/logs?${of}`);
      if (mine !== turn) return;
      log.value = joined(log.value, { lines: got.entries, modules: got.modules, of }, filter.since);
      logFailed.value = null;
      if (!live) return;
      await ensureSession();
      if (mine !== turn) return;
      source = new EventSource(`/api/logs/stream?${logQuery(filter, got.last_seq)}`);
    } catch (e) {
      if (mine !== turn) return;
      // Those of another filter would pass for what was asked.
      if (log.value?.of !== of) log.value = null;
      logFailed.value = e instanceof Error ? e.message : String(e);
      if (live) again = setTimeout(start, AGAIN_MS);
      return;
    }
    source.addEventListener("log", (event: MessageEvent<string>) => {
      if (mine !== turn) return;
      fresh.push(JSON.parse(event.data) as LogLine);
      soon ??= setTimeout(() => {
        soon = undefined;
        if (log.value) log.value = withLines(log.value, fresh);
        fresh = [];
      }, TOGETHER_MS);
    });
    // Read anew, not joined again: a daemon that restarted counts from 1.
    source.onerror = () => {
      close();
      again = setTimeout(start, AGAIN_MS);
    };
  };

  // A hidden page keeps no stream open.
  const seen = () => {
    if (stopped || !live) return;
    if (document.hidden) close();
    else void start();
  };
  document.addEventListener("visibilitychange", seen);
  if (!live || !document.hidden) void start();
  return () => {
    stopped = true;
    document.removeEventListener("visibilitychange", seen);
    close();
  };
}

/** "announce::runner": every module is one of Hydranos. */
export const shortModule = (module: string) => module.replace(/^hydranos::/, "");
/** One line of the text to copy or keep, in UTC as the daemon writes it. */
const asText = ({ ts, level, module, msg }: LogLine) =>
  `${ts.replace("T", " ").replace("Z", "").slice(0, 23)}  ${level.padEnd(5)} ${shortModule(module).padEnd(20)} ${msg}`;
export const logText = (lines: readonly LogLine[]) => lines.map(asText).join("\n");

/** A new issue, with the version filled in. The lines are left to paste: they can hold what is private. */
export function issueLink(version: string): string {
  const body = `**Describe the issue**\n\n\n**Version:** ${version}\n\n**Logs** (paste from the Logs page, check for your public IP and names before posting):\n\`\`\`\n\n\`\`\`\n`;
  return `https://github.com/Kheopsian/Hydranos/issues/new?${new URLSearchParams({ title: "[bug] ", body })}`;
}
