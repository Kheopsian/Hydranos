import { computed, signal } from "@preact/signals";
import { api, send } from "../api/client";
import type { Key } from "../i18n";
import { restartFor, waiting } from "./config";
import { configPart, type Form, newest } from "./config-part";

/** How the engines leave. The daemon keeps the settings of one, and takes those of the others out of its file. */
export const MODES = ["direct", "wireguard", "gluetun", "socks5", "proxy_v2"] as const;
export type Mode = (typeof MODES)[number];
type Fields = Readonly<Record<string, string | number | boolean | readonly string[] | null>>;
export interface Verdict {
  engine: string;
  /** Uncovered: by the default route, and nothing stops it. */
  state: "covered" | "direct" | "blocked" | "uncovered";
  blocked: boolean;
  /** In the words of the daemon: how it leaves, or why it does not, and what that lets through. */
  how: string;
  gaps: readonly string[];
  /** What the running engine does. Null when it does not run. */
  blocked_now: boolean | null;
}
/** /api/network/mode */
export interface Network {
  mode: Mode;
  fields: Fields;
  env_overrides: readonly { name: string; value: string }[] | null;
  /** Never chosen: the engines of an install with torrents stay off the network until it is. */
  mode_unconfirmed: boolean;
  warnings: readonly string[] | null;
  extra_engines: readonly { id: string; role: string; bind_interface: string; listen_port: number }[];
  wireguard: { supported: boolean; reason: string | null };
  bind_interface: { supported: boolean; reason: string | null };
  kill_switch: { armed: boolean; engines: readonly Verdict[] };
}

const SOCKS = ["socks5_host", "socks5_port", "socks5_user", "socks5_pass", "announce_proxy", "announce_ip"];
/** What each mode has of its own. Ports, interfaces and IPv6 are of all. */
const OWN: Readonly<Record<Mode, readonly string[]>> = {
  direct: [],
  wireguard: [],
  gluetun: ["gluetun_port_forward", "gluetun_url", "gluetun_api_key", "gluetun_port_engine"],
  socks5: SOCKS,
  proxy_v2: [...SOCKS, "race_proxy_v2_port", "hoard_proxy_v2_port", "proxy_v2_listen_addr", "proxy_v2_trusted_sources", "trusted_proxies"],
};
const NUMBERS: ReadonlySet<string> = new Set(["socks5_port", "race_proxy_v2_port", "hoard_proxy_v2_port"]);
const LISTS: ReadonlySet<string> = new Set(["proxy_v2_trusted_sources", "trusted_proxies"]);

export const enginesOf = ({ extra_engines }: Network) => ["race", "hoard", ...extra_engines.map((e) => e.id)];

/** The fields of an engine are "port:race" and "interface:race". */
export function formOf({ mode, fields, extra_engines }: Network): Form {
  const form: Record<string, string | boolean> = { mode, enable_ipv6: fields.enable_ipv6 === true };
  for (const id of ["race", "hoard"]) {
    form[`port:${id}`] = String(fields[`${id}_listen_port`] || "");
    form[`interface:${id}`] = String(fields[`${id}_bind_interface`] ?? "");
  }
  for (const e of extra_engines) {
    form[`port:${e.id}`] = String(e.listen_port || "");
    form[`interface:${e.id}`] = e.bind_interface ?? "";
  }
  for (const name of [...OWN.gluetun, ...OWN.proxy_v2]) {
    const value = fields[name];
    form[name] = typeof value === "boolean" ? value : Array.isArray(value) ? value.join(", ") : NUMBERS.has(name) ? String(value || "") : String(value ?? "");
  }
  return form;
}

/** Whether a field says anything in the mode that is chosen. */
const counts = (id: string, mode: Mode) => id.includes(":") || id === "mode" || id === "enable_ipv6" || OWN[mode].includes(id);
const modeOf = (form: Form) => form.mode as Mode;

/** Between commas, spaces or lines. */
export const listOf = (text: string) => text.split(/[\s,]+/).filter(Boolean);
export const isPort = (text: string) => /^\d+$/.test(text) && Number(text) >= 1 && Number(text) <= 65_535;

