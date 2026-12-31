import { computed, signal } from "@preact/signals";
import { api } from "../api/client";

type Settings = Readonly<Record<string, unknown>>;

/** What the server holds. It gives all of it on the live stream. */
export const saved = signal<Settings>({});

/** Whether it gave them yet. */
export const arrived = signal(false);

interface Change {
  name: string;
  value: unknown;
  /** The stream gave this value while the change was being sent. */
  streamed: boolean;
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
let sending: Change | null = null;

export function receive(all: Settings): void {
  saved.value = all;
  arrived.value = true;
  if (sending && all[sending.name] === sending.value) sending.streamed = true;
}

/**
 * Shown at once, taken back if the server refuses it. Fails only for the last
 * choice of a setting: the refusal of one already replaced changes nothing.
 */
export function save(name: string, value: unknown): Promise<void> {
  const change: Change = { name, value, streamed: false };
  pending.value = { ...pending.value, [name]: change };
  const isLast = () => pending.value[name] === change;
  const sent = queue.then(async () => {
    sending = change;
    try {
      await api("/api/ui/settings", { method: "PATCH", body: JSON.stringify({ [name]: value }) });
      // Once the stream gave this value, what it holds now is as new or newer.
      // Otherwise its last frame may be from before the change.
      if (!change.streamed) saved.value = { ...saved.value, [name]: value };
    } catch (e) {
      if (isLast()) throw e;
    } finally {
      sending = null;
      if (isLast()) {
        const { [name]: _, ...rest } = pending.value;
        pending.value = rest;
      }
    }
  });
  queue = sent.catch(() => {});
  return sent;
}
