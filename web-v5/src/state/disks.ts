import { signal } from "@preact/signals";
import { api } from "../api/client";

/** A disk of /api/storage/volumes, with all that is on it, also from others than Hydranos. */
export interface Disk {
  /** The folders of Hydranos on it. */
  paths: readonly string[];
  /** Which of them each engine's categories use. A daemon older than this field does not send it. */
  folders?: Partial<Record<"race" | "hoard", readonly string[]>>;
  available: boolean;
  /** Which engines have a category there. None: a download folder with no category yet. */
  roles: readonly ("race" | "hoard")[];
  used?: number;
  total?: number;
  free?: number;
}

/** The shortest of its folders, since the others are most often in it: one of the hoard, on a disk that race shares. */
export const diskName = ({ paths, folders }: Pick<Disk, "paths" | "folders">) =>
  [...(folders?.hoard ?? paths)].sort((a, b) => a.length - b.length || a.localeCompare(b))[0] ?? "";
/** Those that are not of the race engines alone. What is missing comes first, then the fullest. */
export const hoardDisks = (all: readonly Disk[]) =>
  all
    .filter((d) => d.roles.some((r) => r !== "race") || !d.roles.length)
    .sort((a, b) => Number(a.available) - Number(b.available) || (a.free ?? 0) - (b.free ?? 0) || diskName(a).localeCompare(diskName(b)));

/** Null until read. */
export const disks = signal<readonly Disk[] | null>(null);
export const disksFailed = signal(false);
export async function readDisks(): Promise<void> {
  try {
    disks.value = hoardDisks((await api<{ volumes: Disk[] | null }>("/api/storage/volumes")).volumes ?? []);
    disksFailed.value = false;
  } catch {
    disksFailed.value = true;
  }
}