export function wrongIn(form: Form, engines: readonly string[]): ReadonlyMap<string, Key> {
  const wrong = new Map<string, Key>();
  const mode = modeOf(form);
  const taken = new Set<number>();
  const port = (id: string, needed: boolean) => {
    const text = String(form[id]).trim();
    if (!text && !needed) return;
    if (!isPort(text)) wrong.set(id, "net.wrong_port");
    else if (taken.has(Number(text))) wrong.set(id, "net.wrong_twice");
    taken.add(Number(text));
  };
  for (const id of engines) port(`port:${id}`, true);
  if (mode === "socks5" || mode === "proxy_v2") {
    const at = String(form.socks5_port).trim();
    if (at && !isPort(at)) wrong.set("socks5_port", "net.wrong_port");
  }
  if (mode === "socks5" && !String(form.socks5_host).trim()) wrong.set("socks5_host", "net.wrong_host");
  if (mode === "proxy_v2") {
    port("race_proxy_v2_port", false);
    port("hoard_proxy_v2_port", false);
    if (!String(form.race_proxy_v2_port).trim() && !String(form.hoard_proxy_v2_port).trim()) wrong.set("race_proxy_v2_port", "net.wrong_relay");
  }
  return wrong;
}
/** What the daemon is sent: what the mode has of its own, and nothing of the others. */
export function bodyOf(form: Form, was: Network): Record<string, unknown> {
  const mode = modeOf(form);
  const before = formOf(was);
  // Where the system cannot keep an engine to one, naming one is refused. What the file has holds the engine off the network, so only a choice takes it out.
  const sendsInterface = (id: string) => (was.bind_interface.supported ? form[`interface:${id}`] !== UNREADABLE : form[`interface:${id}`] === "" && before[`interface:${id}`] !== "");
  const fields: Record<string, unknown> = { enable_ipv6: form.enable_ipv6 };
  for (const id of ["race", "hoard"]) {
    fields[`${id}_listen_port`] = Number(form[`port:${id}`]);
    if (sendsInterface(id)) fields[`${id}_bind_interface`] = form[`interface:${id}`];
  }
  for (const name of OWN[mode]) {
    const value = form[name] as string | boolean;
    // Not sent, the file keeps "nobody" apart from "not said".
    if (name === "trusted_proxies" && value === before[name]) continue;
    fields[name] = typeof value === "boolean" ? value : LISTS.has(name) ? listOf(value) : NUMBERS.has(name) ? Number(value) : value.trim();
  }
  const extra_engines = was.extra_engines.map(({ id, role }) => ({
    id,
    role,
    listen_port: Number(form[`port:${id}`]),
    ...(sendsInterface(id) && { bind_interface: form[`interface:${id}`] }),
  }));
  return { mode, fields, extra_engines };
}
/** Stands for a way out the daemon cannot read in its file. */
export const UNREADABLE = "unreadable/key";

/** Null until read. */
export const network = signal<Network | null>(null);
export const interfaces = signal<readonly string[]>([]);
const last = newest();
export async function readNetwork(): Promise<void> {
  await last(Promise.all([api<Network>("/api/network/mode"), api<{ interfaces: { name: string }[] | null }>("/api/network/interfaces")]), ([now, up]) => {
    network.value = now;
    interfaces.value = (up.interfaces ?? []).map((i) => i.name);
  });
}
/** What the last save had to say, which no reading repeats. */
const told = signal<readonly string[]>([]);
export const warnings = computed(() => [...new Set([...(network.value?.warnings ?? []), ...(waiting.value.includes("network") ? told.value : [])])]);

export const networkPart = configPart({
  id: "network",
  saved: () => (network.value ? formOf(network.value) : {}),
  counts: (field, form) => counts(field, modeOf(form)),
  // The daemon moves a listening port at once, and nothing else.
  later: (field) => !field.startsWith("port:"),
  wrongIn: (form) => wrongIn(form, network.value ? enginesOf(network.value) : []),
  save: async (form) => {
    const was = network.value;
    if (!was) return;
    const { restart_required, warnings } = await send<{ restart_required: boolean; warnings?: readonly string[] }>("POST", "/api/network/mode", bodyOf(form, was));
    told.value = warnings ?? [];
    if (restart_required) restartFor("network");
    await readNetwork().catch(() => {
      // It is saved. What was read before is not true any more, and asking again is all there is to do.
      network.value = null;
    });
  },
});

/** One line of what was measured, in the words of the daemon. */
export interface Checked {
  id: string;
  label: string;
  status: "ok" | "warn" | "fail";
  detail: string;
}
export const checkNetwork = async () => (await send<{ results: Checked[] }>("POST", "/api/network/check", {})).results;
