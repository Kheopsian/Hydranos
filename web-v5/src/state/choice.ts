/** Which files of a torrent are downloaded, as it is added and after. */

export interface Item {
  /** What the daemon calls it. */
  index: number;
  path: string;
  size: number;
}
export interface Folder<T extends Item> {
  /** From the top, "" for the torrent itself. */
  path: string;
  name: string;
  folders: Folder<T>[];
  files: T[];
}

/** The files by folder, in the order they come. */
export function foldersOf<T extends Item>(files: readonly T[]): Folder<T> {
  const top: Folder<T> = { path: "", name: "", folders: [], files: [] };
  const known = new Map([["", top]]);
  const at = (path: string): Folder<T> => {
    const held = known.get(path);
    if (held) return held;
    const cut = path.lastIndexOf("/");
    const folder: Folder<T> = { path, name: path.slice(cut + 1), folders: [], files: [] };
    known.set(path, folder);
    at(path.slice(0, Math.max(cut, 0))).folders.push(folder);
    return folder;
  };
  for (const file of files) at(file.path.slice(0, Math.max(file.path.lastIndexOf("/"), 0))).files.push(file);
  return top;
}
export const allIn = <T extends Item>(folder: Folder<T>): T[] => [...folder.folders.flatMap(allIn), ...folder.files];
export const sizeOf = (files: readonly { size: number }[]) => files.reduce((sum, f) => sum + f.size, 0);

const WILD: Record<string, string> = { "*": ".*", "?": "." };
const wild = (rule: string) =>
  new RegExp(`^${rule.toLowerCase().replace(/[\\^$.*+?()[\]{}|/]/g, (c) => WILD[c] ?? `\\${c}`)}$`, "su");

/** As the daemon reads the rules: a name fits a file or a folder it is in, and one with a "/" the whole path. */
export function leftOut(rules: readonly string[], files: readonly Item[]): ReadonlySet<number> {
  const tests = rules.map((rule) => ({ whole: rule.includes("/"), fits: wild(rule) }));
  const out = files.filter(({ path }) => {
    const low = path.toLowerCase();
    return tests.some(({ whole, fits }) => (whole ? fits.test(low) : low.split("/").some((part) => fits.test(part))));
  });
  // They are not followed when they would leave nothing.
  return new Set(out.length < files.length ? out.map((f) => f.index) : []);
}

/** One rule on each line. */
export const rulesIn = (text: string): string[] => [...new Set(text.split("\n").map((rule) => rule.trim()).filter(Boolean))];

/** What is typed above the files: every word is somewhere in the path, or the rule it makes fits. */
export function found<T extends Item>(text: string, files: readonly T[]): readonly T[] {
  const typed = text.trim().toLowerCase();
  if (!typed) return files;
  if (/[*?]/.test(typed)) {
    const fits = wild(typed);
    return files.filter(({ path }) => (typed.includes("/") ? [path] : path.split("/")).some((part) => fits.test(part.toLowerCase())));
  }
  const words = typed.split(/\s+/);
  return files.filter(({ path }) => words.every((word) => path.toLowerCase().includes(word)));
}
