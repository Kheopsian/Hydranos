import { computed, signal } from "@preact/signals";
import { api } from "../api/client";

type Settings = Readonly<Record<string, unknown>>;

/** What the server holds. It gives all of it on the live stream. */
export const saved = signal<Settings>({});

interface Change {
  name: string;
  value: unknown;
}
/** The last change of each setting on its way there, already shown. */
const pending = signal<Readonly<Record<string, Change>>>({});

/** The interface settings, the same on every device. Values may be unknown to this version. */
export const settings = computed<Settings>(() => {
  const shown = { ...saved.value };
  for (const { name, value } of Object.values(pending.value)) shown[name] = value;
  return shown;
});

// One at a time, so that the server ends on the last choice made here.
let queue: Promise<unknown> = Promise.resolve();

export function receive(all: Settings): void {
  saved.value = all;
}

/**
 * Shown at once, taken back if the server refuses it. Fails only for the last
 * choice of a setting: the refusal of one already replaced changes nothing.
 */
export function save(name: string, value: unknown): Promise<void> {
  const change: Change = { name, value };
  pending.value = { ...pending.value, [name]: change };
  const isLast = () => pending.value[name] === change;
  const sent = queue.then(async () => {
    try {
      await api("/api/ui/settings", { method: "PATCH", body: JSON.stringify({ [name]: value }) });
      // Only this one: the answer may be older than what the stream gave.
      saved.value = { ...saved.value, [name]: value };
    } catch (e) {
      if (isLast()) throw e;
    } finally {
      if (isLast()) {
        const { [name]: _, ...rest } = pending.value;
        pending.value = rest;
      }
    }
  });
  queue = sent.catch(() => {});
  return sent;
}
