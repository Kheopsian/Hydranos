import { signal } from "@preact/signals";
import { api, ApiError } from "../api/client";
import { asBody, countOf, type Selection, type TorrentPicks } from "./selection";

export type Action = "stop" | "start" | "pin" | "unpin" | "reannounce" | "recheck" | "remove";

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
}
export interface Task extends Progress {
  id: number;
  /** The daemon's name for it, once it has started. */
  job?: string;
  action: Action;
  /** The daemon refused it, no longer knows it, or does not answer. */
  trouble?: string;
  /** Sent, and maybe received: nobody knows whether it runs. */
  unsure?: boolean;
  /** Why it could not be cancelled. */
  uncancelled?: string;
}

/** The filters match more torrents than the user was told: asked before going on. */
export interface Grown {
  action: Action;
  deletes: boolean;
  count: number;
  answer: (go: boolean) => void;
}

export const tasks = signal<readonly Task[]>([]);
/** Asked one after the other. */
export const grown = signal<readonly Grown[]>([]);

/** Outcomes with nothing left to read or do. */
const PLAIN = ["ok", "unchanged", "queued", "in_flight"];
/** How long one that went well stays on screen. */
const LINGER_MS = 4000;
const POLL_MS = 1000;
/** Missed answers before saying so. The action goes on without us. */
const MISSES = 3;

export const plain = (task: Task) =>
  task.finished &&
  task.total > 0 &&
  !task.trouble &&
  !task.unsure &&
  !task.cancelled &&
  !task.failed &&
  Object.entries(task.tally).every(([key, n]) => !n || PLAIN.includes(key));

export const dismiss = (id: number) => {
  tasks.value = tasks.value.filter((t) => t.id !== id);
};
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

async function follow(id: number, job: string, picks: TorrentPicks) {
  let misses = 0;
  for (let pause = 150; ; pause = Math.min(POLL_MS, pause * 1.5)) {
    await wait(pause);
    try {
      const now = await api<Progress & { id: string }>(`/api/selection/jobs/${job}`);
      misses = 0;
      // Its id is the daemon's: the task keeps its own.
      change(id, { ...now, id, trouble: undefined });
      if (now.finished) break;
    } catch (e) {
      // Refused for good, or only out of reach for now.
      const over = e instanceof ApiError && e.status < 500;
      if (over || ++misses >= MISSES) change(id, { finished: over, trouble: words(e) });
      if (over) break;
    }
  }
  picks.list.changed();
  const task = tasks.value.find((t) => t.id === id);
  if (task && plain(task)) {
    await wait(LINGER_MS);
    dismiss(id);
  }
}

async function ask(question: Omit<Grown, "answer">): Promise<boolean> {
  let mine: Grown | undefined;
  const go = await new Promise<boolean>((answer) => {
    mine = { ...question, answer };
    grown.value = [...grown.value, mine];
  });
  grown.value = grown.value.filter((q) => q !== mine);
  return go;
}

let last = 0;

/** Start an action on a selection. False when it did not start. */
export async function run(
  action: Action,
  selection: Selection,
  picks: TorrentPicks,
  params: { delete_files?: boolean } = {},
): Promise<boolean> {
  const body = asBody(selection, picks.view);
  const id = ++last;
  const task: Task = {
    id,
    action,
    total: countOf(selection),
    done: 0,
    tally: {},
    failed: 0,
    errors: [],
    finished: false,
    cancelled: false,
  };
  tasks.value = [...tasks.value, task];
  for (;;) {
    try {
      const { job, total } = await api<{ job: string; total: number }>(`/api/selection/${action}`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ selection: body, params }),
      });
      change(id, { job, total });
      // The action can change what the filters match: the next one would reach
      // torrents the user never saw selected.
      if (action === "remove" || selection.by === "filters") picks.drop(selection);
      void follow(id, job, picks);
      return true;
    } catch (e) {
      const count = e instanceof ApiError && e.status === 409 ? e.body?.count : undefined;
      if (typeof count === "number" && "expect" in body) {
        if (!(await ask({ action, deletes: params.delete_files === true, count }))) {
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
