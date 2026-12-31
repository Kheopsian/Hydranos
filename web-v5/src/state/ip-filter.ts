import { signal } from "@preact/signals";
import { api, send } from "../api/client";

/** One block list, as last read. */
export interface ListStatus {
  source: string;
  ranges: number;
  /** Lines that say no address. */
  unreadable: number;
  /** 0 when the last reading failed. */
  loaded_at: number;
  error: string;
}
export interface Ban {
  ip: string;
  reason: string;
  added_at: number;
}
interface Settings {
  enabled: boolean;
  sources: readonly string[];
  refresh_hours: number;
}
/** /api/ipfilter */
export interface IpFilter {
  settings: Settings;
  /** Those of the bans too. */
  ranges: number;
  sources: readonly ListStatus[];
  bans: readonly Ban[];
  blocked_in: number;
  blocked_out: number;
  dropped: number;
}

/** Null until read. */
export const ipFilter = signal<IpFilter | null>(null);

export async function readIpFilter(): Promise<void> {
  ipFilter.value = await api<IpFilter>("/api/ipfilter");
}

/** The daemon takes the settings whole: they are read again first, so what another tab changed stays. It answers once the lists are read. */
export async function changeIpFilter(change: (now: Settings) => Partial<Settings>): Promise<void> {
  const { settings } = await api<IpFilter>("/api/ipfilter");
  ipFilter.value = await send<IpFilter>("PUT", "/api/ipfilter", { ...settings, ...change(settings) });
}

export const addList = (source: string) =>
  changeIpFilter(({ sources }) => ({ sources: sources.includes(source) ? sources : [...sources, source] }));
export const dropList = (source: string) => changeIpFilter(({ sources }) => ({ sources: sources.filter((s) => s.trim() !== source) }));

export async function readListsAgain(): Promise<void> {
  await send("POST", "/api/ipfilter/reload");
  await readIpFilter();
}

export async function ban(ip: string, reason: string): Promise<void> {
  await send("POST", "/api/ipfilter/bans", { ip, reason });
  await readIpFilter();
}
export async function unban(ip: string): Promise<void> {
  await send("DELETE", "/api/ipfilter/bans", { ip });
  await readIpFilter();
}

/** The lists the settings name, each with its last reading once there is one. */
export const listsOf = ({ settings, sources }: IpFilter) =>
  settings.sources
    .map((s) => s.trim())
    .filter(Boolean)
    .map((source) => ({ source, read: sources.find((r) => r.source === source) }));

/** On this server, or an address of the web. A Windows path has a drive or starts with two backslashes. */
export const isSource = (text: string) => /^(https?:\/\/\S|\/|[a-z]:[\\/]|\\\\)/i.test(text);

/** An address without what proves who is asking: a password, or a key after the question mark. */
export function shownSource(source: string): string {
  if (!/^https?:/i.test(source)) return source;
  try {
    const { protocol, host, pathname, search } = new URL(source);
    return `${protocol}//${host}${pathname}${search && "?…"}`;
  } catch {
    return source;
  }
}
