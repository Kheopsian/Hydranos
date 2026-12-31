import { computed, effect, signal } from "@preact/signals";
import { api, send } from "../api/client";
import { status } from "../api/stream";

/** The configuration file of the daemon: tables of settings. Some hold tables of their own. */
type File = Readonly<Record<string, unknown>>;
export type Value = string | number | boolean;
/** A field holds a text, a switch does not. */
type Draft = string | boolean;
export type Wrong = "number" | "whole" | "low" | "high" | "order";

interface About {
  /** Its texts, when another setting has the same name. */
  text?: string;
  /** What the daemon goes by when the file does not say. */
  usual?: Value;
  choices?: readonly string[];
  /** Shown in this unit. */
  unit?: "mib_s" | "kib_s" | "mib" | "s" | "min" | "percent";
  /** How many of what the file holds are one of what is shown. */
  each?: number;
  least?: number;
  most?: number;
  /** Can have decimals. */
  parts?: boolean;
  /** Few need it. */
  advanced?: boolean;
}

const MIB = 2 ** 20;
const LIMITLESS = { least: -1 } as const;
/** What is known of the settings of an engine, a card each. */
const ENGINE: Readonly<Record<string, Readonly<Record<string, About>>>> = {
  speed: {
    upload_rate_limit: { usual: 0, unit: "mib_s", each: MIB, least: 0, parts: true },
    download_rate_limit: { usual: 0, unit: "mib_s", each: MIB, least: 0, parts: true },
  },
  queue: {
    active_downloads: { usual: 0, ...LIMITLESS },
    queueing: { usual: false },
    active_seeds: { usual: -1, ...LIMITLESS },
    active_limit: { usual: -1, ...LIMITLESS },
    dont_count_slow_torrents: { usual: false },
    slow_torrent_dl_rate_threshold: { usual: 2, unit: "kib_s", least: 0 },
    slow_torrent_ul_rate_threshold: { usual: 2, unit: "kib_s", least: 0 },
    slow_torrent_inactive_timer: { usual: 60, unit: "s", least: 0 },
  },
  share: {
    max_ratio: { usual: -1, ...LIMITLESS, parts: true },
    max_seeding_time: { usual: -1, unit: "min", ...LIMITLESS },
    max_inactive_seeding_time: { usual: -1, unit: "min", ...LIMITLESS },
    share_limit_action: { usual: "stop", choices: ["stop", "remove", "remove_with_files"] },
  },
  peers: {
    enable_dht: { usual: true },
    enable_pex: { usual: true },
    enable_lsd: {},
    enable_udp_trackers: { usual: true },
    max_connections: { least: 0 },
    peer_encryption: { usual: "allow", choices: ["allow", "prefer", "require"] },
    max_dials_per_sec: { usual: 50, least: 0, parts: true, advanced: true },
    peer_timeout: { usual: 300, unit: "s", least: 0, advanced: true },
    max_unknown_infohash_per_ip: { usual: 20, least: 0, advanced: true },
    choking: { usual: false, advanced: true },
    max_uploads_per_torrent: { ...LIMITLESS, advanced: true },
    max_uploads: { usual: -1, ...LIMITLESS, advanced: true },
  },
  work: {
    default_save_path: { usual: "" },
    announce_sort: { usual: "default", choices: ["default", "size", "ratio"] },
    registration_retry_minutes: { usual: 6, unit: "min", least: 0, advanced: true },
    piece_memory_mb: { usual: 0, unit: "mib", least: 0, advanced: true },
    resume_fast_secs: { usual: 60, unit: "s", least: 0, advanced: true },
  },
};
const PERCENT = { unit: "percent", least: 1, most: 100 } as const;
const CHECK = { usual: 0, least: 0, most: 64 } as const;
const DRAIN: Readonly<Record<string, About>> = {
  enabled: { text: "drain_enabled", usual: true },
  high_watermark_pct: { usual: 95, ...PERCENT },
  low_watermark_pct: { usual: 85, ...PERCENT },
  check_interval_seconds: { usual: 60, unit: "s", least: 1, advanced: true },
};

