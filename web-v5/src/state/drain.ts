import { computed, signal } from "@preact/signals";
import { api } from "../api/client";

/** A disk the race engines of this node write to. Sizes are the quota's when it has one. */
export interface RaceDisk {
  /** Where it is mounted. */
  id: string;
  total: number;
  used: number;
  free: number;
  used_pct: number;
  /** With what the downloads under way still have to write: the drain looks at this one. */
  alloc_pct: number;
  torrents: number;
  quota: number | null;
  disk_total: number;
  disk_used: number;
  enabled: boolean;
  high_watermark: number;
  low_watermark: number;
  /** It follows the settings of the engine. */
  inherited: boolean;
  trim_after_drain: boolean;
  last_trim: { at: number; secs?: number; error?: string } | null;
  trim_blocked: "no_cap" | "unsupported" | null;
}
/** /api/drain/status */
export interface Drains {
  check_interval: number;
  default_enabled: boolean;
  default_high_watermark: number;
  default_low_watermark: number;
  volumes: readonly RaceDisk[];
}
/** One line of /api/drain/history, the latest first. */
export interface Drain {
  timestamp: number;
  volume: string;
  before_pct: number;
  after_pct: number;
  deleted: number;
  graduated: number;
  stuck: number;
  unfinished: number;
  freed: number;
  deleted_bytes: number;
}
/** One line of /api/drain/graduations. */
export interface Graduation {
  info_hash: string;
  name: string;
  state: "running" | "queued";
  copied: number;
  total: number;
}
/** /api/drain/now */
export interface Drained {
  status: "ok" | "no_drain_needed" | "no_volume";
  deleted?: number;
  graduated?: number;
  stuck?: number;
  unfinished?: number;
  freed_bytes?: number;
}

export const drains = signal<Drains | null>(null);
export const drained = signal<readonly Drain[]>([]);
/** The last read failed: what is shown is from before. */
export const drainsFailed = signal(false);

export async function readDrains(): Promise<void> {
  try {
    drains.value = await api<Drains>("/api/drain/status");
    drainsFailed.value = false;
  } catch {
    drainsFailed.value = true;
  }
}
/** False when it could not be read. */
export async function readDrained(): Promise<boolean> {
  try {
    drained.value = await api<Drain[]>("/api/drain/history");
    return true;
  } catch {
    return false;
  }
}
export const readGraduations = () => api<Graduation[]>("/api/drain/graduations");

/** Whatever is on show, read again every `every` ms. Returns the way to stop. */
export function every(read: () => unknown, ms: number): () => void {
  void read();
  const timer = setInterval(() => !document.hidden && void read(), ms);
  return () => clearInterval(timer);
}

const DAY = 86_400;
/**
 * What the last drain of each disk could not clear. A line is written only when
 * a drain did something or got stuck, so one from days ago says nothing of now.
 */
export function heldBy(lines: readonly Drain[], now = Date.now() / 1000): ReadonlyMap<string, Drain> {
  const last = new Map<string, Drain>();
  for (const line of lines) {
    const seen = last.get(line.volume);
    if (line.timestamp >= now - DAY && (!seen || line.timestamp > seen.timestamp)) last.set(line.volume, line);
  }
  return new Map([...last].filter(([, line]) => line.stuck + line.unfinished > 0));
}
export const held = computed(() => heldBy(drained.value));
/** Torrents that keep a race disk full, whatever the drain does. */
export const heldCount = computed(() => [...held.value.values()].reduce((sum, d) => sum + d.stuck + d.unfinished, 0));

/** The settings of a disk, as typed. */
export interface DrainDraft {
  enabled: boolean;
  high: string;
  low: string;
  inherited: boolean;
  /** In GB of 10^9 bytes. Empty for the whole disk. */
  quota: string;
  trim: boolean;
}
export const draftOf = (disk: RaceDisk): DrainDraft => ({
  enabled: disk.enabled,
  high: String(disk.high_watermark),
  low: String(disk.low_watermark),
  inherited: disk.inherited,
  // The daemon cuts what is left of a byte.
  quota: disk.quota ? String(Number((disk.quota / 1e9).toFixed(3))) : "",
  trim: disk.trim_after_drain,
});

const share = (text: string) => (/^\d{1,3}$/.test(text.trim()) ? Number(text) : NaN);
/** The part of a disk typed, from 1 to 100, or null. */
export function markOf(text: string): number | null {
  const n = share(text);
  return n >= 1 && n <= 100 ? n : null;
}
/** Bytes, 0 for none, or null when it is no size. */
export function quotaOf(text: string): number | null {
  const clean = text.trim().replace(",", ".");
  if (!clean) return 0;
  return /^\d+(\.\d+)?$/.test(clean) ? Math.round(Number(clean) * 1e9) : null;
}

/** What is wrong with the marks typed. Those left as they were are not looked at: without settings they are 0. */
export function wrongMarks(disk: RaceDisk, draft: DrainDraft): "mark" | "order" | null {
  if (draft.inherited || (draft.high === String(disk.high_watermark) && draft.low === String(disk.low_watermark)))
    return null;
  const [high, low] = [markOf(draft.high), markOf(draft.low)];
  return high === null || low === null ? "mark" : low >= high ? "order" : null;
}

/** What to send for the settings that changed, or null when one cannot be sent. */
export function policyOf(disk: RaceDisk, draft: DrainDraft): Record<string, unknown> | null {
  const was = draftOf(disk);
  const quota = quotaOf(draft.quota);
  if (wrongMarks(disk, draft) || quota === null) return null;
  const own = !draft.inherited;
  return {
    ...(draft.inherited && !disk.inherited && { inherit: true }),
    // Never one that was not touched: another client may have changed it since.
    ...(own && draft.enabled !== was.enabled && { enabled: draft.enabled }),
    ...(own && draft.high !== was.high && { high_watermark: markOf(draft.high) }),
    ...(own && draft.low !== was.low && { low_watermark: markOf(draft.low) }),
    ...(draft.quota !== was.quota && { quota_gb: quota / 1e9 }),
    ...(draft.trim !== disk.trim_after_drain && { trim_after_drain: draft.trim }),
  };
}

export async function savePolicy(volume: string, changes: Record<string, unknown>): Promise<void> {
  await api("/api/drain/policy", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ volume, ...changes }),
  });
  await readDrains();
}

/** The drains asked for here, by disk: under way, or how they ended. */
export const asked = signal<ReadonlyMap<string, "busy" | Drained | Error>>(new Map());

export async function drainNow(volume: string): Promise<void> {
  const put = (now: "busy" | Drained | Error) => (asked.value = new Map(asked.value).set(volume, now));
  put("busy");
  try {
    put(await api<Drained>(`/api/drain/now?volume=${encodeURIComponent(volume)}`, { method: "POST" }));
  } catch (e) {
    put(e instanceof Error ? e : new Error(String(e)));
  }
  void readDrains();
  void readDrained();
}
