import { signal } from "@preact/signals";
import { api, send } from "../api/client";

export type Client = "qbit" | "transmission";
/** Where the library is read. */
export interface Source {
  client: Client;
  url: string;
  username: string;
  password: string;
  /** Takes a certificate nobody vouches for. */
  insecure: boolean;
  /** The settings folder of Transmission. */
  dir: string;
  categories_from_dirs: boolean;
  import_labels: boolean;
}
export const EMPTY: Source = { client: "qbit", url: "", username: "", password: "", insecure: false, dir: "", categories_from_dirs: true, import_labels: true };

/** What an import would do. The data of a few torrents is looked for, not of all. */
export interface Preview {
  total: number;
  completed: number;
  incomplete: number;
  stopped: number;
  carried_uploaded_bytes: number;
  categories: readonly { name: string }[];
  path_prefixes: readonly string[];
  data_checked: number;
  data_found: number;
  /** There, but laid out in a way that is not taken over. */
  data_elsewhere: number;
  /** Not finished by qBittorrent. */
  data_incomplete: number;
  problems: readonly string[];
  without_resume: number;
  /** They share their path with another of other content. */
  likely_isolated: number;
  limits_carried: number;
  order_carried: number;
  not_carried: readonly { what: string; count: number }[];
}
/** The last import since Hydranos started: /api/import/qbit/status, whatever the client. */
export interface Import {
  running: boolean;
  job_id: string;
  phase: "connect" | "categories" | "torrents" | "done" | "paused" | "error";
  total: number;
  done: number;
  seeded: number;
  downloading: number;
  isolated: number;
  isolations: readonly { name: string; save_path: string }[];
  skipped: number;
  failed: number;
  not_attempted: number;
  stalled_at: string;
  last_ok: string;
  stopped: number;
  failures: readonly { name: string; hash: string; error: string }[];
  retryable: boolean;
  retry_paths: readonly { from: string; to: string }[];
  error: string;
}

/** Folder of the old client to the same one here. */
export type Paths = Readonly<Record<string, string>>;
/** Only those that differ, as the daemon takes them. */
export const mapOf = (paths: Paths): Paths =>
  Object.fromEntries(Object.entries(paths).flatMap(([from, to]) => (to.trim() && to.trim() !== from ? [[from, to.trim()]] : [])));

const bodyOf = ({ client, ...s }: Source) =>
  client === "qbit"
    ? { url: s.url.trim(), username: s.username, password: s.password, insecure: s.insecure }
    : { dir: s.dir.trim(), categories_from_dirs: s.categories_from_dirs, import_labels: s.import_labels };
export const preview = (source: Source, paths: Paths) => send<Preview>("POST", `/api/import/${source.client}/preview`, { ...bodyOf(source), path_map: mapOf(paths) });

/** The folders Hydranos cannot see, among those its torrents would go to. */
export async function unseen(paths: Paths): Promise<ReadonlySet<string>> {
  const asked = Object.entries(paths);
  if (!asked.length) return new Set();
  const { results } = await send<{ results: { is_dir: boolean }[] }>("POST", "/api/import/check-paths", { paths: asked.map(([from, to]) => to.trim() || from) });
  return new Set(asked.flatMap(([from], i) => (results[i]?.is_dir ? [] : [from])));
}

/** Puts a zip of the settings folder where Hydranos can read it. Answers that place. */
export async function upload(zip: File): Promise<string> {
  const body = new FormData();
  body.append("file", zip);
  return (await api<{ dir: string }>("/api/import/transmission/upload", { method: "POST", body })).dir;
}

/** Undefined until read, null when there was none. */
export const last = signal<Import | null | undefined>(undefined);
export async function readImport(): Promise<void> {
  const now = await api<Import | { running: false; job_id?: undefined }>("/api/import/qbit/status");
  last.value = now.job_id === undefined ? null : now;
}
export async function start(source: Source, paths: Paths, stopped: boolean): Promise<void> {
  await send("POST", `/api/import/${source.client}/start`, { ...bodyOf(source), path_map: mapOf(paths), start_stopped: stopped });
  await readImport().catch(() => {});
}
/** The torrents that failed or were not tried. The daemon still has what it needs to sign in. */
export async function retry(paths: Paths): Promise<void> {
  // With none, it keeps the folders of the import that failed.
  await send("POST", "/api/import/retry", Object.keys(paths).length ? { path_map: mapOf(paths) } : {});
  await readImport().catch(() => {});
}
