import { signal } from "@preact/signals";
import { api } from "../api/client";
import { inOrder } from "./order";

export interface Cond {
  kind: "cond";
  field: string;
  op: string;
  value: string;
  /** It counts once it has held this long without a break: "7d". */
  for?: string;
  /** The tag a field is about. */
  tag?: string;
}
export type Node = Cond | { kind: "all" | "any"; of: Node[] } | { kind: "not"; of: Node };

export interface Action {
  type: string;
  to?: string;
  tags?: string[];
  with_files?: boolean;
  url?: string;
  engine?: string;
  allow_breaking_hardlinks?: boolean;
  urls?: string[];
  list_url?: string;
}
/** The activity gives no more lines than this. */
export const MAX_DEEDS = 500;
export const TRIGGERS = ["schedule", "completed", "added"] as const;
export type Trigger = (typeof TRIGGERS)[number];

/** One of /api/workflows. */
export interface Workflow {
  id: string;
  name: string;
  enabled: boolean;
  position: number;
  trigger: Trigger;
  interval_secs: number;
  /** 0 when it never ran. */
  last_run: number;
  /** The most torrents it acts on each time. */
  cap: number | null;
  /** Null when what is stored cannot be read. */
  when: Node | null;
  then: Action[] | null;
  /** Why it cannot run as it is. */
  problem?: string | null;
}
/** What a condition can be about, from /api/workflows/fields. */
export interface Field {
  name: string;
  label: string;
  group: string;
  kind: "text" | "number" | "duration" | "size" | "percent" | "bool" | "tags";
  operators: string[];
  choices_from: "" | "categories" | "tags" | "trackers" | "engines";
  choices: string[] | null;
  arg: { key: string } | null;
}
/** One line of /api/workflows/activity, the latest first. */
export interface Deed {
  at: number;
  workflow_name: string;
  info_hash: string;
  torrent_name: string;
  /** Joined with "+". */
  action: string;
  outcome: "applied" | "failed" | "skipped" | "dry_run_no_match";
  detail: string;
}
/** /api/workflows/links: how many torrents have had their hardlinks counted. */
export interface Links {
  catalogue: number;
  measured: number;
  data_missing: number;
  partly_missing: number;
}

export const workflows = signal<readonly Workflow[] | null>(null);
export const deeds = signal<readonly Deed[] | null>(null);
/** The last read failed: what is shown is from before. */
export const workflowsFailed = signal(false);
export const links = signal<Links | null>(null);
export const catalogue = signal<{ fields: readonly Field[]; groups: readonly string[] } | null>(null);

const order = inOrder();
export async function readWorkflows(): Promise<void> {
  const isNewer = order.begin();
  const [rows, done] = await Promise.allSettled([
    api<Workflow[]>("/api/workflows"),
    api<{ activity: Deed[] }>("/api/workflows/activity"),
    readLinks(),
  ]);
  if (!isNewer()) return;
  if (rows.status === "fulfilled") workflows.value = rows.value;
  if (done.status === "fulfilled") deeds.value = done.value.activity;
  workflowsFailed.value = rows.status === "rejected" || done.status === "rejected";
}
async function readLinks(): Promise<void> {
  links.value = await api<Links>("/api/workflows/links");
}
export async function readFields(): Promise<void> {
  catalogue.value ??= await api("/api/workflows/fields");
}

/** Those that ask how the files of a torrent are linked: only counted torrents match. */
const LINKED = ["link_count", "external_links", "freeable_bytes", "data_missing", "shared_blocks"];
export const asksLinks = (node: Node | null): boolean =>
  !!node && (node.kind === "cond" ? LINKED.includes(node.field) : node.kind === "not" ? asksLinks(node.of) : node.of.some(asksLinks));

// ---- What is typed

export interface Rule {
  id: number;
  field: string;
  op: string;
  /** Null until one is chosen: for some fields, "" is one. */
  value: string | null;
  /** "" when it only has to be true now. */
  hold: string;
  tag: string;
}
export interface Group {
  id: number;
  kind: "all" | "any" | "none";
  of: readonly (Rule | Group)[];
}
export const isGroup = (item: Rule | Group): item is Group => "of" in item;

