import { signal } from "@preact/signals";
import { api, send } from "../api/client";

/** A folder whose .torrent and .magnet files are added. */
export interface WatchFolder {
  path: string;
  category: string;
  /** Instead of that of the category. "" lets the category decide. */
  engine: string;
  /** Added stopped. */
  paused: boolean;
  enabled: boolean;
}
/** Since the daemon started. */
export interface WatchStatus {
  /** 0 until the first look. */
  last_scan: number;
  added: number;
  refused: number;
  /** At the last look. Always 0 with files in it, the folder is not the one they land in. */
  files_seen: number;
  error: string;
  last_refusal: string;
}
/** /api/watch */
export interface Watched {
  folders: readonly { folder: WatchFolder; status: WatchStatus }[];
  scan_every_secs: number;
}

/** Null until read. */
export const watched = signal<Watched | null>(null);

export async function readWatched(): Promise<void> {
  watched.value = await api<Watched>("/api/watch");
}

/** The daemon takes the whole list: it is read again first, so what another tab changed stays. */
async function change(to: (now: WatchFolder[]) => WatchFolder[]): Promise<void> {
  const { folders } = await api<Watched>("/api/watch");
  watched.value = await send<Watched>("PUT", "/api/watch", to(folders.map((f) => f.folder)));
}

/** Two of the same would race for each file. */
export class AlreadyWatched extends Error {}
/** The one watched at `was` becomes this one, or it is a new one. */
export const saveFolder = (was: string | null, folder: WatchFolder) =>
  change((now) => {
    if (folder.path !== was && now.some((f) => f.path === folder.path)) throw new AlreadyWatched();
    return now.some((f) => f.path === was) ? now.map((f) => (f.path === was ? folder : f)) : [...now, folder];
  });
export const dropFolder = (path: string) => change((now) => now.filter((f) => f.path !== path));

/** Without the slash at its end, which would make it another folder. */
export const pathOf = (typed: string) => typed.trim().replace(/(?<=[^/\\:])[/\\]+$/, "");
