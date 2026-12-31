import { signal } from "@preact/signals";
import { api, send } from "../api/client";
import type { Key } from "../i18n";
import { restartFor } from "./config";
import { configPart, type Form, newest } from "./config-part";
import { isPort, listOf, networkPart, readNetwork } from "./network";

/** /api/network/egress: what is kept from leaving by the default route, and where the requests of Hydranos itself go. */
export interface Egress {
  mode: string;
  armed: boolean;
  /** Null follows the way the engines leave. */
  kill_switch: boolean | null;
  /** auto, direct, proxy or engine:<id> */
  egress: string;
  daemon: {
    via_kind: string;
    via_engine: string | null;
    socks5_host: string;
    socks5_port: number;
    socks5_user: string;
    socks5_pass: string;
    bind_interface: string;
    bypass: readonly string[];
    /** Why they are refused. */
    error: string;
  };
  engines: readonly { engine: string; allow_direct: boolean }[];
  not_covered: readonly string[];
}

export function egressForm({ kill_switch, egress, daemon, engines }: Egress): Form {
  return {
    kill: kill_switch === null ? "auto" : kill_switch ? "on" : "off",
    egress,
    socks5_host: daemon.socks5_host,
    socks5_port: String(daemon.socks5_port || ""),
    socks5_user: daemon.socks5_user,
    socks5_pass: daemon.socks5_pass,
    bind_interface: daemon.bind_interface,
    bypass: daemon.bypass.join(", "),
    ...Object.fromEntries(engines.map((e) => [`direct:${e.engine}`, e.allow_direct])),
  };
}
const PROXY: ReadonlySet<string> = new Set(["socks5_host", "socks5_port", "socks5_user", "socks5_pass"]);

/** Only what was changed: the daemon keeps the rest as its file has it. */
export function egressBody(form: Form, changed: readonly string[]): Record<string, unknown> {
  const body: Record<string, unknown> = {};
  const direct = changed.filter((f) => f.startsWith("direct:"));
  if (direct.length) body.allow_direct = Object.fromEntries(direct.map((f) => [f.slice("direct:".length), form[f]]));
  if (changed.includes("kill")) body.kill_switch = form.kill === "auto" ? null : form.kill === "on";
  if (changed.includes("egress")) body.egress = form.egress;
  if (changed.includes("bind_interface")) body.bind_interface = form.bind_interface;
  if (changed.includes("bypass")) body.bypass = listOf(String(form.bypass));
  // They are written together.
  if (changed.some((f) => PROXY.has(f))) {
    for (const f of PROXY) body[f] = form[f];
    body.socks5_port = Number(form.socks5_port);
  }
  return body;
}

export function egressWrong(form: Form): ReadonlyMap<string, Key> {
  const wrong = new Map<string, Key>();
  if (form.egress !== "proxy") return wrong;
  if (!String(form.socks5_host).trim()) wrong.set("socks5_host", "net.wrong_host");
  if (!isPort(String(form.socks5_port).trim())) wrong.set("socks5_port", "net.wrong_port");
  return wrong;
}

/** Whether an engine with nothing else to leave by is held, with the choices as they are. */
export const armedBy = ({ kill }: Form, mode: string) => kill === "on" || (kill === "auto" && mode !== "direct");
/** WireGuard asks it with the tunnel of each engine, and Gluetun is the default route. */
export const asksDirect = (mode: string) => mode !== "wireguard" && mode !== "gluetun";

/** Null until read. */
export const egress = signal<Egress | null>(null);
const last = newest();
export const readEgress = () => last(api<Egress>("/api/network/egress"), (now) => void (egress.value = now));

export const egressPart = configPart({
  id: "egress",
  saved: () => (egress.value ? egressForm(egress.value) : {}),
  // What is not on screen is not saved: a choice made for another mode would let an engine out.
  counts: (field, form) =>
    field.startsWith("direct:")
      ? asksDirect(String(networkPart.form.value.mode))
      : field === "bind_interface"
        ? !String(form.egress).startsWith("engine:")
        : !PROXY.has(field) || form.egress === "proxy",
  // Where the requests go changes at once. Which engines are held is settled when they start.
  later: (field) => field === "kill" || field.startsWith("direct:"),
  wrongIn: egressWrong,
  save: async (form, changed) => {
    const now = await send<Egress & { restart_required?: boolean }>("POST", "/api/network/egress", egressBody(form, changed));
    egress.value = now;
    if (now.restart_required) restartFor("egress");
    // It has the state of each engine too. The next reading brings it if this one fails.
    await readNetwork().catch(() => {});
  },
});
