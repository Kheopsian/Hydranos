import { signal } from "@preact/signals";
import { api, ApiError } from "../api/client";
import type { Engine } from "../api/types";
import { status } from "../api/stream";
import { t } from "../i18n";
import { leftOut } from "./choice";
import type { Category } from "./labels";
import { type Metainfo, metainfo } from "./metainfo";
import { meet } from "./private";
import { watch } from "./tasks";

export interface AddedFile {
  id: number;
  file: File;
  /** Undefined until it is read. */
  meta?: Metainfo;
  /** Why it cannot be added. */
  wrong?: "unreadable" | "large";
  /** The files left out by hand, by their place in the torrent. Absent: as the category says. */
  out?: ReadonlySet<number>;
}
/** Where the torrents go and how they start. "" is what the category says. */
export interface Choice {
  category: string;
  engine: string;
  folder: string;
  /** Null until the daemon's own setting is known: it is not overruled by a guess. */
  subfolder: boolean | null;
  skip: boolean;
  stopped: boolean;
}

/** The daemon says it; this is what it has been since it does. */
const LIMIT = 64 * 1024 * 1024;
const limit = () => status.value?.upload_limit_bytes ?? LIMIT;
/** What the form around the files takes. */
const ENVELOPE = 512;

/** The files of the open window, null when it is closed. */
export const adding = signal<readonly AddedFile[] | null>(null);

/** The one whose content is unfolded. */
export const unfolded = signal<number | null>(null);

let last = 0;
/** Open the window, or put more files in it. */
export async function addFiles(files: Iterable<File> = []): Promise<void> {
  const has = adding.value ?? [];
  const same = (a: File, b: File) => a.name === b.name && a.size === b.size && a.lastModified === b.lastModified;
  const fresh = [...files]
    .filter((file) => !has.some((f) => same(f.file, file)))
    .map((file): AddedFile => ({ id: ++last, file }));
  adding.value = [...has, ...fresh];
  for (const { id, file } of fresh) {
    // Too large for the daemon, and maybe a film dropped by mistake.
    const large = file.size + ENVELOPE > limit();
    const meta = large ? null : await file.arrayBuffer().then((b) => metainfo(new Uint8Array(b)), () => null);
    if (!adding.value) return;
    const read = meta ? { meta } : { wrong: large ? ("large" as const) : ("unreadable" as const) };
    adding.value = adding.value.map((f) => (f.id === id ? { ...f, ...read } : f));
  }
}
export const dropFile = (id: number) => {
  adding.value = adding.value?.filter((f) => f.id !== id) ?? null;
};