/** The daemon has one action to delete, but the files are the whole question. */
export type Doing = Omit<Action, "tags" | "urls" | "with_files"> & {
  id: number;
  tags: string;
  urls: string;
  /** What was stored, for an action this page does not know. */
  stored?: Action;
};
export const DOINGS = [
  "add_tags",
  "remove_tags",
  "set_category",
  "set_location",
  "graduate",
  "pause",
  "resume",
  "add_trackers",
  "webhook",
  "delete",
  "delete_with_files",
] as const;
export const deletes = (type: string) => type === "delete" || type === "delete_with_files";

export interface Draft {
  name: string;
  trigger: Trigger;
  /** "15m" */
  every: string;
  cap: string;
  when: Group;
  then: readonly Doing[];
}

let ids = 0;
export const newRule = (field = "category"): Rule => ({ id: ++ids, field, op: "eq", value: null, hold: "", tag: "" });
export const newGroup = (): Group => ({ id: ++ids, kind: "any", of: [newRule()] });
export const newDoing = (type = "add_tags"): Doing => ({ id: ++ids, type, tags: "", urls: "" });

function itemOf(node: Node): Rule | Group {
  if (node.kind === "cond")
    return { id: ++ids, field: node.field, op: node.op, value: node.value ?? "", hold: node.for ?? "", tag: node.tag ?? "" };
  if (node.kind !== "not") return { id: ++ids, kind: node.kind, of: node.of.map(itemOf) };
  // "None of these" is what "not any of these" says.
  const inside = node.of.kind === "any" ? node.of.of : [node.of];
  return { id: ++ids, kind: "none", of: inside.map(itemOf) };
}
function nodeOf(item: Rule | Group, timed: boolean): Node {
  if (isGroup(item)) {
    const of = item.of.map((x) => nodeOf(x, timed));
    return item.kind === "none" ? { kind: "not", of: { kind: "any", of } } : { kind: item.kind, of };
  }
  return {
    kind: "cond",
    field: item.field,
    op: item.op,
    // As typed: a space can be what a text is looked for with.
    value: item.value ?? "",
    // An event happens once: nothing can have held since.
    ...(timed && item.hold && { for: item.hold }),
    ...(item.tag && { tag: item.tag }),
  };
}

export function draftOf(from: Workflow | null): Draft {
  if (!from) return { name: "", trigger: "schedule", every: "15m", cap: "500", when: { id: ++ids, kind: "all", of: [newRule()] }, then: [newDoing()] };
  const root = from.when ? itemOf(from.when) : { id: ++ids, kind: "all" as const, of: [] };
  return {
    name: from.name,
    trigger: from.trigger,
    every: lengthOf(from.interval_secs),
    cap: String(from.cap ?? 500),
    when: isGroup(root) ? root : { id: ++ids, kind: "all", of: [root] },
    then: (from.then ?? []).map((a) => ({
      ...a,
      id: ++ids,
      type: a.type === "delete" && a.with_files ? "delete_with_files" : a.type,
      tags: (a.tags ?? []).join(", "),
      urls: (a.urls ?? []).join("\n"),
      stored: a,
    })),
  };
}

const pieces = (text: string, by: RegExp) => text.split(by).map((x) => x.trim()).filter(Boolean);
function actionOf(d: Doing): Action {
  const to = d.to?.trim() ?? "";
  const allow_breaking_hardlinks = !!d.allow_breaking_hardlinks;
  switch (d.type) {
    case "delete":
      return { type: "delete", with_files: false };
    case "delete_with_files":
      return { type: "delete", with_files: true };
    case "set_category":
      return { type: d.type, to };
    case "set_location":
      return { type: d.type, to, allow_breaking_hardlinks };
    case "graduate":
      return { type: d.type, to, ...(d.engine && { engine: d.engine }), allow_breaking_hardlinks };
    case "add_tags":
    case "remove_tags":
      return { type: d.type, tags: pieces(d.tags, /,/) };
    case "add_trackers":
      return { type: d.type, urls: pieces(d.urls, /\s+/), list_url: d.list_url?.trim() ?? "" };
    case "webhook":
      return { type: d.type, url: d.url?.trim() ?? "" };
    case "pause":
    case "resume":
      return { type: d.type };
    default:
      return d.stored ?? { type: d.type };
  }
}

