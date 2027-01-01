import { api, send } from "../api/client";

/** A file the torrent does not find on disk. */
export interface Missing {
  index: number;
  /** Null for a torrent of a single file. */
  folder: string | null;
  path: string;
  size: number;
  /** Files of its exact size below the torrent's folder, the likeliest first. */
  found: readonly string[];
  /** Files of its name and another size, the nearest size first: copies changed since. */
  changed: readonly { path: string; size: number }[];
}
export interface Matches {
  save_path: string;
  /** It is stopped, and not being checked. */
  can_rename: boolean;
  /** It never downloads, nor writes its files. */
  seed_only: boolean;
  files: readonly Missing[];
  /** Too large to be searched whole. */
  truncated?: boolean;
}

const at = (hash: string, engine: string, what: string) => `/api/torrents/${hash}/files/${what}?engine=${encodeURIComponent(engine)}`;
export const readMatches = (hash: string, engine: string) => api<Matches>(at(hash, engine, "matches"));

const nameIn = (path: string) => path.slice(path.lastIndexOf("/") + 1).toLowerCase();

/** What can be chosen without asking: the only file of that size, or the only one that also has its name. Never one of another size. */
export function guess(files: readonly Missing[]): ReadonlyMap<number, string> {
  const chosen = new Map<number, string>();
  for (const { index, path, found } of files) {
    const named = found.filter((f) => nameIn(f) === nameIn(path));
    const [only, other] = named.length ? named : found;
    if (only !== undefined && other === undefined) chosen.set(index, only);
  }
  // One file on disk wanted by several says nothing of which it is.
  const wanted = [...chosen.values()];
  return new Map([...chosen].filter(([, path]) => wanted.indexOf(path) === wanted.lastIndexOf(path)));
}

/** A path the daemon takes: below the torrent's folder, and in a folder of its own when there are several files. */
export function isBelow(path: string, file: Missing): boolean {
  const parts = path.split("/");
  return parts.length > (file.folder === null ? 0 : 1) && parts.every((p) => p.trim() && p !== "." && p !== ".." && !p.includes("\\"));
}

/** What the daemon is asked for, which takes the first folder apart. */
export function asRename(file: Missing, path: string) {
  if (file.folder === null) return { from: file.path, to: path };
  const cut = path.indexOf("/");
  return { from: file.path, from_folder: file.folder, folder: path.slice(0, cut), to: path.slice(cut + 1) };
}

/** Of the size the torrent does not expect: a start would write over it. */
export const isChanged = (file: Missing, path: string | undefined) => file.changed.some((one) => one.path === path);

/** Whether the torrent is to be seed only, when nobody said: it already is, or a changed file is chosen. */
export const seedOnlyByDefault = (now: Matches, chosen: ReadonlyMap<number, string>) =>
  now.seed_only || now.files.some((file) => isChanged(file, chosen.get(file.index)));

export const setSeedOnly = (hash: string, engine: string, on: boolean) =>
  send("POST", `/api/torrents/${hash}/seed-only?engine=${encodeURIComponent(engine)}`, { seed_only: on });

/** Points the torrent at the files chosen, one after the other. The first one refused ends it. */
export async function pointAt(hash: string, engine: string, files: readonly Missing[], chosen: ReadonlyMap<number, string>): Promise<{ done: number; refused?: { file: Missing; reason: string } }> {
  let done = 0;
  for (const file of files) {
    const path = chosen.get(file.index);
    if (path === undefined) continue;
    try {
      await send("POST", at(hash, engine, "rename"), asRename(file, path));
      done++;
    } catch (e) {
      return { done, refused: { file, reason: e instanceof Error ? e.message : String(e) } };
    }
  }
  return { done };
}