/** What a link is to the daemon. Null when it is none. */
export function sourceOf(link: string): Record<string, string> | null {
  if (/^magnet:\?\S+$/i.test(link)) return { magnet_uri: link };
  // Two addresses pasted as one would send the second to the host of the first.
  if (/^https?:\/\/\S+$/i.test(link) && !/[^=/?&]https?:\/\//i.test(link)) return { torrent_url: link };
  if (/^(\/|[a-z]:[\\/])./i.test(link)) return { torrent_path: link };
  return null;
}
/** A field of one line joins the lines pasted in it. */
export const linksIn = (text: string) =>
  text
    .split(/(?=magnet:\?)|\s+(?=https?:\/\/)/i)
    .map((link) => link.trim())
    .filter(Boolean);

export interface Place {
  /** The engine, or those one of which is chosen for each torrent. */
  engines: readonly string[];
  /** Null when each engine has its own. */
  folder: string | null;
  /** The category it can move to after the race. */
  then?: string;
}
/** Where the daemon will put them, or null when nothing says it. */
export function placeOf(choice: Choice, categories: readonly Category[], engines: readonly Engine[]): Place | null {
  const { engine } = choice;
  const typed = choice.folder.trim();
  const category = categories.find((c) => c.name === choice.category);
  if (!category) {
    const folder = typed || engines.find((e) => e.id === engine)?.default_save_path;
    return folder ? { engines: [engine || "race"], folder } : null;
  }
  const folder = typed || category.save_path;
  const next = categories.find((c) => c.name === category.graduate_to);
  const leaves = next?.save_path && next.mode === "hoard" ? next.name : undefined;
  if (engine) {
    const races = engines.some((e) => e.id === engine && e.role === "race");
    return folder ? { engines: [engine], folder, then: races ? leaves : undefined } : null;
  }
  const then = category.mode === "race" ? leaves : undefined;
  const spread = !!category.targets?.length || !!category.spread || !!category.reserve_bytes;
  if (!spread) return folder ? { engines: [category.mode], folder, then } : null;
  const among = category.targets?.length
    ? category.targets
    : engines.filter((e) => e.role === category.mode && e.network !== "i2p").map((e) => e.id);
  // A node has a folder of its own for the category.
  const away = !typed && among.some(isAway);
  if (!away && !folder) return null;
  return { engines: among, folder: away ? null : folder, then };
}

/** Only a hoard engine of this node can leave files out: a race is for the whole torrent. */
export const canChoose = (place: Place | null, engines: readonly Engine[]) =>
  !!place && place.engines.every((e) => !isAway(e) && (engines.find(({ id }) => id === e)?.role ?? e) === "hoard");

const NONE: ReadonlySet<number> = new Set();
export const itemsOf = (meta: Metainfo) => meta.files.map((f, index) => ({ ...f, index }));
/** The files of a torrent that will not be downloaded. */
export const outOf = ({ meta, out }: AddedFile, rules: readonly string[]): ReadonlySet<number> =>
  out ?? (meta && rules.length ? leftOut(rules, itemsOf(meta)) : NONE);
export const leaveOut = (id: number, out: ReadonlySet<number>) => {
  adding.value = adding.value?.map((f) => (f.id === id ? { ...f, out } : f)) ?? null;
};

/** An engine of another node. */
export const isAway = (target: string) => target.includes(":");

export interface Volume {
  paths: string[];
  available: boolean;
  free?: number;
  used?: number;
  total?: number;
}
/** The space left where a folder is, or null when nobody knows. */
export function freeAt(folder: string, volumes: readonly Volume[]): number | null {
  let best = { length: -1, free: null as number | null };
  for (const { paths, available, free } of volumes)
    for (const path of paths) {
      const root = path.replace(/[\\/]+$/, "");
      const inside = folder === root || folder.startsWith(`${root}/`) || folder.startsWith(`${root}\\`);
      if (inside && root.length > best.length) best = { length: root.length, free: available ? (free ?? null) : null };
    }
  return best.free;
}

/** What goes with every torrent. A category places on its own; without one, the engine's folder is said. */
function options(choice: Choice, engines: readonly Engine[]): Fields {
  const folder =
    choice.folder.trim() || (choice.category ? "" : (engines.find((e) => e.id === choice.engine)?.default_save_path ?? ""));
  return {
    ...(choice.category && { category: choice.category }),
    ...(choice.engine && { engine: choice.engine }),
    ...(folder && { save_path: folder }),
    ...(choice.subfolder !== null && { create_subfolder: choice.subfolder }),
    ...(choice.skip && { skip_recheck: true }),
    ...(choice.stopped && { stopped: true }),
  };
}

/** So the progress moves, and one lost answer leaves few in doubt. */
const GROUP = 50;
/** Files that go in one request, under what the daemon takes. */
export function groupsOf<T extends { file: { size: number } }>(files: readonly T[], most: number): T[][] {
  const groups: T[][] = [];
  let size = 0;
  for (const file of files) {
    const own = file.file.size + ENVELOPE;
    const group = groups.at(-1);
    if (group && group.length < GROUP && size + own <= most - ENVELOPE * 4) {
      group.push(file);
      size += own;
    } else {
      groups.push([file]);
      size = own;
    }
  }
  return groups;
}

const ENDS = { added: "ok", present: "present" };
/** A node may have taken it before it went silent. */
const unanswered = (error = "") => error.includes("did not answer");

interface Outcome {
  status: "added" | "present" | "refused";
  error?: string;
}

/** What became of them, shown where the tasks are. */
function report(total: number) {
  const change = watch("add", total);
  const tally: Record<string, number> = {};
  const errors: string[] = [];
  let done = 0;
  const say = (end: string, n = 1, error?: string) => {
    tally[end] = (tally[end] ?? 0) + n;
    if (error) errors.push(error);
    done += n;
  };
  const tell = () => change({ done, tally: { ...tally }, failed: tally.failed ?? 0, errors: [...errors] });
  return {
    say,
    tell,
    /** Refused, or lost on the way: then nobody knows. */
    lost(names: readonly string[], e: unknown) {
      const refused = e instanceof ApiError && (e.status < 500 || (!!e.reason && !unanswered(e.reason)));
      const why = e instanceof Error ? e.message : String(e);
      say(refused ? "failed" : "unsure", names.length, names.length === 1 ? `${names[0]}: ${why}` : why);
    },
    /** What was not sent did not make it. */
    finish() {
      if (done < total) say("failed", total - done);
      tell();
      change({ finished: true });
    },
  };
}
type Report = ReturnType<typeof report>;
type Fields = Record<string, string | boolean>;

const prioritiesOf = ({ meta, out }: AddedFile) => meta?.files.map((_, i) => (out?.has(i) ? 0 : 1)).join(",") ?? "";

const isThere = ({ file }: AddedFile) =>
  file
    .slice(0, 1)
    .arrayBuffer()
    .then(
      () => true,
      () => false,
    );

async function sendFiles(files: readonly AddedFile[], fields: Fields, { say, lost }: Report): Promise<void> {
  // One that is gone from the disk would take the others with it.
  const there = await Promise.all(files.map(isThere));
  // What is told of them is masked when it is drawn, by the names met before.
  for (const { file, meta } of files) [file.name, meta?.name ?? ""].forEach(meet);
  const group = files.filter((_, i) => there[i]);
  for (const { file } of files.filter((_, i) => !there[i])) say("failed", 1, t("add.gone", { name: file.name }));
  if (!group.length) return;
  const form = new FormData();
  for (const [key, value] of Object.entries(fields)) form.append(key, String(value));
  form.append("batch", "true");
  for (const { file } of group) form.append("torrents", file, file.name);
  const names = group.map(({ file, meta }) => meta?.name ?? file.name);
  try {
    const { results } = await api<{ results: Outcome[] }>("/api/torrents/upload", { method: "POST", body: form });
    results.forEach(({ status: end, error }, i) => {
      if (end === "refused") say(unanswered(error) ? "unsure" : "failed", 1, `${names[i]}: ${error}`);
      else say(ENDS[end]);
    });
  } catch (e) {
    lost(names, e);
    throw e;
  }
}

async function sendLink(link: string, fields: Fields, { say, lost }: Report): Promise<void> {
  if (/[?&]dn=/i.test(link)) meet(nameOf(link));
  try {
    const got = await api<{ status?: string; node?: string }>("/api/torrents", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ ...fields, ...sourceOf(link) }),
    });
    // A magnet given to a node waits there, out of the list here.
    say(got.status !== "resolving" ? "ok" : got.node ? "resolving_node" : "resolving");
  } catch (e) {
    if (e instanceof ApiError && e.status === 409 && e.message.includes("already added")) return say("present");
    lost([nameOf(link)], e);
    throw e;
  }
}