export const PAGES = ["race", "hoard", "general", "speedtest"] as const;
export type ConfigPage = (typeof PAGES)[number];
interface Card {
  /** Names its title. */
  id: string;
  page: ConfigPage;
  /** Its table in the file. */
  section: string;
  settings: Readonly<Record<string, About>>;
}
const engine = (id: "race" | "hoard"): Card[] => Object.entries(ENGINE).map(([card, settings]) => ({ id: card, page: id, section: id, settings }));
const CARDS: readonly Card[] = [
  { id: "drain", page: "race", section: "race_drain", settings: DRAIN },
  ...engine("race"),
  ...engine("hoard"),
  {
    id: "web",
    page: "general",
    section: "daemon",
    settings: { api_host: { usual: "0.0.0.0" }, api_port: { usual: 8199, least: 1, most: 65_535 }, data_dir: { advanced: true } },
  },
  { id: "login", page: "general", section: "auth", settings: { username: {} } },
  {
    id: "files",
    page: "general",
    section: "daemon",
    settings: {
      create_torrent_folder: { usual: false },
      verify_on_upload: { usual: true },
      read_cache_mb: { usual: 256, unit: "mib", least: 0, most: 65_536 },
      recheck_torrents: { ...CHECK, advanced: true },
      recheck_per_disk: { ...CHECK, advanced: true },
      recheck_pieces: { ...CHECK, advanced: true },
    },
  },
  {
    id: "speedtest",
    page: "speedtest",
    section: "vpn_speedtest",
    settings: {
      enabled: { text: "speedtest_enabled" },
      iperf3_server: {},
      iperf3_port: { usual: 5201, least: 1, most: 65_535 },
      duration_secs: { usual: 10, unit: "s", least: 1, most: 60 },
      interval_secs: { usual: 0, unit: "s", least: 0 },
    },
  },
];

// The daemon applies these when it saves them, and adds them to a file that lacks them.
const LIVE_ENGINE: ReadonlySet<string> = new Set([
  ...["default_save_path", "peer_timeout", "peer_encryption", "max_unknown_infohash_per_ip", "choking", "max_uploads_per_torrent", "max_uploads", "announce_sort"],
  ...[...Object.keys(ENGINE.speed ?? {}), ...Object.keys(ENGINE.queue ?? {}), ...Object.keys(ENGINE.share ?? {})],
]);
const LIVE_DAEMON: ReadonlySet<string> = new Set(["recheck_torrents", "recheck_per_disk", "recheck_pieces", "read_cache_mb", "verify_on_upload"]);
/** Read from the file each time they are used. The daemon asks for a restart all the same. */
const READ_LIVE = /^(race_drain\.(enabled|high_watermark_pct|low_watermark_pct)|daemon\.create_torrent_folder|vpn_speedtest\.\w+)$/;
/** What an engine goes by when its file says nothing, where it is not the usual. */
const ABSENT: Readonly<Record<string, Value>> = { "race.enable_lsd": true, "hoard.enable_lsd": false, max_uploads_per_torrent: 0 };

/** Set elsewhere, as a whole: on the Network tab, on the Trackers page, in the account. */
const ELSEWHERE: ReadonlySet<string> = new Set([
  ...["listen_port", "listen_interfaces", "bind_interface", "enable_ipv6", "listen_port_proxy_v2", "listen_addr_proxy_v2", "proxy_v2_trusted_sources"],
  ...["socks5_outbound_host", "socks5_outbound_port", "socks5_outbound_user", "socks5_outbound_pass", "announce_proxy", "announce_ip", "allow_direct"],
  ...["kill_switch", "socks5_host", "socks5_port", "socks5_user", "socks5_pass", "egress", "gluetun_port_forward", "gluetun_url", "gluetun_api_key"],
  ...["wireguard_enabled", "wireguard_config", "wireguard_provider", "wireguard_port", "wireguard_port_forward", "preallocate", "api_key", "password_hash"],
]);
const NOT_HERE = /^(network|proxy|dedup|announce_\w+)(\.|$)/;
/** Of older versions: nothing reads them any more. */
const DEAD_TABLES = /^(bench|metrics|peer_intel|arr_cleanup|notify)(\.|$)|^(race|hoard)\.(custom_choking|disk_slots)(\.|$)/;
/** Nothing reads these, though some are in the file of a new install. */
const DEAD: ReadonlySet<string> = new Set(["daemon.agent_token", "race.file_pool_size", "hoard.file_pool_size", "race_drain.min_age_minutes", ...["race", "hoard"].flatMap((e) => [`${e}.inactivity_timeout`, `${e}.announce_rate_limit`])]);

