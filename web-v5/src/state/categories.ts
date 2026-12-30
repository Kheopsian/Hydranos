import { signal } from "@preact/signals";
import { api } from "../api/client";
import type { Role, TorrentPage } from "../api/types";
import { type Category, readLabels } from "./labels";
import { ROLES } from "./roles";

/** A label torrents still have, though no category has that name. */
export interface Orphan {
  name: string;
  torrents: number;
  /** What most of them have. */
  mode: Role | "";
  save_path: string;
}
/** An engine a category can name, here or on another node. */
export interface Target {
  target: string;
  engine: string;
  node: string | null;
  role: Role;
}

export const orphans = signal<readonly Orphan[]>([]);
/** Torrents by category, those of the other nodes included. Null until they are counted. */
export const held = signal<Readonly<Record<string, number>> | null>(null);

export async function readCategories(): Promise<void> {
  await Promise.all([
    readLabels(),
    api<Orphan[]>("/api/categories/orphans").then(
      (got) => (orphans.value = got),
      () => {},
    ),
    Promise.all(ROLES.map((role) => api<TorrentPage>(`/api/${role}/page?limit=1&facets=1`))).then(
      (pages) => {
        const sum: Record<string, number> = {};
        for (const page of pages)
          for (const [name, n] of Object.entries(page.facets?.category ?? {})) sum[name] = (sum[name] ?? 0) + n;
        held.value = sum;
      },
      () => {},
    ),
  ]);
}

export const readTargets = () =>
  api<{ targets: Target[]; unreachable: { node: string }[] }>("/api/categories/targets");

/** The subfolders of the folder being typed, as full paths. */
export async function foldersUnder(typed: string): Promise<string[]> {
  const parent = typed.slice(0, typed.lastIndexOf("/")) || "/";
  const { dirs } = await api<{ dirs: string[] }>(`/api/fs/browse?path=${encodeURIComponent(parent)}`);
  return dirs.map((dir) => `${parent === "/" ? "" : parent}/${dir}`);
}

export const SPREADS = ["bytes", "count", "fill", "free_space"] as const;
export type Spread = (typeof SPREADS)[number];

/** A category as typed. */
export interface CategoryDraft {
  name: string;
  mode: Role;
  folder: string;
  /** The category it sends its torrents to after the race. */
  next: string;
  transit: boolean;
  seedOnly: boolean;
  /** In order. Empty for every engine of the role on this node. */
  targets: readonly string[];
  /** "" for the engine named like the role. */
  spread: Spread | "";
  /** In GiB. Empty for none. */
  reserve: string;
}

const GIB = 2 ** 30;
const reserveText = (bytes = 0) => (bytes ? String(Math.round((bytes / GIB) * 100) / 100) : "");

export function draftOf(from: Category | Orphan | null): CategoryDraft {
  const known: Partial<Category> = from && !("torrents" in from) ? from : {};
  return {
    name: from?.name ?? "",
    // A torrent that goes to race by mistake can be deleted by a drain.
    mode: from?.mode || "hoard",
    folder: from?.save_path ?? "",
    next: known.graduate_to ?? "",
    transit: known.transit ?? false,
    seedOnly: known.seed_only ?? false,
    targets: known.targets ?? [],
    spread: SPREADS.find((s) => s === known.spread) ?? "",
    reserve: reserveText(known.reserve_bytes),
  };
}

/** Bytes, 0 for none, or null when it is no size. */
export function reserveOf(text: string): number | null {
  const clean = text.trim().replace(",", ".");
  if (!clean) return 0;
  return /^\d+(\.\d+)?$/.test(clean) ? Math.round(Number(clean) * GIB) : null;
}

/** With engines or a reserve, a torrent goes to one of several: by bytes when nothing else is said. */
export const spreadOf = ({ spread, targets, reserve }: CategoryDraft): Spread | "" =>
  spread || (targets.length || reserveOf(reserve) ? "bytes" : "");

/**
 * What to send, or null when something is missing. All of it: what is on screen
 * is what gets saved, and a category deleted meanwhile comes back whole.
 */
export function bodyOf(was: Category | null, draft: CategoryDraft): Record<string, unknown> | null {
  const [name, folder] = [draft.name.trim(), draft.folder.trim()];
  const reserve = reserveOf(draft.reserve);
  if (!name || !folder || reserve === null) return null;
  const race = draft.mode === "race";
  return {
    name,
    mode: draft.mode,
    save_path: folder,
    graduate_to: race ? draft.next : "",
    transit: !race && draft.transit,
    seed_only: draft.seedOnly,
    targets: draft.targets,
    spread: draft.spread,
    // Shown rounded: left alone, it stays as it was.
    reserve_bytes: was && draft.reserve === reserveText(was.reserve_bytes) ? (was.reserve_bytes ?? 0) : reserve,
  };
}

const at = (name: string) => `/api/categories/${encodeURIComponent(name)}`;
/** `was`: the category to change, or null for a new one. */
export async function saveCategory(was: Category | null, body: Record<string, unknown>): Promise<void> {
  await api(was ? at(was.name) : "/api/categories", {
    method: was ? "PUT" : "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  void readCategories();
}
export async function deleteCategory(name: string): Promise<void> {
  await api(at(name), { method: "DELETE" });
  void readCategories();
}
