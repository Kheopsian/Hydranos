import { signal } from "@preact/signals";
import { api, ApiError } from "../api/client";
import type { Field } from "./filters";
import { asBody, countOf, type Label, type Selection, type TorrentPicks } from "./selection";

export type Action =
  | "stop"
  | "start"
  | "pin"
  | "unpin"
  | "reannounce"
  | "recheck"
  | "remove"
  | "category"
  | "tags"
  | "location"
  | "limits"
  | "share_limits"
  | "download_order"
  | "seed_only"
  | "copy"
  | "move-engine"
  | "handoff"
  | "node-fetch"
  | "node-move"
  | "replace-announce";

/** The daemon's account of an action on several torrents. */
export interface Progress {
  total: number;
  done: number;
  /** How many torrents ended in each way. */
  tally: Record<string, number>;
  failed: number;
  errors: string[];
  finished: boolean;
  cancelled: boolean;
  /** Moves that would break hard links, and wait for a yes. */
  consent?: { items: { hash: string; agent: string }[]; files: number; bytes: number };
}
/** What an action takes besides the torrents, as the daemon names it. */
export interface Params {
  delete_files?: boolean;
  tags?: string[];
  op?: "add" | "remove";
  category?: string;
  move_files?: boolean;
  location?: string;
  allow_breaking_hardlinks?: boolean;
  /** KiB/s. 0 is none of its own. */
  up_kib?: number;
  down_kib?: number;
  /** Times in minutes. -2 is the engine's, -1 is none. */
  ratio_limit?: number;
  seeding_time_limit?: number;
  inactive_seeding_time_limit?: number;
  sequential?: boolean;
  first_last_piece?: boolean;
  seed_only?: boolean;
  /** Where it goes: an engine, here or on a node. */
  engine?: string;
  node?: string;
  from_engine?: string;
  /** What becomes of the copy here once the node has it. */
  then?: "keep" | "remove";
  /** An announce address and its new one. They hold passkeys: never shown. */
  from?: string;
  to?: string;
}
export interface Task extends Progress {
  id: number;
  /** The daemon's name for it, once it has started. */
  job?: string;
  /** The daemon runs actions. An edit of the trackers and an export only show up here when they fail. */
  action: Action | "trackers" | "export" | "add";
  params: Params;
  /** The tag, the category, the folder or the setting. */
  about?: string;
  /** The daemon refused it, no longer knows it, or does not answer. */
  trouble?: string;
  /** Sent, and maybe received: nobody knows whether it runs. */
  unsure?: boolean;
  /** Why it could not be cancelled. */
  uncancelled?: string;
}

type Question =
  /** The filters match more torrents than the user was told. */
  | { kind: "grown"; action: Action; deletes: boolean; count: number }
  /** A move to another disk leaves the other names of the files behind. */
  | { kind: "links"; action: Action; about?: string; count: number; files: number; bytes: number };
export type Asked = Question & { answer: (go: boolean) => void };

export const tasks = signal<readonly Task[]>([]);
/** Asked one after the other. */
export const questions = signal<readonly Asked[]>([]);

/** Outcomes with nothing left to read or do. */
const PLAIN = ["ok", "unchanged", "queued", "in_flight"];
/** How long one that went well stays on screen, and one that has more to say. */
const LINGER_MS = 4000;
const READ_MS = 12_000;
const POLL_MS = 1000;
/** Missed answers before saying so. The action goes on without us. */
const MISSES = 3;

const plain = (task: Task) =>
  task.finished &&
  task.total > 0 &&
  !task.trouble &&
  !task.unsure &&
  !task.cancelled &&
  !task.failed &&
  Object.entries(task.tally).every(([key, n]) => !n || PLAIN.includes(key));

/** How long it stays once it is over. Null: something failed, so it stays until it is closed. */
export function stays(task: Task): number | null {
  if (plain(task)) return LINGER_MS;
  const failed = task.trouble || task.unsure || task.uncancelled || task.failed || task.errors.length || task.tally.failed || task.tally.unsure;
  return task.finished && !failed ? READ_MS : null;
}

export const dismiss = (id: number) => {
  tasks.value = tasks.value.filter((t) => t.id !== id);
};
function leave(id: number) {
  const task = tasks.value.find((t) => t.id === id);
  const ms = task && stays(task);
  if (ms) setTimeout(dismiss, ms, id);
}
const change = (id: number, next: Partial<Task>) => {
  tasks.value = tasks.value.map((t) => (t.id === id ? { ...t, ...next } : t));
};
const wait = (ms: number) => new Promise((done) => setTimeout(done, ms));
const words = (e: unknown) => (e instanceof Error ? e.message : String(e));

export async function cancel({ id, job }: Task) {
  change(id, { uncancelled: undefined });
  try {
    await api(`/api/selection/jobs/${job}/cancel`, { method: "POST" });
  } catch (e) {
    // Forgotten by the daemon: the next look at it says so.
    if (!(e instanceof ApiError && e.status === 404)) change(id, { uncancelled: words(e) });
  }
}

/** Files here go with it, now or once a node has them. */
const deletes = (params: Params) => params.delete_files === true || params.then === "remove";

interface Order {
  action: Action;
  body: ReturnType<typeof asBody>;
  params: Params;
  total: number;
  about?: string;
  /** What it was asked for, unless it is a second go. */
  selection?: Selection;
}