/** What to send for a draft that has nothing wrong. */
export const bodyOf = (draft: Draft, was: Workflow | null) => {
  const timed = draft.trigger === "schedule";
  return {
    id: was?.id ?? "",
    name: draft.name.trim(),
    // A new one is looked at first, then switched on.
    enabled: was?.enabled ?? false,
    position: was?.position ?? 0,
    trigger: draft.trigger,
    // Not on show for an event, so what is typed there may be wrong.
    interval_secs: timed ? Math.round(secondsOf(draft.every) ?? 900) : (was?.interval_secs ?? 900),
    cap: timed ? Number(draft.cap) : (was?.cap ?? 500),
    when: nodeOf(draft.when, timed),
    then: draft.then.map(actionOf),
  };
};

// ---- Numbers with a unit

export const DURATIONS = { s: 1, m: 60, h: 3600, d: 86400 } as const;
export const SIZES = ["B", "KB", "MB", "GB", "TB", "KiB", "MiB", "GiB", "TiB"] as const;

/** "36h" as "36" and "h". A bare number is in seconds, or in bytes. */
export function amountOf(value: string, kind: "duration" | "size"): [string, string] {
  const [, n = "", typed = ""] = /^([^a-z]*)([a-z]*)$/i.exec(value.trim()) ?? [];
  const units: readonly string[] = kind === "duration" ? Object.keys(DURATIONS) : SIZES;
  const unit = units.find((u) => u.toLowerCase() === typed.toLowerCase());
  return [n.trim(), unit ?? (n ? (units[0] as string) : kind === "duration" ? "d" : "GiB")];
}
const numberOf = (text: string) => (/^\d+(\.\d+)?$/.test(text) ? Number(text) : null);
/** Null when it is no length of time. */
export function secondsOf(value: string): number | null {
  const [n, unit] = amountOf(value, "duration");
  const typed = numberOf(n);
  return typed === null ? null : typed * DURATIONS[unit as keyof typeof DURATIONS];
}
/** In the largest unit that says it whole. */
export function lengthOf(seconds: number): string {
  const unit = (["d", "h", "m", "s"] as const).find((u) => seconds % DURATIONS[u] === 0) ?? "s";
  return `${seconds / DURATIONS[unit]}${unit}`;
}

// ---- What is wrong with a draft

export const MAX_CAP = 5000;
/** These can be asked to be empty. */
export const canBeNone = (rule: Rule) =>
  (rule.op === "eq" || rule.op === "ne") && ["category", "tracker_host", "tracker_error_msg", "tracker_error_class"].includes(rule.field);

