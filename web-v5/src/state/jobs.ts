import { signal } from "@preact/signals";
import { api, ApiError, send } from "../api/client";
import type { Engine, Role } from "../api/types";

/** A long piece of work, one line of /api/jobs. */
export interface Job {
  id: string;
  type: "graduate" | "move_data" | "handoff" | "tracker_rehost" | (string & {});
  state: "queued" | "running" | "cancelling" | "waiting" | "done" | "failed" | "cancelled" | (string & {});
  info_hash?: string;
  params?: {
    name?: string;
    /** A folder, a node, or the new host of a tracker. */
    target?: string;
    /** Of a move inside an engine. */
    engine?: string;
    category?: string;
    /** Of a move from one engine to another. */
    from_engine?: string;
    to_engine?: string;
    to_category?: string;
    node?: string;
  };
  /** Torrents, for a tracker. */
  progress_bytes: number;
  total_bytes: number;
  error?: string;
  created_at: number;
  updated_at: number;
}
/** The daemon is asked for no more of each. */
export const MOST = 200;

/** Null until they are read. Those under way, then the queue in its order. */
export const active = signal<readonly Job[] | null>(null);
/** The last to end first. */
export const ended = signal<readonly Job[] | null>(null);
export const jobsUnread = signal(false);

const list = (still: 0 | 1) => api<Job[]>(`/api/jobs?active=${still}&limit=${MOST}`);
let turn = 0;
export async function readJobs(): Promise<void> {
  const mine = ++turn;
  try {
    // In this order: one that ends in between is in both, and not in none.
    const now = await list(1);
    const over = await list(0);
    if (mine !== turn) return;
    const ids = new Set(over.map((j) => j.id));
    active.value = now.filter((j) => !ids.has(j.id));
    ended.value = over;
    jobsUnread.value = false;
  } catch {
    if (mine === turn) jobsUnread.value = true;
  }
}

export const nameOf = ({ params, info_hash }: Job) => params?.name || info_hash || "?";
/** Files that go to another folder of this machine. */
export const movesFiles = ({ type }: Job) => type === "graduate" || type === "move_data";
/** A move inside an engine goes on to its end, or files would be in two places. */
export const canStop = ({ type, state }: Job) => state === "queued" || state === "waiting" || (state === "running" && (type === "graduate" || type === "tracker_rehost"));
export async function stopJob({ id }: Job): Promise<void> {
  try {
    await send("DELETE", `/api/jobs/${encodeURIComponent(id)}`);
  } catch (e) {
    await readJobs();
    // It ended before it could be stopped.
    if (e instanceof ApiError && !active.value?.some((j) => j.id === id)) return;
    throw e;
  }
  await readJobs();
}

const WEEK = 7 * 24 * 3600;
/** The failures nobody took care of yet: nothing newer was asked for the same torrent or tracker. */
export function unsettled(over: readonly Job[], now: readonly Job[], at: number): Job[] {
  const about = (j: Job) => (movesFiles(j) ? `files ${j.info_hash}` : `${j.type} ${j.info_hash ?? j.params?.name}`);
  const latest = new Map<string, number>();
  for (const j of [...over, ...now]) latest.set(about(j), Math.max(latest.get(about(j)) ?? 0, j.created_at));
  return over.filter((j) => j.state === "failed" && at - j.updated_at < WEEK && j.created_at >= (latest.get(about(j)) ?? 0));
}

export interface Failure {
  /** Bytes, when the disk was too small. */
  room?: { need: number; free: number };
  /** In the words of the daemon. */
  reason: string;
  /** The files are where they were. */
  unmoved: boolean;
}
export function failureOf({ error = "" }: Job): Failure {
  const [, need, free] = /^(\d+) bytes to copy, (\d+) free/.exec(error) ?? [];
  const unmoved = /[;,] (?:the copies were removed, )?nothing (?:was )?moved$/;
  return { ...(need && free && { room: { need: Number(need), free: Number(free) } }), reason: error.replace(unmoved, ""), unmoved: unmoved.test(error) };
}

/** The engine that has the torrent of a move that failed. */
export const engineOf = ({ type, params }: Job) => (type === "graduate" ? params?.from_engine : params?.engine);
/** Its place in the lists. */
export function placeOf(job: Job, engines: readonly Engine[]): { page: Role; hash: string; agent: string } | null {
  const engine = engines.find((e) => e.id === engineOf(job));
  return engine && job.info_hash ? { page: engine.role === "race" ? "race" : "hoard", hash: job.info_hash, agent: `local-${engine.id}` } : null;
}

/** Moving would leave the other names of the files behind. */
export class HardLinks extends Error {}
/** Ask again for a move to another engine, to this folder. */
export async function graduateAgain({ info_hash = "", params = {} }: Job, folder: string, breakLinks: boolean): Promise<void> {
  try {
    await send("POST", `/api/torrents/${info_hash}/graduate`, {
      engine: params.to_engine,
      category: params.to_category,
      save_path: folder,
      allow_breaking_hardlinks: breakLinks,
    });
  } catch (e) {
    throw e instanceof ApiError && e.body?.reason === "hardlinks" ? new HardLinks() : e;
  }
}
