/** What a .torrent file holds, read here: nothing is sent before the user says so. */
export interface Metainfo {
  name: string;
  size: number;
  files: readonly { path: string; size: number }[];
  /** The hosts only: an address can hold a passkey. */
  trackers: readonly string[];
  private: boolean;
}

type Value = number | Uint8Array | Value[] | Map<string, Value>;

/** The daemon refuses more. */
const MOST_VALUES = 4_000_000;

/** Throws when it is not well formed. */
function decode(data: Uint8Array): Value {
  const text = new TextDecoder();
  let at = 0;
  let values = 0;
  const number = (end: string) => {
    const stop = data.indexOf(end.charCodeAt(0), at);
    const digits = stop < 0 ? "" : text.decode(data.subarray(at, stop));
    if (!/^-?\d{1,20}$/.test(digits)) throw new Error("number");
    at = stop + 1;
    return Number(digits);
  };
  const ends = () => {
    if (at >= data.length) throw new Error("cut short");
    if (data[at] !== 0x65) return false;
    at++;
    return true;
  };
  const bytes = () => {
    const from = number(":") + at;
    if (from < at || from > data.length) throw new Error("cut short");
    const got = data.subarray(at, from);
    at = from;
    return got;
  };
  const value = (depth: number): Value => {
    if (depth > 100 || ++values > MOST_VALUES) throw new Error("too much");
    switch (data[at]) {
      case 0x69: // i
        at++;
        return number("e");
      case 0x6c: {
        // l
        at++;
        const list: Value[] = [];
        while (!ends()) list.push(value(depth + 1));
        return list;
      }
      case 0x64: {
        // d
        at++;
        const map = new Map<string, Value>();
        while (!ends()) map.set(text.decode(bytes()), value(depth + 1));
        return map;
      }
      default:
        return bytes();
    }
  };
  return value(0);
}

const asText = (v: Value | undefined) => (v instanceof Uint8Array ? new TextDecoder().decode(v) : "");
const asNumber = (v: Value | undefined) => (typeof v === "number" ? v : 0);
const asList = (v: Value | undefined) => (Array.isArray(v) ? v : []);
const hostIn = (url: string) => /^\w+:\/\/([^/?#]*)/.exec(url)?.[1]?.replace(/^.*@/, "");

/** The files a version 2 torrent names, folder by folder. */
function inTree(tree: Value | undefined, folder: string): { path: string; size: number }[] {
  if (!(tree instanceof Map)) return [];
  return [...tree].flatMap(([name, below]) => {
    const file = below instanceof Map ? below.get("") : undefined;
    return file instanceof Map ? [{ path: folder + name, size: asNumber(file.get("length")) }] : inTree(below, `${folder}${name}/`);
  });
}
/** Filler between the files, never written to disk. The daemon numbers the others without it. */
const isPadding = (f: Map<string, Value>) =>
  asText(f.get("attr")).includes("p") || asText(asList(f.get("path.utf-8") ?? f.get("path"))[0]).startsWith(".pad");

/** Null when it is not a .torrent file. */
export function metainfo(data: Uint8Array): Metainfo | null {
  try {
    const all = decode(data);
    const info = all instanceof Map ? all.get("info") : undefined;
    if (!(all instanceof Map) || !(info instanceof Map)) return null;
    const name = asText(info.get("name.utf-8")) || asText(info.get("name"));
    if (!name) return null;
    const files = info.has("files")
      ? asList(info.get("files")).flatMap((f) =>
          f instanceof Map && !isPadding(f)
            ? [{ path: asList(f.get("path.utf-8") ?? f.get("path")).map(asText).join("/"), size: asNumber(f.get("length")) }]
            : [],
        )
      : info.has("length")
        ? [{ path: name, size: asNumber(info.get("length")) }]
        : inTree(info.get("file tree"), "");
    if (!files.length) return null;
    const urls = [all.get("announce"), ...asList(all.get("announce-list")).flatMap(asList)].map(asText);
    return {
      name,
      files,
      size: files.reduce((sum, f) => sum + f.size, 0),
      trackers: [...new Set(urls.map(hostIn).filter((host) => host !== undefined))],
      private: asNumber(info.get("private")) === 1,
    };
  } catch {
    return null;
  }
}