export type Wrong = "no_action" | "needed" | "number" | "empty" | "hold" | "timer_only" | "alone" | "timer_webhook" | "url" | "folder" | "announce" | "interval" | "cap";
/** By the id of a rule, group or action, or the name of a field of the form. */
export function wrongIn(draft: Draft, fields: readonly Field[]): ReadonlyMap<number | string, Wrong> {
  const wrong = new Map<number | string, Wrong>();
  const timed = draft.trigger === "schedule";
  if (!draft.name.trim()) wrong.set("name", "needed");
  if (timed) {
    if ((secondsOf(draft.every) ?? 0) < 60) wrong.set("every", "interval");
    if (!/^\d+$/.test(draft.cap) || Number(draft.cap) < 1 || Number(draft.cap) > MAX_CAP) wrong.set("cap", "cap");
  }
  const look = (item: Rule | Group) => {
    if (isGroup(item)) {
      // An event is about one torrent: no condition is any of them.
      const anyone = !timed && item === draft.when && item.kind !== "none";
      if (!item.of.length && !anyone) wrong.set(item.id, "empty");
      item.of.forEach(look);
      return;
    }
    const found = wrongRule(item, fields.find((f) => f.name === item.field)?.kind, timed);
    if (found) wrong.set(item.id, found);
  };
  look(draft.when);
  if (!draft.then.length) wrong.set("then", "no_action");
  for (const d of draft.then) {
    const found = wrongDoing(d, draft, timed);
    if (found) wrong.set(d.id, found);
  }
  return wrong;
}
function wrongRule(rule: Rule, kind: Field["kind"] | undefined, timed: boolean): Wrong | null {
  if (!timed && (rule.field === "tag_age" || LINKED.includes(rule.field))) return "timer_only";
  if (rule.value === null || (rule.field === "tag_age" && !rule.tag)) return "needed";
  if (kind === "duration" || kind === "size") {
    if (numberOf(amountOf(rule.value, kind)[0]) === null) return "number";
  } else if (kind === "number" || kind === "percent") {
    if (numberOf(rule.value.trim()) === null) return "number";
  } else if (!(kind === "text" ? rule.value : rule.value.trim()) && !canBeNone(rule)) return "needed";
  return timed && rule.hold && secondsOf(rule.hold) === null ? "hold" : null;
}
const isWeb = (url: string) => /^https?:\/\/[^/]/i.test(url);
function wrongDoing(d: Doing, draft: Draft, timed: boolean): Wrong | null {
  if (deletes(d.type)) return draft.then.length > 1 ? "alone" : null;
  const { to = "", tags = [], url = "", urls = [], list_url = "" } = actionOf(d);
  switch (d.type) {
    case "set_category":
    case "graduate":
      return to ? null : "needed";
    case "set_location":
      // The daemon may run on Windows.
      return !/^(\/|\\\\|[a-z]:[\\/])/i.test(to) || to.split(/[\\/]/).includes("..") ? "folder" : null;
    case "add_tags":
    case "remove_tags":
      return tags.length ? null : "needed";
    case "webhook":
      return !isWeb(url) ? "url" : timed && draft.then.every((x) => x.type === "webhook") ? "timer_webhook" : null;
    case "add_trackers":
      if (!urls.length && !list_url) return "needed";
      return urls.some((u) => !/^(https?|udp):\/\/[^/]/i.test(u)) || (list_url && !isWeb(list_url)) ? "announce" : null;
    default:
      return null;
  }
}

// ---- Changing one part of the tree

/** The tree with one item replaced, or taken out. A group left empty goes too. */
export function put(group: Group, id: number, next: Rule | Group | null): Group {
  const of = group.of.flatMap((item): (Rule | Group)[] => {
    if (item.id === id) return next ? [next] : [];
    if (!isGroup(item)) return [item];
    const inside = put(item, id, next);
    return inside.of.length || !item.of.length ? [inside] : [];
  });
  return { ...group, of };
}

const has = (group: Group, id: number): boolean => group.id === id || group.of.some((x) => x.id === id || (isGroup(x) && has(x, id)));
function beside(group: Group, id: number): number {
  const at = group.of.findIndex((x) => x.id === id);
  if (at >= 0) return (group.of[at + 1] ?? group.of[at - 1] ?? group).id;
  const inside = group.of.find((x) => isGroup(x) && has(x, id));
  return inside && isGroup(inside) ? beside(inside, id) : group.id;
}
/** The item to go to once one is taken out: the next one, or else the group it was in. */
export function nextTo(root: Group, id: number): number {
  const left = put(root, id, null);
  let to = beside(root, id);
  // Its group may go with it.
  while (!has(left, to)) to = beside(root, to);
  return to;
}

/** What a rule keeps when it is about something else: nothing that would not fit. */
export function about(rule: Rule, field: Field): Rule {
  const op = field.operators.includes(rule.op) ? rule.op : (field.operators[0] ?? "eq");
  return { ...newRule(field.name), id: rule.id, op, value: field.kind === "bool" ? "true" : null, hold: rule.hold };
}

