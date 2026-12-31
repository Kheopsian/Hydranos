import { signal } from "@preact/signals";
import { api, send as ask } from "../api/client";
import { inOrder } from "./order";
import type { RssRule } from "./rss-rules";
import { isPrivate, mask } from "./private";

/** One feed of /api/rss. */
export interface Feed {
  id: number;
  /** "Folder\Name" */
  path: string;
  /** It may hold a passkey: only `url_masked` is shown. */
  url: string;
  url_masked: string;
  /** What the feed calls itself. */
  title: string;
  refresh_secs: number;
  /** 0 when it was never fetched. */
  last_refresh: number;
  last_error: string;
  loading: boolean;
  articles: number;
  unread: number;
  /** Why its engine may not reach it. */
  blocked: string | null;
}
export interface Rss {
  enabled: boolean;
  max_articles: number;
  default_refresh_secs: number;
  min_refresh_secs: number;
  feeds: Feed[];
  folders: string[];
  rules: RssRule[];
}
export interface Article {
  guid: string;
  title: string;
  torrent_url: string;
  link: string;
  author: string;
  category: string;
  date: number;
  /** 0 when the feed does not say. */
  size: number;
  read: boolean;
  /** `outcome` is "added", "already", or "refused: why". */
  taken: { rule: string; at: number; outcome: string } | null;
}

export const rss = signal<Rss | null>(null);
/** The last read failed: what is shown is from before. */
export const rssFailed = signal(false);
const order = inOrder();
export async function readRss(): Promise<void> {
  const isNewer = order.begin();
  try {
    const got = await api<Rss>("/api/rss");
    if (!isNewer()) return;
    rss.value = got;
    rssFailed.value = false;
  } catch {
    if (isNewer()) rssFailed.value = true;
  }
}

export const send = <T = unknown>(method: string, path: string, body?: unknown) => ask<T>(method, `/api/rss/${path}`, body);
/** What is read again after a change is from after it, even when the change was refused halfway. */
export async function changing<T>(change: Promise<T>): Promise<T> {
  try {
    return await change;
  } finally {
    order.wrote();
    await readRss();
  }
}

export const readArticles = (id: number) => api<Article[]>(`/api/rss/feeds/${id}/articles`);
/** By hand. The feed says how it went. */
export function refresh(id: number) {
  // It answers once done: what is under way is read meanwhile.
  setTimeout(() => void readRss(), 300);
  return changing(send("POST", `feeds/${id}/refresh`));
}
export const refreshAll = () => changing(send("POST", "refresh"));
export const markRead = (id: number) => changing(send("POST", `feeds/${id}/read`, {}));
export const removeFeed = (id: number) => changing(send("DELETE", `feeds/${id}`));
export const addArticle = (id: number, guid: string, category: string) =>
  changing(send<{ already: boolean }>("POST", `feeds/${id}/download`, { guid, category }));

export interface FeedDraft {
  url: string;
  name: string;
  folder: string;
  /** Minutes. */
  every: string;
}
/** As it is read: "a / b / Name". */
export const shownPath = (path: string) => path.split("\\").join(" / ");
/** What a feed is called, to draw. */
export const feedName = (path: string) => (isPrivate.value ? mask.title(path) : shownPath(path));
/** "a\b\Name" is Name in a\b. */
export const splitPath = (path: string) => {
  const at = path.lastIndexOf("\\");
  return { folder: path.slice(0, Math.max(0, at)), name: path.slice(at + 1) };
};
export const feedDraft = (feed: Feed | null, usual: number): FeedDraft => ({
  url: feed?.url ?? "",
  ...splitPath(feed?.path ?? ""),
  every: String(Math.round((feed?.refresh_secs ?? usual) / 60)),
});
export type FeedWrong = "url" | "name" | "path" | "every";
/** The first thing wrong, by the field it is about. */
export function wrongFeed(draft: FeedDraft, isNew: boolean, least: number): FeedWrong | null {
  const { url, name, folder, every } = draft;
  if (!/^https?:\/\/[^/]/i.test(url.trim())) return "url";
  // Without one, a new feed is named after its site: but not inside a folder.
  if (!name.trim() && (!isNew || folder.trim())) return "name";
  if (name.includes("\\")) return "name";
  if (folder.trim() && folder.split("\\").some((part) => !part.trim())) return "path";
  return /^\d{1,6}$/.test(every.trim()) && Number(every) * 60 >= least ? null : "every";
}
export function saveFeed(draft: FeedDraft, was: Feed | null) {
  const path = [draft.folder.trim(), draft.name.trim()].filter(Boolean).join("\\");
  const body = { url: draft.url.trim(), path, refresh_secs: Number(draft.every) * 60 };
  if (!was) return changing(send<Feed>("POST", "feeds", body));
  // Only what was changed here: the rest may have moved since, or be no whole number of minutes.
  const kept = feedDraft(was, 0);
  const part = {
    ...(body.url !== was.url && { url: body.url }),
    ...(path !== was.path && { path }),
    ...(draft.every !== kept.every && { refresh_secs: body.refresh_secs }),
  };
  return Object.keys(part).length ? changing(send<Feed>("PATCH", `feeds/${was.id}`, part)) : Promise.resolve(was);
}

/** Feeds by the folder they are in, those in none first. */
export function byFolder(feeds: readonly Feed[]): [string, Feed[]][] {
  const found = new Map<string, Feed[]>();
  for (const feed of feeds) {
    const { folder } = splitPath(feed.path);
    const mine = found.get(folder);
    if (mine) mine.push(feed);
    else found.set(folder, [feed]);
  }
  for (const mine of found.values()) mine.sort((a, b) => a.path.localeCompare(b.path));
  return [...found].sort(([a], [b]) => a.localeCompare(b));
}

/** A link from outside goes in the page only when it is one to a page. */
export const webLink = (url: string) => (/^https?:\/\//i.test(url) ? url : undefined);
