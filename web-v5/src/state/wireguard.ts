import { signal } from "@preact/signals";
import { api, send } from "../api/client";
import type { Key } from "../i18n";
import { restartFor } from "./config";
import { configPart, type Form, newest } from "./config-part";
import { isPort, networkPart, readNetwork } from "./network";

/** How an engine gets the port peers reach it by: asked for by itself, typed from the site of the provider, or none. */
type Port = "natpmp" | "manual" | "none";
/** What `wg` says now of the tunnel of an engine. */
export interface Tunnel {
  engine: string;
  config_file: string;
  /** Made when the engines started. */
  created: boolean;
  present: boolean;
  /** The server answered not long ago. */
  up: boolean;
  handshake_age_seconds: number | null;
  endpoint: string;
  forwarded_port: number;
  /** What it does without. */
  degraded: string | null;
  last_error: string | null;
  /** Names of trackers are asked for outside of it. */
  dns_leak: boolean;
}
/** /api/network/wireguard. The files are never sent back: they hold a private key. */
export interface WireGuard {
  configs: readonly { name: string; address?: string; endpoint?: string; error?: string }[];
  engines: Readonly<Record<string, { assignment: "tunnel" | "direct" | "none"; config_file: string; provider: string; manual_port: number; port_forward: string }>>;
  providers: readonly { ID: string; Label: string; PortForward: Port }[];
  tunnels: readonly Tunnel[] | null;
}

/** A way out is "file:<name>", "direct" or, for none, "". */
export const FILE = "file:";
export function wireguardForm({ engines, providers }: Pick<WireGuard, "engines" | "providers">): Form {
  return Object.fromEntries(
    Object.entries(engines).flatMap(([id, e]) => [
      [`way:${id}`, e.assignment === "tunnel" ? FILE + e.config_file : e.assignment === "direct" ? "direct" : ""],
      [`provider:${id}`, e.provider || (providers[0]?.ID ?? "")],
      [`given:${id}`, String(e.manual_port || "")],
    ]),
  );
}
const fileOf = (form: Form, id: string) => {
  const way = String(form[`way:${id}`] ?? "");
  return way.startsWith(FILE) ? way.slice(FILE.length) : "";
};

/** Null until read. */
export const wireguard = signal<WireGuard | null>(null);
const last = newest();
export const readWireguard = () => last(api<WireGuard>("/api/network/wireguard"), (now) => void (wireguard.value = now));

/** What the file says of the port, for as long as the provider stays the same. */
const saidOf = (form: Form, id: string, { engines }: WireGuard) => {
  const was = engines[id];
  return was && was.provider === form[`provider:${id}`] ? was.port_forward : "";
};
/** How this engine gets its port. Null when it leaves by no tunnel. */
export function portBy(form: Form, id: string, now: WireGuard): Port | null {
  if (!fileOf(form, id)) return null;
  const said = saidOf(form, id, now).toLowerCase();
  if (said) return said === "off" ? "none" : (said as Port);
  return now.providers.find((p) => p.ID === form[`provider:${id}`])?.PortForward ?? "none";
}

export function wireguardWrong(form: Form, now: WireGuard): ReadonlyMap<string, Key> {
  const wrong = new Map<string, Key>();
  const taken = new Set<string>();
  for (const id of Object.keys(now.engines)) {
    const file = fileOf(form, id);
    if (!file) continue;
    if (!now.configs.some((c) => c.name === file && !c.error)) wrong.set(`way:${id}`, "wg.wrong_file");
    // One address and one port for two engines: the server would take them for one.
    else if (taken.has(file)) wrong.set(`way:${id}`, "wg.wrong_twice");
    taken.add(file);
    const port = String(form[`given:${id}`]).trim();
    if (port && portBy(form, id, now) === "manual" && !isPort(port)) wrong.set(`given:${id}`, "net.wrong_port");
  }
  return wrong;
}

export const wireguardBody = (form: Form, now: WireGuard) => ({
  engines: Object.keys(now.engines).map((id) => {
    const file = fileOf(form, id);
    return {
      engine_id: id,
      assignment: file ? "tunnel" : form[`way:${id}`] === "direct" ? "direct" : "none",
      config_file: file,
      provider: form[`provider:${id}`],
      manual_port: portBy(form, id, now) === "manual" ? Number(form[`given:${id}`]) : 0,
      port_forward: saidOf(form, id, now),
    };
  }),
});

export const wireguardPart = configPart({
  id: "wireguard",
  saved: () => (wireguard.value ? wireguardForm(wireguard.value) : {}),
  counts: (field, form) => {
    if (networkPart.form.value.mode !== "wireguard" || !wireguard.value) return false;
    const id = field.slice(field.indexOf(":") + 1);
    const by = portBy(form, id, wireguard.value);
    return field.startsWith("way:") || (field.startsWith("given:") ? by === "manual" : by !== null);
  },
  later: () => true,
  wrongIn: (form) => (wireguard.value ? wireguardWrong(form, wireguard.value) : new Map()),
  save: async (form) => {
    const now = wireguard.value;
    if (!now) return;
    const { restart_required } = await send<{ restart_required: boolean }>("POST", "/api/network/wireguard/engines", wireguardBody(form, now));
    if (restart_required) restartFor("wireguard");
    await Promise.all([readWireguard(), readNetwork()]).catch(() => {
      // Saved, but what was read before is not true any more.
      wireguard.value = null;
    });
  },
});

/** The engines a file is given to. */
export const usersOf = (name: string) =>
  Object.entries(wireguard.value?.engines ?? {})
    .filter(([, e]) => e.assignment === "tunnel" && e.config_file === name)
    .map(([id]) => id);
export async function addFile(file: File): Promise<void> {
  const body = new FormData();
  body.append("file", file);
  await api("/api/network/wireguard/configs", { method: "POST", body });
  // Its tunnel goes on with the file of before.
  if (usersOf(file.name).length) restartFor("wireguard");
  await readWireguard();
}
export async function removeFile(name: string): Promise<void> {
  await send("DELETE", `/api/network/wireguard/configs/${encodeURIComponent(name)}`);
  await readWireguard();
}