/** Send them, one request after the other. `chosen`: what was chosen of their files is followed. */
export async function addAll(files: readonly AddedFile[], links: readonly string[], choice: Choice, chosen = false): Promise<void> {
  const told = report(files.length + links.length);
  const fields = options(choice, status.value?.engines ?? []);
  const own = (file: AddedFile) => chosen && !!file.out;
  const steps = [
    ...groupsOf(files.filter((f) => !own(f)), limit()).map((group) => () => sendFiles(group, fields, told)),
    // A choice is for one torrent.
    ...files.filter(own).map((file) => () => sendFiles([file], { ...fields, file_priorities: prioritiesOf(file) }, told)),
    ...links.map((link) => () => sendLink(link, fields, told)),
  ];
  for (const step of steps) {
    try {
      await step();
    } catch (e) {
      // The session ended, and the page asks to sign in.
      if (e instanceof ApiError && e.status === 401) break;
    }
    told.tell();
  }
  told.finish();
}

/** Without what can hold a passkey. */
export function nameOf(link: string): string {
  const name = /[?&]dn=([^&]*)/i.exec(link)?.[1];
  try {
    if (name) return decodeURIComponent(name.replace(/\+/g, " "));
  } catch {
    // Not well formed: the rest will do.
  }
  if (/^magnet:/i.test(link)) return t("add.magnet");
  return /^https?:\/\/([^/?#]*)/i.exec(link)?.[1]?.replace(/^.*@/, "") ?? link;
}
