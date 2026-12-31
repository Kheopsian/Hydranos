import { signal } from "@preact/signals";
import { api } from "../api/client";
import type { Engine, EngineSamples, Performance, Sample } from "../api/types";
import { history, type Point } from "./roles";

export const SPANS = { "15m": 900, "1h": 3600, "6h": 21_600, "24h": 86_400, "7d": 604_800, "30d": 2_592_000 } as const;
export type Span = keyof typeof SPANS;

/** What the charts read of a sample. Some are missing or 0 when an older version wrote it. */
export interface Measured extends Sample {
  race_announce_rate?: number;
  hoard_announce_rate?: number;
  /** What the schedule asks for. */
  hoard_announce_needed?: number;
  hoard_announce_late?: number;
  /** Seconds, of those that are late. */
  hoard_announce_lag_p50?: number;
  hoard_announce_lag_p90?: number;
  /** How many can be out at once. 0 when it was not measured. */
  hoard_announce_concurrency?: number;
  hoard_announce_throttled_pct?: number;
  iowait_pct?: number;
  arc_miss_per_sec?: number;
}
export const RACE_EVENTS = ["added", "completed", "first_upload"] as const;
export interface RaceEvent {
  ts: number;
  event: (typeof RACE_EVENTS)[number] | (string & {});
}
export interface Past {
  span: Span;
  from: number;
  to: number;
  samples: readonly Measured[];
  upload: readonly Point[];
  peers: readonly Point[];
  events: readonly RaceEvent[];
}

/** More could not be told apart on most screens. */
const POINTS = 600;
/** Up to 5 s each, the samples keep times of their own, and those of the other engines match none of them. */
const CLOSEST = 6;
export async function readPast(span: Span, engines: readonly Engine[]): Promise<Past> {
  const to = Math.floor(Date.now() / 1000);
  const from = to - SPANS[span];
  const window = `start=${from}&end=${to}`;
  const points = Math.min(POINTS, SPANS[span] / CLOSEST);
  const [samples, extra, events] = await Promise.all([
    api<Measured[]>(`/api/benchmark/range?${window}&points=${points}`),
    api<EngineSamples>(`/api/benchmark/engines?${window}&points=${points}`),
    api<RaceEvent[] | null>(`/api/benchmark/race-events?${window}`),
  ]);
  return { span, from, to, samples, upload: history(samples, extra, engines), peers: history(samples, extra, engines, "peers"), events: events ?? [] };
}
/** The longer the span, the less a new point changes. */
export const pauseOf = (span: Span) => Math.min(300, Math.max(15, SPANS[span] / 60)) * 1000;

/** The raw samples of the last minutes, whatever the charts show. */
export function readRecent(): Promise<Measured[]> {
  const to = Math.floor(Date.now() / 1000);
  return api<Measured[]>(`/api/benchmark/range?start=${to - 300}&end=${to}&bucket=5`);
}

/** The mean over the seconds before each point: the trackers are asked in waves. */
export function smooth(points: readonly { ts: number; value: number }[], window: number): { ts: number; value: number }[] {
  let sum = 0;
  let first = 0;
  return points.map(({ ts, value }, i) => {
    sum += value;
    while (ts - (points[first]?.ts ?? ts) > window) sum -= points[first++]?.value ?? 0;
    // Adding and taking away can end a hair under 0.
    return { ts, value: Math.max(0, sum / (i - first + 1)) };
  });
}

export const BARS = 20;
/** What was sent in each part of the span. A hole in the history counts as one step. */
export function volumes(points: readonly Point[], from: number, to: number): { race: number; hoard: number }[] {
  const bars = Array.from({ length: BARS }, () => ({ race: 0, hoard: 0 }));
  const step = stepOf(points);
  points.forEach((p, i) => {
    const bar = bars[Math.min(BARS - 1, Math.floor(((p.ts - from) / (to - from)) * BARS))];
    const before = points[i - 1];
    if (!bar || !before) return;
    const time = Math.min(step, p.ts - before.ts);
    bar.race += p.race * time;
    bar.hoard += p.hoard * time;
  });
  return bars;
}
export function eventBars(events: readonly RaceEvent[], from: number, to: number): number[][] {
  const bars = Array.from({ length: BARS }, () => RACE_EVENTS.map(() => 0));
  for (const { ts, event } of events) {
    const bar = bars[Math.min(BARS - 1, Math.floor(((ts - from) / (to - from)) * BARS))];
    const kind = RACE_EVENTS.findIndex((e) => e === event);
    if (bar && kind >= 0) bar[kind] = (bar[kind] ?? 0) + 1;
  }
  return bars;
}