export interface Setting {
  /** Its table and its name. */
  id: string;
  section: string;
  name: string;
  value: Value;
  /** A list is changed in the file. */
  fixed?: string;
  live: boolean;
  about: About;
}
export interface Cardful {
  /** Null for what this version does not know. */
  id: string | null;
  section: string;
  page: ConfigPage;
  settings: readonly Setting[];
}

const table = (file: File, section: string): File =>
  section.split(".").reduce<File>((at, part) => {
    const next = at[part];
    return next && typeof next === "object" && !Array.isArray(next) ? (next as File) : {};
  }, file);
const isLive = (section: string, name: string) => (section === "daemon" ? LIVE_DAEMON : LIVE_ENGINE).has(name);

function settingOf(section: string, name: string, held: unknown, about: About): Setting | null {
  const id = `${section}.${name}`;
  const engine = section === "race" || section === "hoard";
  const added = isLive(section, name);
  const live = added || READ_LIVE.test(id);
  const can = (added && (engine || section === "daemon")) || (engine && name === "enable_lsd");
  const value = held ?? (can ? (ABSENT[id] ?? ABSENT[name] ?? about.usual) : undefined);
  if (value === undefined || value === null) return null;
  const base = { id, section, name, live, about };
  return typeof value === "object" ? { ...base, value: "", fixed: JSON.stringify(value) } : { ...base, value: value as Value };
}

/** All that can be set, in cards. What is not known comes last, under its own name. */
export function cardsOf(file: File): Cardful[] {
  const seen = new Set<string>();
  const known = CARDS.map(({ settings, ...card }) => {
    const held = table(file, card.section);
    return {
      ...card,
      settings: Object.entries(settings).flatMap(([name, about]) => {
        seen.add(`${card.section}.${name}`);
        return settingOf(card.section, name, held[name], about) ?? [];
      }),
    };
  });
  const rest: Cardful[] = [];
  const walk = (at: File, section: string) => {
    if (NOT_HERE.test(section) || DEAD_TABLES.test(section)) return;
    const own = Object.entries(at).filter(([name, value]) => {
      const id = `${section}.${name}`;
      return !(value && typeof value === "object" && !Array.isArray(value)) && !seen.has(id) && !DEAD.has(id) && !ELSEWHERE.has(name);
    });
    const page = section.startsWith("race") ? "race" : section.startsWith("hoard") ? "hoard" : "general";
    if (own.length) rest.push({ id: null, section, page, settings: own.flatMap(([name, value]) => settingOf(section, name, value, { advanced: true }) ?? []) });
    for (const [name, value] of Object.entries(at)) if (value && typeof value === "object" && !Array.isArray(value)) walk(value as File, `${section}.${name}`);
  };
  for (const [name, value] of Object.entries(file)) if (value && typeof value === "object" && !Array.isArray(value)) walk(value as File, name);
  return [...known, ...rest].filter((c) => c.settings.length);
}

/** What its field holds. */
export function draftOf({ value, about }: Setting): Draft {
  if (typeof value !== "number") return value;
  // No unit for what stands for "no limit".
  return String(about.each && value > 0 ? Number((value / about.each).toFixed(3)) : value);
}
/** What the file gets for it. */
export function valueOf({ value, about }: Setting, draft: Draft): { value: Value } | { wrong: Wrong } {
  if (typeof value !== "number" || typeof draft === "boolean") return { value: draft };
  const text = draft.trim().replace(",", ".").replace("−", "-");
  const n = Number(text);
  if (!text || !Number.isFinite(n)) return { wrong: "number" };
  const known = about.least !== undefined;
  // "5,000" is not 5.
  if (known && !about.parts && (!Number.isInteger(n) || text.includes("."))) return { wrong: "whole" };
  if (known && n < (about.least ?? 0)) return { wrong: "low" };
  if (about.most !== undefined && n > about.most) return { wrong: "high" };
  return { value: about.each ? Math.round(n * about.each) : n };
}

