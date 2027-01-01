import { api } from "../api/client";
import { type Article, changing, type Rss, rss, send } from "./rss";
import { type Group, isGroup, newId } from "./tree";
import { rulesIn } from "./choice";
import { categories } from "./labels";
import { amountOf, DURATIONS, isFolder, secondsOf, SIZES, type Wrong } from "./workflows";

export type StoredCond = { match: "all" | "any"; rows: StoredCond[] } | { field: string; op: string; value: string; value2?: string };
/** A rule as qBittorrent writes it, and what Hydranos adds. */
export interface RssRule {
  name: string;
  enabled: boolean;
  priority: number;
  useRegex: boolean;
  mustContain: string;
  mustNotContain: string;
  episodeFilter: string;
  /** The addresses of its feeds: they may hold a passkey. */
  affectedFeeds: string[];
  /** Days. */
  ignoreDays: number;
  /** A date in words, "" when it never took anything. */
  lastMatch: string;
  smartFilter: boolean;
  previouslyMatchedEpisodes: string[];
  addPaused: boolean | null;
  assignedCategory: string;
  savePath: string;
  conditions?: StoredCond | null;
  /** Files that what it adds does not download. */
  skipFiles?: string[];
}

export interface Test {
  id: number;
  field: string;
  op: string;
  value: string;
  /** The other end of a range. */
  value2: string;
}
export const FIELDS = ["title", "category", "author", "description", "link", "size", "age"] as const;
export const TEXT_OPS = ["contains", "not_contains", "is", "is_not", "regex", "not_regex"] as const;
export const NUMBER_OPS = ["gt", "lt", "between"] as const;
export const kindOf = (field: string) => (field === "size" ? "size" : field === "age" ? "duration" : "text");
export const newTest = (field = "title"): Test => ({ id: newId(), field, op: kindOf(field) === "text" ? "contains" : "gt", value: "", value2: "" });
/** What a test keeps when it is about something else: nothing that would not fit. */
export const aboutField = (test: Test, field: string): Test =>
  kindOf(field) === kindOf(test.field) ? { ...test, field } : { ...newTest(field), id: test.id };

export interface RuleDraft {
  name: string;
  enabled: boolean;
  must: string;
  mustNot: string;
  regex: boolean;
  episodes: string;
  smart: boolean;
  ignore: string;
  feeds: readonly string[];
  category: string;
  folder: string;
  stopped: boolean;
  /** One on each line. */
  skips: string;
  when: Group<Test>;
}

/** With a unit the form has: the daemon also reads "700 m", "1,5 GB", and a bare age as hours. */
function amount(value: string, field: string): string {
  const kind = kindOf(field);
  if (kind === "text") return value;
  const [, n = "", unit = ""] = /^([\d.,]*)\s*([a-z]*)$/i.exec(value.trim()) ?? [];
  if (!n) return value;
  const known = kind === "duration" ? (unit.toLowerCase() === "d" ? "d" : "h") : (SIZES.find((s) => [s, s[0]].some((x) => x?.toLowerCase() === unit.toLowerCase())) ?? "B");
  return n.replace(",", ".") + known;
}
function itemOf(cond: StoredCond): Test | Group<Test> {
  if ("rows" in cond) return { id: newId(), kind: cond.match === "any" ? "any" : "all", of: cond.rows.map(itemOf) };
  const { field, op, value, value2 = "" } = cond;
  return { id: newId(), field, op, value: amount(value, field), value2: value2 && amount(value2, field) };
}
function condOf(item: Test | Group<Test>): StoredCond | null {
  if (isGroup(item)) {
    const rows = item.of.flatMap((x) => condOf(x) ?? []);
    return rows.length ? { match: item.kind === "any" ? "any" : "all", rows } : null;
  }
  const { field, op, value, value2 } = item;
  return { field, op, value, ...(op === "between" && { value2 }) };
}

export function ruleDraft(rule: RssRule | null): RuleDraft {
  const root = rule?.conditions && itemOf(rule.conditions);
  return {
    name: rule?.name ?? "",
    enabled: rule?.enabled ?? true,
    must: rule?.mustContain ?? "",
    mustNot: rule?.mustNotContain ?? "",
    regex: rule?.useRegex ?? false,
    episodes: rule?.episodeFilter ?? "",
    smart: rule?.smartFilter ?? false,
    ignore: String(rule?.ignoreDays ?? 0),
    feeds: rule?.affectedFeeds ?? [],
    category: rule?.assignedCategory ?? "",
    folder: rule?.savePath ?? "",
    stopped: rule?.addPaused ?? false,
    skips: rule?.skipFiles?.join("\n") ?? "",
    when: root ? (isGroup(root) ? root : { id: newId(), kind: "all", of: [root] }) : { id: newId(), kind: "all", of: [] },
  };
}
/** What to send. The daemon keeps what is not in it: what the rule took, and tags given elsewhere. */
export const ruleBody = (draft: RuleDraft, was: RssRule | null) => ({
  enabled: draft.enabled,
  priority: was?.priority ?? 0,
  useRegex: draft.regex,
  mustContain: draft.must,
  mustNotContain: draft.mustNot,
  episodeFilter: draft.episodes.trim(),
  ignoreDays: Number(draft.ignore),
  smartFilter: draft.smart,
  affectedFeeds: draft.feeds,
  assignedCategory: draft.category,
  savePath: draft.folder.trim(),
  addPaused: draft.stopped || (was?.addPaused === false ? false : null),
  // Null takes them out.
  conditions: condOf(draft.when),
  skipFiles: rulesIn(draft.skips),
});

