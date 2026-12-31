import { signal } from "@preact/signals";
import { ApiError } from "../api/client";

export type Block = { as: "text" | "code" | "quote"; text: string } | { as: "list"; lines: string[] };
/** One change, or what stands between them. */
export interface Entry {
  item: boolean;
  blocks: Block[];
}
export interface Section {
  /** "Fixed", as it is written. Empty for what comes before the first one. */
  name: string;
  entries: Entry[];
}
export interface Version {
  /** "4.15.0", or "Unreleased". */
  name: string;
  title: string;
  /** "2026-07-30". The newer ones have none. */
  date: string;
  sections: Section[];
}

const NUMBER = /^\d+\. /;

/** The file, newest version first. What stands above the first one is about the file. */
export function readVersions(text: string): Version[] {
  const versions: Version[] = [];
  let section: Section | undefined;
  let entry: Entry | undefined;
  /** After an empty line, what comes does not go on with what came before. */
  let fresh = true;
  /** Inside a ``` block: how far in it stands. */
  let fence = -1;

  /** Text that comes back under the same name goes with the first. */
  const open = (name: string) => {
    const sections = versions.at(-1)?.sections;
    section = sections?.find((s) => s.name === name);
    if (!section) sections?.push((section = { name, entries: [] }));
    entry = undefined;
  };
  const add = (item: boolean, block: Block) => {
    // What is further in belongs to the change above it.
    if (!item && entry) entry.blocks.push(block);
    else section?.entries.push((entry = { item, blocks: [block] }));
  };

  for (const raw of text.split(/\r?\n/)) {
    const line = raw.trim();
    const deep = raw.length - raw.trimStart().length;
    const last = entry?.blocks.at(-1);
    if (fence >= 0) {
      if (line.startsWith("```")) fence = -1;
      else if (last?.as === "code") last.text += `${last.text && "\n"}${raw.slice(Math.min(fence, deep))}`;
      continue;
    }
    if (raw.startsWith("## ")) {
      const [, name = "", rest = ""] = /^(\S+)\s*(?:--|—|–|-)?\s*(.*)$/.exec(line.slice(3)) ?? [];
      const dated = /^\d{4}-\d\d-\d\d$/.test(rest);
      versions.push({ name: name.replace(/^v(?=\d)/, ""), title: dated ? "" : rest, date: dated ? rest : "", sections: [] });
      open("");
      continue;
    }
    if (!versions.length) continue;
    if (/^#{3,6} /.test(raw)) {
      open(line.replace(/^#+ /, ""));
      continue;
    }
    if (!line || /^-{3,}$/.test(line)) {
      if (line) entry = undefined;
      fresh = true;
      continue;
    }

    const inside = !!entry?.item && deep >= 2;
    if (fresh && !inside) entry = undefined;
    // "405. Healthy means" can be the end of a sentence that wraps.
    const above = last?.as === "list" ? last.lines.at(-1) : last?.as === "text" ? last.text : "";
    const bullet = /^[-*] /.test(line) ? line.slice(2) : NUMBER.test(line) && (fresh || line.startsWith("1. ") || NUMBER.test(above ?? "")) ? line : null;
    if (line.startsWith("```")) {
      add(false, { as: "code", text: "" });
      fence = deep;
    } else if (last?.as === "code" && deep >= (entry?.item ? 6 : 4)) last.text += `\n${raw.slice(entry?.item ? 6 : 4)}`;
    else if (fresh && deep >= (inside ? 6 : 4) && bullet === null) add(false, { as: "code", text: raw.slice(inside ? 6 : 4) });
    else if (bullet !== null && deep < 2) add(true, { as: "text", text: bullet });
    else if (bullet !== null) {
      if (last?.as === "list") last.lines.push(bullet);
      else add(false, { as: "list", lines: [bullet] });
    } else if (line.startsWith(">")) {
      const said = line.replace(/^>\s?/, "");
      if (last?.as === "quote" && !fresh) last.text += ` ${said}`;
      else add(false, { as: "quote", text: said });
    } else if (last && !fresh && last.as !== "code") {
      if (last.as === "list") last.lines.push(`${last.lines.pop()} ${line}`);
      else last.text += ` ${line}`;
    } else add(false, { as: "text", text: line });
    fresh = false;
  }
  for (const v of versions) v.sections = v.sections.filter((s) => s.entries.length);
  return versions;
}
export const changesIn = (sections: readonly Section[]) => sections.reduce((sum, s) => sum + s.entries.filter((e) => e.item).length, 0);

/** A piece of a text, with what it is written in. */
export type Piece = { as: "plain" | "code" | "strong" | "em"; text: string } | { as: "link"; text: string; href: string };
const REPO = "https://github.com/Kheopsian/Hydranos/blob/main/";
export function pieces(text: string): Piece[] {
  const found: Piece[] = [];
  const plain = (s: string) => s && found.push({ as: "plain", text: s.replace(/\\([\\`*_[\]()#+\-.!])/g, "$1").replace(/ -- /g, " – ") });
  let at = 0;
  for (const m of text.matchAll(/(?<!\\)(?:`([^`]+)`|\*\*((?:[^`]|`[^`]*`)+?)\*\*|(?<![\w*])\*(?=\S)((?:[^*`]|`[^`]*`)*[^\s*])\*(?!\w)|\[([^\]]+)\]\(([^)\s]+)\))/g)) {
    plain(text.slice(at, m.index));
    at = m.index + m[0].length;
    const [, code, strong, em, label, href] = m;
    if (code) found.push({ as: "code", text: code });
    else if (strong) found.push({ as: "strong", text: strong });
    else if (em) found.push({ as: "em", text: em });
    else if (label && href) {
      const url = URL.canParse(href, REPO) ? new URL(href, REPO) : null;
      if (url && /^https?:$/.test(url.protocol)) found.push({ as: "link", text: label, href: url.href });
      else plain(label);
    }
  }
  plain(text.slice(at));
  return found;
}

const textOf = (block: Block) => (block.as === "list" ? block.lines.join(" ") : block.text);
const holds = (entry: Entry, words: readonly string[]) => {
  const text = entry.blocks.map(textOf).join(" ").toLowerCase();
  return words.every((w) => text.includes(w));
};
/** "4.15", "v4.15.0" or "2026-07" says which version, and not what is in it. */
const says = ({ name, date }: Version, word: string) =>
  (/^v?\d+\.\d/.test(word) && name.startsWith(word.replace(/^v/, ""))) || (/^\d{4}-\d/.test(word) && date.startsWith(word));
/** The version that is asked for by its whole name. Others can speak of it. */
export const isNamed = ({ name }: Version, asked: string) => asked.toLowerCase().split(/\s+/).some((w) => w.replace(/^v/, "") === name);
/** The versions with what holds every word. */
export function lookFor(versions: readonly Version[], asked: string): readonly Version[] {
  const all = asked.toLowerCase().split(/\s+/).filter(Boolean);
  if (!all.length) return versions;
  return versions.flatMap((v) => {
    const words = all.filter((w) => !says(v, w));
    if (words.every((w) => v.title.toLowerCase().includes(w))) return [v];
    const sections = v.sections.map((s) => ({ ...s, entries: s.entries.filter((e) => holds(e, words)) })).filter((s) => s.entries.length);
    return sections.length ? [{ ...v, sections }] : [];
  });
}

export const versions = signal<readonly Version[] | null>(null);
/** It is part of the program: read once for each version that runs. */
let readFor = "";
export async function readChangelog(running: string): Promise<void> {
  if (versions.value && readFor === running) return;
  // Open to all, so no key goes with it.
  const res = await fetch("/changelog.md", { cache: "no-cache" });
  if (!res.ok) throw new ApiError(res.status);
  versions.value = readVersions(await res.text());
  readFor = running;
}
