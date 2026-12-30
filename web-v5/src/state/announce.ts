import { signal } from "@preact/signals";
import { api } from "../api/client";
import type { Role } from "../api/types";
import type { Point } from "./roles";

/** One line of /api/trackers. */
export interface TrackerRow {
  host: string;
  torrents: number;
  /** `error`: only failures so far. */
  status: "ok" | "error" | "never";
  /** -1 when nothing is declared, which is not 0. */
  min_seed_hours: number;
  ip_mode: string;
  passkey_set: boolean;
  passkey_unplaced: boolean;
  hidden: boolean;
  muted: boolean;
  /** When it last answered. `status` forgets it once another tracker of the same torrents has answered. */
  interval_seen_at: number | null;
}
interface HostHealth {
  errors?: { class: string; count: number }[];
  severity: "red" | "amber" | "none" | "muted" | "hidden";
  verify?: { verdict: string };
}
/** One line of /api/benchmark/trackers/current. */
export interface TrackerFigures {
  engine: string;
  tracker: string;
  upload_rate: number;
  download_rate: number;
  cum_uploaded: number;
  cum_downloaded: number;
  seed_size: number;
}

export const STANDINGS = ["red", "amber", "failing", "ok", "never", "muted"] as const;
/** How a tracker does. `failing`: no answer yet, for a reason the daemon gives no weight. `never`: nothing to tell. */
export type Standing = (typeof STANDINGS)[number];

export interface Tracker extends TrackerRow {
  /** Its host, without the user part it can have, which can be a passkey. */
  name: string;
  standing: Standing;
  answered: boolean;
  /** Errors of the last hour, by engine, the most frequent first. */
  faults: readonly { engine: string; classes: readonly { class: string; count: number }[] }[];
  /** Null when they could not be read. */
  errors: number | null;
  /** The address family it does not list an engine under. */
  unlisted: { engine: string; family: "v4" | "v6" } | null;
  figures: readonly TrackerFigures[];
  /** Null when they could not be read, and so the four others. */
  upload: number | null;
  download: number | null;
  uploaded: number | null;
  downloaded: number | null;
  seedSize: number | null;
}

export type Health = Record<string, { hosts?: Record<string, HostHealth> }>;

const WEIGHT = ["red", "amber", "muted"] as const;

/** One tracker for all the engines: the worst they say of it holds. Null for what could not be read. */
export function trackersOf(
  rows: readonly TrackerRow[],
  health: Health | null,
  figures: readonly TrackerFigures[] | null,
): Tracker[] {
  const mine = new Map<string, TrackerFigures[]>();
  for (const f of figures ?? []) mine.set(f.tracker, [...(mine.get(f.tracker) ?? []), f]);
  return rows.map((row) => {
    const seen = Object.entries(health ?? {}).flatMap(([engine, { hosts }]) => {
      const at = hosts?.[row.host];
      return at ? [{ engine, ...at }] : [];
    });
    const faults = seen.flatMap(({ engine, errors = [] }) =>
      errors.length ? [{ engine, classes: errors.toSorted((a, b) => b.count - a.count) }] : [],
    );
    const worst = WEIGHT.find((w) => seen.some((s) => s.severity === w));
    const unlisted = seen.flatMap(({ engine, verify }) => {
      const family = /^(v[46])_missing$/.exec(verify?.verdict ?? "")?.[1] as "v4" | "v6" | undefined;
      return family ? [{ engine, family }] : [];
    });
    const answered = row.status === "ok" || row.interval_seen_at !== null;
    const own = mine.get(row.host) ?? [];
    const sum = (pick: (f: TrackerFigures) => number) => (figures ? own.reduce((n, f) => n + pick(f), 0) : null);
    return {
      ...row,
      name: row.host.replace(/^.*@/, ""),
      answered,
      standing: worst ?? (row.muted ? "muted" : answered ? "ok" : row.status === "error" ? "failing" : "never"),
      faults,
      errors: health && faults.reduce((n, f) => n + f.classes.reduce((m, c) => m + c.count, 0), 0),
      unlisted: unlisted[0] ?? null,
      figures: own,
      upload: sum((f) => f.upload_rate),
      download: sum((f) => f.download_rate),
      uploaded: sum((f) => f.cum_uploaded),
      downloaded: sum((f) => f.cum_downloaded),
      seedSize: sum((f) => f.seed_size),
    };
  });
}

/** Null until they are read. The last ones stay when a read fails. */
export const trackers = signal<readonly Tracker[] | null>(null);
export const trackersFailed = signal(false);

export async function readTrackers(): Promise<void> {
  // Without its errors or its figures, a tracker can still be told of.
  const [rows, health, figures] = await Promise.all([
    api<TrackerRow[]>("/api/trackers").catch(() => null),
    api<Health>("/api/announce/health").catch(() => null),
    api<TrackerFigures[]>("/api/benchmark/trackers/current").catch(() => null),
  ]);
  trackersFailed.value = !rows || !health || !figures;
  if (rows) trackers.value = trackersOf(rows, health, figures);
}

/** Seen and accepted: out of the alerts, still announced to. */
export async function acknowledge(host: string, muted: boolean): Promise<void> {
  const { persisted } = await api<{ persisted: boolean }>("/api/announce/mute", {
    method: "POST",
    body: JSON.stringify({ host, muted }),
  });
  if (!persisted) throw new Error();
  await readTrackers();
}

/** The upload of a tracker over the last `span` seconds, by role. */
export async function uploadOf(host: string, span: number, roleOf: (engine: string) => Role): Promise<Point[]> {
  const end = Math.floor(Date.now() / 1000);
  const rows = await api<{ ts: number; engine: string; upload_rate: number }[]>(
    `/api/benchmark/trackers/range?start=${end - span}&end=${end}&tracker=${encodeURIComponent(host)}`,
  );
  return stacked(rows, roleOf);
}

export function stacked(
  rows: readonly { ts: number; engine: string; upload_rate: number }[],
  roleOf: (engine: string) => Role,
): Point[] {
  const points = new Map<number, Point>();
  for (const { ts, engine, upload_rate } of rows) {
    const point = points.get(ts) ?? { ts, race: 0, hoard: 0 };
    point[roleOf(engine)] += upload_rate;
    points.set(ts, point);
  }
  return [...points.values()].sort((a, b) => a.ts - b.ts);
}

export interface FaultSample {
  message: string;
  count: number;
  ago_mins: number;
  info_hash: string;
  name: string;
  /** The filter of the lists that finds its torrents. */
  list_class: string;
}
/** /api/announce/errors */
export interface Faults {
  engines: { engine: string; classes: { class: string; count: number; samples: FaultSample[] }[] }[];
}
export const readFaults = (host: string) => api<Faults>(`/api/announce/errors?host=${encodeURIComponent(host)}`);