// ---- What is shown, changed and saved

/** Null until it is read. */
export const file = signal<File | null>(null);
export const unread = signal(false);
export const cards = computed(() => (file.value ? cardsOf(file.value) : null));
const byId = computed(() => new Map(cards.value?.flatMap((c) => c.settings.map((s) => [s.id, s] as const))));

export async function readFile(): Promise<void> {
  try {
    file.value = await api<File>("/api/settings");
    unread.value = false;
  } catch {
    unread.value = true;
  }
}

/** What was typed and not saved. */
export const drafts = signal<Readonly<Record<string, Draft>>>({});
export function change(setting: Setting, draft: Draft | null): void {
  const { [setting.id]: _, ...rest } = drafts.value;
  drafts.value = draft === null || draft === draftOf(setting) ? rest : { ...rest, [setting.id]: draft };
}
const MARKS = ["race_drain.low_watermark_pct", "race_drain.high_watermark_pct"];
/** The drain has to stop lower than it starts. */
const marksCross = computed(() => {
  const [low = -Infinity, high = Infinity] = MARKS.map((id) => {
    const setting = byId.value.get(id);
    return setting && Number(drafts.value[id] ?? setting.value);
  });
  return low >= high;
});
/** What the file would get for what is typed. */
export function judged(setting: Setting, draft: Draft): ReturnType<typeof valueOf> {
  const now = valueOf(setting, draft);
  return "value" in now && MARKS.includes(setting.id) && marksCross.value ? { wrong: "order" } : now;
}
export const changed = computed(() =>
  Object.entries(drafts.value).flatMap(([id, draft]) => {
    const setting = byId.value.get(id);
    if (!setting) return [];
    const now = judged(setting, draft);
    return "value" in now && now.value === setting.value ? [] : [{ setting, ...now }];
  }),
);

/** Saved, and not in use before a restart. */
export const waiting = signal<readonly string[]>([]);
export const restartFor = (...ids: string[]) => void (waiting.value = [...new Set([...waiting.value, ...ids])]);
export async function saveFile(): Promise<void> {
  const sent = changed.value.flatMap((c) => ("value" in c ? [c] : []));
  const before = drafts.value;
  const changes = sent.map(({ setting: { section, name }, value }) => ({ section, key: name, value }));
  const { restart_required } = await send<{ restart_required?: boolean }>("POST", "/api/settings", { changes });
  let now = file.value ?? {};
  for (const { section, key, value } of changes) now = put(now, section.split("."), key, value);
  file.value = now;
  // What was typed since stays.
  drafts.value = Object.fromEntries(Object.entries(drafts.value).filter(([id, draft]) => !(sent.some((c) => c.setting.id === id) && draft === before[id])));
  if (restart_required) restartFor(...sent.filter((c) => !c.setting.live).map((c) => c.setting.id));
}
function put(at: File, [first, ...rest]: readonly string[], key: string, value: Value): File {
  if (first === undefined) return { ...at, [key]: value };
  return { ...at, [first]: put((at[first] ?? {}) as File, rest, key, value) };
}

/** Asked for, and not back yet. */
export const restarting = signal(false);
export async function restart(): Promise<void> {
  await send("POST", "/api/settings/restart");
  restarting.value = true;
}
/** Back to what a new install has, but for the account and what protects it. */
export async function resetFile(): Promise<string> {
  const { backup } = await send<{ backup: string }>("POST", "/api/settings/reset");
  drafts.value = {};
  await readFile();
  return backup;
}

let up = 0;
effect(() => {
  const now = status.value?.uptime;
  if (now === undefined) return;
  // It started again, for whoever asked.
  if (now < up) {
    waiting.value = [];
    restarting.value = false;
  }
  up = now;
});