/** Points further apart than this many steps have a hole between them. */
export const GAP = 4;
/** The usual time between two points: the one in the middle. */
export function stepOf(points: readonly { ts: number }[]): number {
  const steps = points.slice(1).map((p, i) => p.ts - (points[i]?.ts ?? 0));
  return steps.sort((a, b) => a - b)[Math.floor(steps.length / 2)] ?? 0;
}

// ---- Can it keep up?

export type Tone = "good" | "warn" | "bad";
export interface Announces {
  rate: number;
  needed: number;
  /** Refused because there were too many, a share of 1. */
  refused: number;
  late: number;
  /** Seconds that half of the late ones are under. */
  lag: number;
  pace: Tone;
  delay: Tone;
}
/** Null when it was not measured. */
export function announcesOf(recent: readonly Measured[]): Announces | null {
  const last = recent.at(-1);
  if (!last?.hoard_announce_concurrency) return null;
  // The last minute only: after a restart the need starts again from 0, while older samples hold the rate from before.
  const minute = recent.filter((s) => s.ts > last.ts - 60);
  const rate = minute.reduce((sum, s) => sum + (s.hoard_announce_rate ?? 0), 0) / minute.length;
  const needed = last.hoard_announce_needed ?? 0;
  const refused = (last.hoard_announce_throttled_pct ?? 0) / 100;
  const late = last.hoard_announce_late ?? 0;
  const share = needed > 0 ? rate / needed : 1;
  return {
    rate,
    needed,
    refused,
    late,
    lag: last.hoard_announce_lag_p50 ?? 0,
    pace: share < 0.9 || refused >= 0.02 ? "bad" : share < 0.95 || refused >= 0.005 ? "warn" : "good",
    delay: !late ? "good" : (last.hoard_announce_lag_p90 ?? 0) < 300 ? "warn" : "bad",
  };
}

type Counters = NonNullable<Performance["read_cache"]>;
const kept: { at: number; now: Counters }[] = [];
/** What the read cache did over the last minute. It only counts since the start. */
export const cache = signal<{ hit: number | null; wasted: number | null }>({ hit: null, wasted: null });
export function noteCache(now: Counters, at = Date.now()): void {
  // The daemon started again: its counts did too.
  if (now.hits < (kept.at(-1)?.now.hits ?? 0)) kept.length = 0;
  kept.push({ at, now });
  while (kept.length > 1 && at - (kept[0]?.at ?? at) > 60_000) kept.shift();
  const first = kept[0]?.now ?? now;
  const share = (part: number, whole: number) => (whole > 0 ? Math.min(1, part / whole) : null);
  const hits = now.hits - first.hits;
  cache.value = {
    hit: share(hits, hits + now.reads - first.reads),
    wasted: share(now.prefetch_wasted - first.prefetch_wasted, now.prefetch_issued - first.prefetch_issued),
  };
}

// ---- Two periods, one after the other

export interface Side {
  avg: number;
  max: number;
  p95: number;
}
interface Compared {
  metrics: Record<string, { p1: Side; p2: Side }> | null;
  p1_count: number;
  p2_count: number;
}
export const compare = (start: number, mid: number, end: number) => api<Compared>(`/api/benchmark/compare?start=${start}&mid=${mid}&end=${end}`);

/** What is compared, in this order, and whether more of it is better. The daemon answers with more, some of it never measured. */
export const METRICS = {
  race_upload_rate: { as: "speed", more: "better" },
  race_download_rate: { as: "speed", more: "better" },
  race_peers: { as: "count", more: "better" },
  race_uploading: { as: "count", more: "better" },
  race_torrents: { as: "count", more: null },
  hoard_upload_rate: { as: "speed", more: "better" },
  hoard_peers: { as: "count", more: "better" },
  hoard_with_peers: { as: "count", more: "better" },
  hoard_uploading: { as: "count", more: "better" },
  hoard_announce_rate: { as: "rate", more: null },
  iowait_pct: { as: "percent", more: "worse" },
  arc_size_bytes: { as: "bytes", more: null },
  arc_hit_rate_pct: { as: "percent", more: "better" },
  arc_demand_hit_rate_pct: { as: "percent", more: "better" },
  arc_miss_per_sec: { as: "rate", more: "worse" },
  arc_demand_miss_per_sec: { as: "rate", more: "worse" },
  arc_ghost_hits_per_sec: { as: "rate", more: null },
} as const;
export type Metric = keyof typeof METRICS;
/** How much the mean moved, a share of what it was. Null from nothing, which has no share. */
export const moved = ({ p1, p2 }: { p1: Side; p2: Side }) => (p1.avg ? (p2.avg - p1.avg) / Math.abs(p1.avg) : p2.avg ? null : 0);
/** Below 1% it is the same. */
export function verdict(metric: Metric, share: number | null): "better" | "worse" | null {
  const { more } = METRICS[metric];
  if (!more || share === null || Math.abs(share) < 0.01) return null;
  return share > 0 === (more === "better") ? "better" : "worse";
}
