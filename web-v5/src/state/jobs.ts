import { signal } from "@preact/signals";
import { api, ApiError, send } from "../api/client";
import type { Engine, Role } from "../api/types";
import { mask } from "./private";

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
/** The failures nobody took care of yet: nothing newer was asked for the same torrent or tracker. */
export const unsettled = signal<readonly Job[]>([]);
export const jobsUnread = signal(false);

/** An answer that never comes would hold back every read after it. */
const PATIENCE_MS = 30_000;
const list = (which: "active=1" | "active=0" | "unsettled=1") => api<Job[]>(`/api/jobs?${which}&limit=${MOST}`, { signal: AbortSignal.timeout(PATIENCE_MS) });
let reading: Promise<void> | null = null;
/** Joins the read under way: one that is slow must not be given up for the next. */
export const readJobs = (): Promise<void> => (reading ??= read().finally(() => (reading = null)));
/** What was just changed is in it. */
export async function readJobsAnew(): Promise<void> {
  await reading;
  await readJobs();
}
async function read(): Promise<void> {
  try {
    // In this order: one that ends in between is in both, and not in none.
    const now = await list("active=1");
    const [over, failed] = await Promise.all([list("active=0"), list("unsettled=1")]);
    const ids = new Set(over.map((j) => j.id));
    active.value = now.filter((j) => !ids.has(j.id));
    ended.value = over;
    unsettled.value = failed;
    jobsUnread.value = false;
  } catch {
    jobsUnread.value = true;
  }
}

export const nameOf = ({ params, info_hash }: Job) => params?.name || info_hash || "?";
/** The same, to draw. The job of a tracker is named by its hosts. */
export const called = (job: Job) => mask[job.type === "tracker_rehost" ? "text" : "name"](nameOf(job));
/** Files that go to another folder of this machine. */
export const movesFiles = ({ type }: Job) => type === "graduate" || type === "move_data";
/** A move inside an engine goes on to its end, or files would be in two places. */
export const canStop = ({ type, state }: Job) => state === "queued" || state === "waiting" || (state === "running" && (type === "graduate" || type === "tracker_rehost"));
export async function stopJob({ id }: Job): Promise<void> {
  try {
    await send("DELETE", `/api/jobs/${encodeURIComponent(id)}`);
  } catch (e) {
    await readJobsAnew();
    // It ended before it could be stopped.
    if (e instanceof ApiError && !active.value?.some((j) => j.id === id)) return;
    throw e;
  }
  await readJobsAnew();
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

/** Whether files that move to the folder of their category go to `target`: there, or in the folder of their own that they have. */
export function inFolderOf(root: string, target: string, name: string): boolean {
  const plain = (path: string) => path.replace(/\\/g, "/").replace(/\/+$/, "");
  const [from, to] = [plain(root), plain(target)];
  if (!from || to === from) return !!from;
  const own = to.startsWith(`${from}/`) ? to.slice(from.length + 1) : "";
  return own !== "" && (own === name || own === name.replace(/\.[^.]*$/, ""));
}

/** Moving would leave the other names of the files behind. */
export class HardLinks extends Error {}
/** Ask again for a move to another engine, to this folder. */
export async function graduateAgain({ info_hash = "", params = {} }: Job, folder: string, breakLinks: boolean): Promise<void> {
  try {
    await send("POST", `/api/torrents/${info_hash}/graduate?engine=${encodeURIComponent(params.from_engine ?? "")}`, {
      engine: params.to_engine,
      category: params.to_category,
      save_path: folder,
      allow_breaking_hardlinks: breakLinks,
    });
  } catch (e) {
    throw e instanceof ApiError && e.body?.reason === "hardlinks" ? new HardLinks() : e;
  }
}
