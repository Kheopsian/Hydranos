import { signal } from "@preact/signals";
import { api, ApiError } from "../api/client";
import type { TorrentList } from "./list";
import { asBody, type Selection } from "./selection";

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
  id: string;
  action: Action;
  /** The daemon refused it, or no longer knows it. */
  trouble?: string;
}

export const tasks = signal<readonly Task[]>([]);
/** The filters match more torrents than the user was told: asked before going on. */
export const grown = signal<{ count: number; answer: (go: boolean) => void } | null>(null);

/** Outcomes with nothing left to read or do. */
const PLAIN = ["ok", "unchanged", "queued", "in_flight"];
/** How long one that went well stays on screen. */
const LINGER_MS = 4000;
const TRIES = 5;

export const plain = (task: Task) =>
  task.finished &&
  !task.trouble &&
  !task.cancelled &&
  !task.failed &&
  Object.entries(task.tally).every(([key, n]) => !n || PLAIN.includes(key));

export const dismiss = (id: string) => {
  tasks.value = tasks.value.filter((t) => t.id !== id);
};
const change = (id: string, next: Partial<Task>) => {
  tasks.value = tasks.value.map((t) => (t.id === id ? { ...t, ...next } : t));
};
const wait = (ms: number) => new Promise((done) => setTimeout(done, ms));
const words = (e: unknown) => (e instanceof Error ? e.message : String(e));

export async function cancel(id: string) {
  try {
    await api(`/api/selection/jobs/${id}/cancel`, { method: "POST" });
  } catch {
    // It ended meanwhile, or the next look at it will say what is wrong.
  }
}

async function follow(id: string, list: TorrentList) {
  let misses = 0;
  for (let pause = 150; ; pause = Math.min(1000, pause * 1.5)) {
    await wait(pause);
    try {
      const now = await api<Progress>(`/api/selection/jobs/${id}`);
      misses = 0;
      change(id, now);
      if (now.finished) break;
    } catch (e) {
      const gone = e instanceof ApiError && e.status === 404;
      if (!gone && ++misses < TRIES) continue;
      change(id, { finished: true, trouble: words(e) });
      break;
    }
  }
  list.changed();
  const task = tasks.value.find((t) => t.id === id);
  if (task && plain(task)) {
    await wait(LINGER_MS);
    dismiss(id);
  }
}

let refusals = 0;

/** Start an action on a selection. False when it did not start. */
export async function run(
  action: Action,
  selection: Selection,
  list: TorrentList,
  params: Record<string, unknown> = {},
): Promise<boolean> {
  const body = asBody(selection, "hoard");
  for (;;) {
    try {
      const { job, total } = await api<{ job: string; total: number }>(`/api/selection/${action}`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ selection: body, params }),
      });
      const task: Task = {
        id: job,
        action,
        total,
        done: 0,
        tally: {},
        failed: 0,
        errors: [],
        finished: false,
        cancelled: false,
      };
      tasks.value = [...tasks.value, task];
      void follow(job, list);
      return true;
    } catch (e) {
      const more = e instanceof ApiError && e.status === 409 ? e.body?.count : undefined;
      if (typeof more === "number" && "expect" in body) {
        const go = await new Promise<boolean>((answer) => (grown.value = { count: more, answer }));
        grown.value = null;
        if (!go) return false;
        body.expect = more;
        continue;
      }
      const trouble = words(e);
      const id = `refused-${++refusals}`;
      const none = { total: 0, done: 0, tally: {}, failed: 0, errors: [], cancelled: false };
      tasks.value = [...tasks.value, { ...none, id, action, finished: true, trouble }];
      return false;
    }
  }
}
