import { signal } from "@preact/signals";
import { api } from "../api/client";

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

const EVERY_MS = 3000;

/** The last answer asked for is the one shown. */
let asked = 0;
async function read(): Promise<void> {
  const mine = ++asked;
  try {
    const got = await api<{ magnets: Magnet[] }>("/api/magnets");
    if (mine === asked) magnets.value = got.magnets;
  } catch {
    // The next one may do.
  }
}

/** The daemon does not tell when they change. Returns the way to stop. */
export function watchMagnets(): () => void {
  magnetTrouble.value = null;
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

async function change(hash: string, how: "DELETE" | "POST"): Promise<void> {
  magnetTrouble.value = null;
  try {
    await api(`/api/magnets/${hash}${how === "POST" ? "/retry" : ""}`, { method: how });
  } catch (e) {
    magnetTrouble.value = e instanceof Error ? e.message : String(e);
  }
  await read();
}
export const retryMagnet = ({ info_hash }: Magnet) => change(info_hash, "POST");
/** Gives up on it. Nothing of it is on the disk yet. */
export const forgetMagnet = ({ info_hash }: Magnet) => change(info_hash, "DELETE");

/** Minutes until it is tried again, or null while it is being tried. */
export function waitOf(magnet: Magnet, now = Date.now()): number | null {
  const left = magnet.next_try - now / 1000;
  return magnet.state === "resolving" && left > 0 ? Math.ceil(left / 60) : null;
}
