import { signal } from "@preact/signals";
import { api } from "../api/client";
import type { Role, TorrentPage } from "../api/types";
import { type Category, readLabels } from "./labels";
import { rulesIn } from "./choice";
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
        // Bare: a category can be called "constructor".
        const sum: Record<string, number> = Object.create(null);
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
  /** Files it leaves out, one on each line. */
  skips: string;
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
    skips: known.skip_files?.join("\n") ?? "",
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

/** The whole category as it is on screen, or null when something is missing. */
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
    skip_files: rulesIn(draft.skips),
    targets: draft.targets,
    spread: draft.spread,
    // Shown rounded: left alone, it stays as it was.
    reserve_bytes: was && draft.reserve === reserveText(was.reserve_bytes) ? (was.reserve_bytes ?? 0) : reserve,
  };
}

const at = (name: string) => `/api/categories/${encodeURIComponent(name)}`;
/** Only what was changed: the rest can have been changed elsewhere since. */
export function changesOf(was: Category, body: Record<string, unknown>): Record<string, unknown> {
  const before = bodyOf(was, draftOf(was));
  if (!before) return body;
  return Object.fromEntries(
    Object.entries(body).filter(([key, value]) => JSON.stringify(value) !== JSON.stringify(before[key])),
  );
}

/** The category to change was renamed or deleted elsewhere. */
export class Gone extends Error {}

/** `was`: the category to change, or null for a new one. */
export async function saveCategory(was: Category | null, body: Record<string, unknown>): Promise<void> {
  // The daemon takes a change to one that is gone for a new one.
  if (was && !(await api<Category[]>("/api/categories")).some((c) => c.name === was.name)) throw new Gone();
  await api(was ? at(was.name) : "/api/categories", {
    method: was ? "PUT" : "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(was ? changesOf(was, body) : body),
  });
  void readCategories();
  // Its line has to be there to go back to it.
  await readLabels();
}
export async function deleteCategory(name: string): Promise<void> {
  await api(at(name), { method: "DELETE" });
  void readCategories();
}
