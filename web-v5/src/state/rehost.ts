import { computed, signal } from "@preact/signals";
import { api } from "../api/client";
import { readTrackers } from "./announce";

/** The latest move of a tracker to a new address, as /api/trackers/rehost tells it. */
export interface Move {
  job_id: string;
  state: "none" | "queued" | "running" | "cancelling" | "done" | "failed" | "cancelled";
  mode?: "format";
  from: string;
  to: string;
  total: number;
  done: number;
  changed: number;
  /** Without a stored torrent file. */
  skipped: number;
  failed: number;
  /** Their address does not fit the old format. */
  unmatched?: number;
  error?: string;
}
/** A new host, or a new form of the whole address. */
export type Way = { from: string; to: string } | { from_template: string; to_template: string };
export interface Found {
  torrents: number;
  unmatched?: number;
  samples?: { before: string; after: string }[];
}

const isLive = ({ state }: Move) => state === "queued" || state === "running" || state === "cancelling";
const latest = signal<Move | null>(null);
/** The one under way. */
export const moving = computed(() => (latest.value && isLive(latest.value) ? latest.value : null));
/** One that ended while this page looked on, until it is closed. */
export const moved = signal<Move | null>(null);
/** The job seen under way. The daemon also tells of a move that ended days ago. */
let awaited = "";

export async function readMove(): Promise<void> {
  let now: Move;
  try {
    now = await api<Move>("/api/trackers/rehost");
  } catch {
    return;
  }
  latest.value = now;
  if (isLive(now)) awaited = now.job_id;
  else if (awaited && now.job_id === awaited) {
    awaited = "";
    moved.value = now;
    void readTrackers();
  }
}

const post = <T>(body: object) => api<T>("/api/trackers/rehost", { method: "POST", body: JSON.stringify(body) });
/** What a move would change. Nothing is written. */
export const tryMove = (way: Way) => post<Found>({ ...way, dry_run: true });
export async function startMove(way: Way): Promise<void> {
  awaited = (await post<{ job_id: string }>(way)).job_id;
  moved.value = null;
  await readMove();
}
export async function stopMove(id: string): Promise<void> {
  await api(`/api/jobs/${encodeURIComponent(id)}`, { method: "DELETE" });
  await readMove();
}
/** The address its torrents have now, with holes for the passkey. Empty when it cannot be told. */
export const formatOf = async (host: string) =>
  (await api<{ format: string | null }>(`/api/trackers/rehost/format?host=${encodeURIComponent(host)}`)).format ?? "";