async function follow(id: number, job: string, order: Order, picks: TorrentPicks) {
  let misses = 0;
  for (let pause = 150; ; pause = Math.min(POLL_MS, pause * 1.5)) {
    await wait(pause);
    try {
      const now = await api<Progress & { id: string }>(`/api/selection/jobs/${job}`);
      misses = 0;
      // Its id is the daemon's: the task keeps its own.
      change(id, { ...now, id, trouble: undefined });
      if (now.finished) {
        relabel(order, now, picks);
        break;
      }
    } catch (e) {
      // Refused for good, or only out of reach for now.
      const over = e instanceof ApiError && e.status < 500;
      if (over || ++misses >= MISSES) change(id, { finished: over, trouble: words(e) });
      if (over) break;
    }
  }
  picks.list.changed();
  await settleLinks(id, order, picks);
  leave(id);
}

/** Show the new label on what is selected, once every torrent has it. */
function relabel({ action, params, selection }: Order, end: Progress, picks: TorrentPicks) {
  const { ok = 0, unchanged = 0 } = end.tally;
  // Otherwise nobody knows which: the list says it when it is read again.
  if (!selection || end.cancelled || ok + unchanged < end.total) return;
  const labels: Label[] =
    action === "tags"
      ? (params.tags ?? []).map((tag) => ({ tag, on: params.op === "add" }))
      : action === "category" && !params.move_files
        ? [{ category: params.category ?? "" }]
        : [];
  for (const label of labels) picks.relabel(selection, label);
}

/** Ask once about every move that would break hard links, and do those again on a yes. */
async function settleLinks(id: number, order: Order, picks: TorrentPicks) {
  const task = tasks.value.find((t) => t.id === id);
  if (!task?.consent?.items.length) return;
  const { items, files, bytes } = task.consent;
  const { action, about } = order;
  // Cancelled: it must not start again.
  const go = !task.cancelled && (await ask({ kind: "links", action, about, count: items.length, files, bytes }));
  const { needs_consent = 0, ...tally } = task.tally;
  change(id, { tally: go ? tally : { ...tally, left_in_place: needs_consent } });
  if (!go) return;
  // The second task tells the rest.
  if (!task.failed && !Object.values(tally).some(Boolean)) dismiss(id);
  const body = { items: items.map(({ hash, agent }) => ({ hash, agent })) };
  const params = { ...order.params, allow_breaking_hardlinks: true };
  void start({ action, about, body, params, total: items.length }, picks);
}

async function ask(question: Question): Promise<boolean> {
  let mine: Asked | undefined;
  const go = await new Promise<boolean>((answer) => {
    mine = { ...question, answer };
    questions.value = [...questions.value, mine];
  });
  questions.value = questions.value.filter((q) => q !== mine);
  return go;
}

let last = 0;

const NEW = { params: {}, total: 0, done: 0, tally: {}, failed: 0, errors: [], finished: false, cancelled: false };
/** Say that something failed, in the place where the tasks are. */
export function complain(action: Task["action"], trouble: string, about?: string) {
  tasks.value = [...tasks.value, { ...NEW, id: ++last, action, about, finished: true, trouble }];
}

/** Show something this page does itself. Returns the way to tell how far it is. */
export function watch(action: Task["action"], total: number): (next: Partial<Task>) => void {
  const id = ++last;
  tasks.value = [...tasks.value, { ...NEW, id, action, total }];
  return (next) => {
    change(id, next);
    if (next.finished) leave(id);
  };
}

async function start(order: Order, picks: TorrentPicks): Promise<boolean> {
  const { action, body, params, about } = order;
  const id = ++last;
  tasks.value = [...tasks.value, { ...NEW, id, action, params, about, total: order.total }];
  for (;;) {
    try {
      const { job, total } = await api<{ job: string; total: number }>(`/api/selection/${action}`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ selection: body, params }),
      });
      change(id, { job, total });
      void follow(id, job, order, picks);
      return true;
    } catch (e) {
      const count = e instanceof ApiError && e.status === 409 ? e.body?.count : undefined;
      if (typeof count === "number" && "expect" in body) {
        if (!(await ask({ kind: "grown", action, deletes: deletes(params), count }))) {
          dismiss(id);
          return false;
        }
        body.expect = count;
        change(id, { total: count });
        continue;
      }
      const refused = e instanceof ApiError;
      change(id, { finished: true, ...(refused ? { trouble: e.message } : { unsure: true }) });
      if (!refused) picks.list.changed();
      return false;
    }
  }
}

/** Filters whose answer only a label or another tracker changes. The others move by themselves. */
const STEADY: readonly Field[] = ["tracker", "category", "tag"];

/** After these, a row is no longer where it was. */
const GONE: readonly Action[] = ["remove", "move-engine", "node-move"];

/** Actions that change nothing the steady filters look at, but their own field. */
const QUIET: Partial<Record<Action, Field | null>> = {
  tags: "tag",
  category: "category",
  "replace-announce": "tracker",
  limits: null,
  share_limits: null,
  download_order: null,
  seed_only: null,
};

/**
 * Whether what is selected is still what the user saw once the action started.
 * If the filters can match others by then, the next one would reach torrents
 * that were never selected.
 */
function lasts(action: Action, selection: Selection, params: Params): boolean {
  if (selection.by === "rows") return !GONE.includes(action);
  const touched = QUIET[action];
  if (touched === undefined || params.move_files) return false;
  return selection.filters.every((f) => STEADY.includes(f.field) && f.field !== touched);
}

/** Start an action on a selection. False when it did not start. */
export async function run(
  action: Action,
  selection: Selection,
  picks: TorrentPicks,
  params: Params = {},
  about?: string,
): Promise<boolean> {
  const body = asBody(selection, picks.view);
  const started = await start({ action, body, params, about, selection, total: countOf(selection) }, picks);
  if (started && !lasts(action, selection, params)) picks.drop(selection);
  return started;
}
