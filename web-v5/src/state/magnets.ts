import { signal } from "@preact/signals";
import { api, ApiError } from "../api/client";

/** A magnet whose torrent is not there yet: its details come from peers. */
export interface Magnet {
  info_hash: string;
  /** Its hash when it has none. */
  name: string;
  engine: string;
  category: string;
  /** In seconds, like all the daemon's times. */
  next_try: number;
  state: "resolving" | "failed";
  /** Why the last try failed. */
  error: string;
}

export const magnets = signal<readonly Magnet[]>([]);
export const magnetTrouble = signal<string | null>(null);
/** The last reading failed: the rows may be old. */
export const magnetsUnread = signal(false);

const EVERY_MS = 3000;
/** An answer that never comes would stop the readings. */
const PATIENCE_MS = 10_000;

/** The last answer asked for is the one shown. */
let asked = 0;
async function read(): Promise<void> {
  const mine = ++asked;
  try {
    const got = await api<{ magnets: Magnet[] }>("/api/magnets", { signal: AbortSignal.timeout(PATIENCE_MS) });
    if (mine !== asked) return;
    magnets.value = got.magnets;
    magnetsUnread.value = false;
  } catch {
    if (mine === asked) magnetsUnread.value = true;
  }
}

/** The daemon does not tell when they change. Returns the way to stop. */
export function watchMagnets(): () => void {
  magnetTrouble.value = null;
  magnetsUnread.value = false;
  // Those of the last time may be torrents by now.
  magnets.value = [];
  let next: ReturnType<typeof setTimeout>;
  let stopped = false;
  const again = async () => {
    await read();
    if (!stopped) next = setTimeout(again, EVERY_MS);
  };
  void again();
  return () => {
    stopped = true;
    clearTimeout(next);
  };
}

/** Those a change is on its way for: a second press says nothing new. */
const busy = new Set<string>();

async function change(hash: string, how: "DELETE" | "POST"): Promise<void> {
  if (busy.has(hash)) return;
  busy.add(hash);
  magnetTrouble.value = null;
  try {
    await api(`/api/magnets/${hash}${how === "POST" ? "/retry" : ""}`, { method: how });
  } catch (e) {
    // Already gone, or a torrent since: the list will say.
    const gone = how === "DELETE" && e instanceof ApiError && e.status === 404;
    if (!gone) magnetTrouble.value = e instanceof Error ? e.message : String(e);
  }
  await read();
  busy.delete(hash);
}
export const retryMagnet = ({ info_hash }: Magnet) => change(info_hash, "POST");
/** Gives up on it. Nothing of it is on the disk yet. */
export const forgetMagnet = ({ info_hash }: Magnet) => change(info_hash, "DELETE");

/** Minutes until it is tried again, or null while it is being tried. */
export function waitOf(magnet: Magnet, now = Date.now()): number | null {
  const left = magnet.next_try - now / 1000;
  return magnet.state === "resolving" && left > 0 ? Math.ceil(left / 60) : null;
}
