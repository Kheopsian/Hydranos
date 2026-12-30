import { computed, signal } from "@preact/signals";
import { api } from "../api/client";

type Settings = Readonly<Record<string, unknown>>;

/** What the server holds. It gives all of it on the live stream. */
export const saved = signal<Settings>({});
/** Changes on their way there, already shown. */
const pending = signal<Settings>({});

/** The interface settings, the same on every device. Values may be unknown to this version. */
export const settings = computed<Settings>(() => ({ ...saved.value, ...pending.value }));

export function receive(all: Settings): void {
  saved.value = all;
}

// One at a time, so that the server ends on the last choice made here.
let queue: Promise<unknown> = Promise.resolve();

/** Shown at once, taken back if the server refuses it. */
export function save(name: string, value: unknown): Promise<void> {
  pending.value = { ...pending.value, [name]: value };
  const sent = queue.then(async () => {
    try {
      await api("/api/ui/settings", { method: "PATCH", body: JSON.stringify({ [name]: value }) });
      // Only this one: the answer may be older than what the stream gave.
      saved.value = { ...saved.value, [name]: value };
    } finally {
      // A later choice may be waiting under the same name.
      if (pending.value[name] === value) {
        const { [name]: _, ...rest } = pending.value;
        pending.value = rest;
      }
    }
  });
  queue = sent.catch(() => {});
  return sent;
}
