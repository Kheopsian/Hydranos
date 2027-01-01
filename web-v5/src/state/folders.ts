import { api } from "../api/client";

/** A folder of the server, and those in it. */
export interface Listing {
  path: string;
  dirs: string[];
  /** It holds more than these. */
  truncated?: boolean;
}

/** Without a path, where the downloads go. */
export const listFolder = (path = "") => api<Listing>(`/api/fs/browse${path ? `?path=${encodeURIComponent(path)}` : ""}`);

/** Windows writes its paths with the other bar, and takes both. */
const barOf = (path: string) => (path.includes("\\") && !path.includes("/") ? "\\" : "/");

export const inside = (path: string, name: string) => (/[\\/]$/.test(path) ? path + name : `${path}${barOf(path)}${name}`);

/** Null at the top of a disk. */
export function above(path: string): string | null {
  const bare = path.replace(/[\\/]+$/, "");
  const at = Math.max(bare.lastIndexOf("/"), bare.lastIndexOf("\\"));
  if (at < 0) return null;
  const parent = bare.slice(0, at);
  // "/" and "C:\" keep their bar.
  return parent === "" || /^[a-z]:$/i.test(parent) ? bare.slice(0, at + 1) : parent;
}

/** What was typed when it is a folder, else the closest one above that is, else where the downloads go. */
export async function startFrom(typed: string): Promise<Listing> {
  for (let path: string | null = typed.trim(), tries = 0; path && tries < 4; path = above(path), tries++) {
    try {
      return await listFolder(path);
    } catch {
      // Not there yet, or out of the folders allowed.
    }
  }
  return listFolder();
}