const bytesOf = (value: string) => {
  const [n, unit] = amountOf(value, "size");
  return /^\d+(\.\d+)?$/.test(n) ? Number(n) * 1024 ** "BKMGT".indexOf(unit[0] as string) : null;
};
/** By the id of a condition, or the name of a field of the form. */
export function wrongInRule(draft: RuleDraft): ReadonlyMap<number | string, Wrong> {
  const wrong = new Map<number | string, Wrong>();
  if (!draft.name.trim()) wrong.set("name", "needed");
  if (!/^\d{1,5}$/.test(draft.ignore.trim())) wrong.set("ignore", "days");
  if (draft.folder.trim() && !isFolder(draft.folder.trim())) wrong.set("folder", "folder");
  // The daemon refuses such an add for good, and the article is used up.
  const home = categories.value ? categories.value.find((c) => c.name === draft.category)?.save_path : draft.category;
  if (!draft.folder.trim() && !home) wrong.set("folder", "nowhere");
  const look = (item: Test | Group<Test>) => {
    if (isGroup(item)) return item.of.forEach(look);
    const found = wrongTest(item);
    if (found) wrong.set(item.id, found);
  };
  look(draft.when);
  return wrong;
}
function wrongTest({ field, op, value, value2 }: Test): Wrong | null {
  // It can be asked to have none, such as no category.
  if (kindOf(field) === "text") return value.trim() || op === "is" || op === "is_not" ? null : "needed";
  const read = field === "size" ? bytesOf : (text: string) => secondsOf(text);
  const [from, to] = [read(value), read(value2)];
  if (from === null || (op === "between" && to === null)) return "number";
  return op === "between" && (to as number) < from ? "between" : null;
}
/** An age is asked in these. */
export const AGE_UNITS = ["h", "d"] as const satisfies readonly (keyof typeof DURATIONS)[];

/** How many conditions it has, groups aside. */
export const testsIn = (cond: StoredCond | null | undefined): number =>
  !cond ? 0 : "rows" in cond ? cond.rows.reduce((sum, row) => sum + testsIn(row), 0) : 1;

// ---- Asking the daemon

/** It is not the one that was opened any more. */
export class RuleMoved extends Error {
  constructor(readonly now: RssRule | null) {
    super();
  }
}
/** It has its new name, and is otherwise as it was. */
export class OnlyRenamed extends Error {
  constructor(
    readonly now: RssRule,
    why: string,
  ) {
    super(why);
  }
}
/** Another rule has this name: writing it would put this one in its place. */
export class NameTaken extends Error {}

const at = (name: string) => `rules/${encodeURIComponent(name)}`;
/** What it took changes by itself. */
const kept = ({ lastMatch: _, previouslyMatchedEpisodes: __, ...rest }: RssRule) => rest;
/** Nor is a switch in the list a change that a form would undo. */
const words = (rule: RssRule) => JSON.stringify({ ...kept(rule), enabled: null });
const readRules = async () => (await api<Rss>("/api/rss")).rules;

export async function saveRule(draft: RuleDraft, was: RssRule | null): Promise<string> {
  const name = draft.name.trim();
  const now = await readRules();
  const stored = now.find((r) => r.name === was?.name) ?? null;
  if (was && (!stored || words(stored) !== words(was))) throw new RuleMoved(stored);
  const body = ruleBody(draft, was);
  if (stored && draft.enabled === was?.enabled) body.enabled = stored.enabled;
  if (name !== was?.name && now.some((r) => r.name === name)) throw new NameTaken();
  await changing(
    (async () => {
      const renamed = stored && stored.name !== name;
      if (renamed) {
        // Refused here, nothing has changed yet.
        await send("POST", "preview", body);
        // First: the daemon looks at the articles as soon as a rule is stored,
        // and could not note under the old name what it took.
        await send("POST", `${at(stored.name)}/rename`, { name });
      }
      try {
        await send("PUT", at(name), body);
      } catch (e) {
        throw renamed ? new OnlyRenamed({ ...stored, name }, e instanceof Error ? e.message : String(e)) : e;
      }
    })(),
  );
  return name;
}
export const turnRule = (name: string, enabled: boolean) =>
  changing(
    (async () => {
      const stored = (await readRules()).find((r) => r.name === name);
      if (!stored) throw new RuleMoved(null);
      const { name: _, ...rest } = kept(stored);
      await send("PUT", at(name), { ...rest, enabled });
    })(),
  );
export const removeRule = (name: string) => changing(send("DELETE", at(name)));

/** What it would take of the articles there are. Nothing is added. */
export interface RulePreview {
  count: number;
  would_add: number;
  feeds: { id: number; path: string; articles: (Article & { size_unknown?: boolean })[] }[];
}
export const previewRule = (draft: RuleDraft, was: RssRule | null) =>
  send<RulePreview>("POST", "preview", {
    ...ruleBody(draft, was),
    // The days to wait and the episodes taken count too.
    ...(was && { lastMatch: was.lastMatch, previouslyMatchedEpisodes: was.previouslyMatchedEpisodes }),
  });

/** The path of a feed by its address, null when there is none any more. */
export const feedPath = (url: string) => rss.value?.feeds.find((f) => f.url === url)?.path ?? null;
/** An address as it can be shown: its site alone. */
export const siteOf = (url: string) => {
  try {
    return new URL(url).host;
  } catch {
    return "?";
  }
};