// ---- Asking the daemon

const post = <T>(path: string, body?: unknown) =>
  api<T>(path, {
    method: "POST",
    ...(body !== undefined && { headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) }),
  });

/** What it would do now. Nothing is changed. */
export interface Preview {
  matched: number;
  would_apply: number;
  skipped: number;
  /** More match than it takes at once. */
  capped: boolean;
  /** It would delete more than half of all torrents, so it is not let to run. */
  breaker?: boolean;
  freed_bytes: number;
  /** Torrents an event could have been about. */
  downloading?: number;
  recent?: number;
  /** Match, but not for long enough yet. */
  waiting?: number;
  waiting_sample?: { fires_at: number | null }[];
  sample: { info_hash: string; name: string; engine: string; total_size: number }[];
}
export const readPreview = (draft: Draft, was: Workflow | null) => post<Preview>("/api/workflows/preview", bodyOf(draft, was));

/** Someone else saved it, or deleted it, since it was opened. */
export class Moved extends Error {
  constructor(readonly now: Workflow | null) {
    super();
  }
}
const kept = ({ name, trigger, interval_secs, cap, when, then }: Workflow) => JSON.stringify([name, trigger, interval_secs, cap, when, then]);

/** The stored one, once it is sure to be the one that was opened. */
async function unmoved(was: Workflow): Promise<Workflow> {
  const now = (await api<Workflow[]>("/api/workflows")).find((w) => w.id === was.id) ?? null;
  if (!now || kept(now) !== kept(was)) throw new Moved(now);
  return now;
}

/** `was` is the one the draft started from. Throws `Moved` when that is not what is stored. */
export async function save(draft: Draft, was: Workflow | null): Promise<Workflow> {
  const now = was && (await unmoved(was));
  // Switched on or off meanwhile: that is not the draft's to undo.
  const saved = await post<Workflow>("/api/workflows", bodyOf(draft, now));
  order.wrote();
  await readWorkflows();
  return saved;
}
export async function turn(id: string, enabled: boolean): Promise<void> {
  const now = (await api<Workflow[]>("/api/workflows")).find((w) => w.id === id);
  if (now) await post("/api/workflows", { ...now, enabled });
  order.wrote();
  await readWorkflows();
}
export async function remove(id: string): Promise<void> {
  await api(`/api/workflows/${encodeURIComponent(id)}`, { method: "DELETE" });
  order.wrote();
  await readWorkflows();
}
export interface Ran {
  applied: number;
  skipped: number;
  failed: number;
  capped: boolean;
  breaker: boolean;
}
/** Throws `Moved` when the daemon would run something else than what was opened. */
export async function runNow(was: Workflow): Promise<Ran> {
  await unmoved(was);
  const ran = await post<Ran | { error: string }>(`/api/workflows/${encodeURIComponent(was.id)}/run`);
  void readWorkflows();
  if ("error" in ran) throw new Error(ran.error);
  return ran;
}

// ---- What waits on one torrent

/** A condition, as one torrent stands against it. */
export interface Stand {
  field: string;
  op: string;
  value: string;
  tag?: string;
  kind: Field["kind"];
  /** Now, and for as long as it has to be. */
  holds: boolean;
  /** The workflow needs it not to be true. */
  negated?: boolean;
  current: string | number | boolean | string[] | null;
  /** On one that has to hold for some time, once it does. `since` is null until a run has seen it. */
  for_secs?: number;
  since?: number | null;
  due?: number;
}
export interface Wait {
  id: string;
  name: string;
  then: Action[];
  ready: boolean;
  /** Null when something else than time is in its way. */
  fires_at: number | null;
  conditions: Stand[];
}
export const readWaits = (hash: string, engine: string) =>
  api<{ computed_at: number; workflows: Wait[] }>(`/api/workflows/for/${hash}?engine=${encodeURIComponent(engine)}`);
