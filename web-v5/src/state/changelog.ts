import { signal } from "@preact/signals";
import { ApiError } from "../api/client";

/** One change, or a paragraph between them. */
export interface Entry {
  kind: "item" | "text" | "code";
  /** Its paragraphs. */
  parts: string[];
  /** The list under it. */
  sub: string[];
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

/** The file, newest version first. What stands above the first one is about the file. */
export function readVersions(text: string): Version[] {
  const versions: Version[] = [];
  let section: Section | null = null;
  let entry: Entry | null = null;
  /** After an empty line: a new paragraph. */
  let fresh = true;
  const into = (name: string) => {
    const { sections } = versions.at(-1) as Version;
    section = sections.find((s) => s.name === name) ?? null;
    if (!section) sections.push((section = { name, entries: [] }));
    entry = null;
  };
  const start = (kind: Entry["kind"], part: string) => section?.entries.push((entry = { kind, parts: [part], sub: [] }));
  for (const raw of text.split(/\r?\n/)) {
    const line = raw.trim();
    const deep = raw.length - raw.trimStart().length;
    if (raw.startsWith("## ")) {
      const [, name = "", rest = ""] = /^(\S+)\s*(?:--|—|–|-)?\s*(.*)$/.exec(line.slice(3)) ?? [];
      const dated = /^\d{4}-\d\d-\d\d$/.test(rest);
      versions.push({ name: name.replace(/^v(?=\d)/, ""), title: dated ? "" : rest, date: dated ? rest : "", sections: [] });
      into("");
    } else if (!versions.length || /^-{3,}$/.test(line)) entry = null;
    else if (/^#{3,6} /.test(raw)) into(line.replace(/^#+ /, ""));
    else if (!line) fresh = true;
    else {
      const last = entry as Entry | null;
      const bullet = /^(?:[-*] |(?=\d+\. ))(.*)$/.exec(line)?.[1];
      const item = last?.kind === "item";
      if (bullet !== undefined && deep < 2) start("item", bullet);
      else if (bullet !== undefined && item) last.sub.push(bullet);
      else if (deep >= 4 && (last?.kind === "code" || (fresh && !item))) {
        if (last?.kind === "code") last.parts[0] += `\n${raw.slice(4)}`;
        else start("code", raw.slice(4));
      } else if (last && !fresh && last.kind !== "code") {
        const list = last.sub.length ? last.sub : last.parts;
        list[list.length - 1] += ` ${line}`;
      } else if (item && deep >= 2) last.parts.push(line);
      else start("text", line);
      fresh = false;
    }
  }
  for (const v of versions) v.sections = v.sections.filter((s) => s.entries.length);
  return versions;
}

/** A piece of a text, with what it is written in. */
export type Piece = { as: "plain" | "code" | "strong" | "em"; text: string } | { as: "link"; text: string; href: string };
const REPO = "https://github.com/Kheopsian/Hydranos/blob/main/";
export function pieces(text: string): Piece[] {
  const found: Piece[] = [];
  const plain = (s: string) => s && found.push({ as: "plain", text: s.replace(/\\([\\`*_[\]()#+\-.!])/g, "$1").replace(/ -- /g, " – ") });
  let at = 0;
  for (const m of text.matchAll(/(?<!\\)(?:`([^`]+)`|\*\*(.+?)\*\*|\*(?=\S)([^*]+)\*|\[([^\]]+)\]\(([^)\s]+)\))/g)) {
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

const holds = (entry: Entry, words: readonly string[]) => {
  const text = [...entry.parts, ...entry.sub].join(" ").toLowerCase();
  return words.every((w) => text.includes(w));
};
/** The versions with what holds every word, or that are called so. */
export function lookFor(versions: readonly Version[], asked: string): Version[] {
  const words = asked.toLowerCase().split(/\s+/).filter(Boolean);
  if (!words.length) return [...versions];
  return versions.flatMap((v) => {
    if (words.length === 1 && v.name.toLowerCase().startsWith((words[0] as string).replace(/^v(?=\d)/, ""))) return [v];
    const sections = v.sections.map((s) => ({ ...s, entries: s.entries.filter((e) => holds(e, words)) })).filter((s) => s.entries.length);
    return sections.length || words.every((w) => v.title.toLowerCase().includes(w)) ? [{ ...v, sections: sections.length ? sections : v.sections }] : [];
  });
}

export const versions = signal<readonly Version[] | null>(null);
/** It is part of the program: read once for each version that runs. */
let of = "";
export async function readChangelog(running: string): Promise<void> {
  if (versions.value && of === running) return;
  // Open to all, so no key goes with it.
  const res = await fetch("/changelog.md", { cache: "no-cache" });
  if (!res.ok) throw new ApiError(res.status);
  versions.value = readVersions(await res.text());
  of = running;
}
