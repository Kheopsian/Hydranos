import { signal } from "@preact/signals";
import { api } from "../api/client";
import type { Key } from "../i18n";

/** Who opens the port of an engine to the outside, as `/api/port-forward` says it. */
export interface Forward {
  by: "upnp" | "natpmp" | "wireguard" | "gluetun" | "none" | "off" | "pending";
  external_port?: number;
  udp?: boolean;
  pending?: boolean;
  refused?: string;
  error?: string;
}
/** Whether peers can come to an engine. Only one that did proves it. */
export interface Inbound {
  engine: string;
  listening: boolean;
  inbound_peers: number;
  forward: Forward;
}
/** The address an engine is seen with. */
export interface Exit {
  engine: string;
  local: boolean;
  exit_ip?: string;
  exit_ip_v6?: string;
  exit_probe?: string;
  state: string;
}

export const inbound = signal<ReadonlyMap<string, Inbound>>(new Map());
export const exits = signal<ReadonlyMap<string, Exit>>(new Map());
export const reachUnread = signal(false);

export async function readReach(): Promise<void> {
  try {
    const { engines } = await api<{ engines: Inbound[] }>("/api/port-forward");
    inbound.value = new Map(engines.map((e) => [e.engine, e]));
    reachUnread.value = false;
  } catch {
    reachUnread.value = true;
  }
}

/** `again`: ask the outside now, rather than take what was last measured. */
export async function readExits(again = false): Promise<void> {
  const { engines } = await api<{ engines: Exit[] }>(`/api/network/engines${again ? "?refresh=1" : ""}`);
  exits.value = new Map(engines.filter((e) => e.local).map((e) => [e.engine, e]));
}

/** What is said of its port. */
export function forwardWords({ by, external_port, udp, pending, refused, error }: Forward): [Key, Record<string, string>] {
  const port = String(external_port);
  switch (by) {
    case "upnp":
    case "natpmp":
      return [udp ? "reach.router" : "reach.router_tcp", { port, method: by === "upnp" ? "UPnP" : "NAT-PMP" }];
    case "off":
      return ["reach.router_off", {}];
    case "pending":
      return ["reach.router_waiting", {}];
  }
  // The daemon can keep the error of a renewal after the next one worked.
  if (external_port && !pending) return ["reach.vpn", { port }];
  const reason = refused || error;
  return reason ? ["reach.not_opened", { reason }] : ["reach.vpn_waiting", {}];
}

/** Its addresses, or why there is none. */
export function exitWords({ exit_ip, exit_ip_v6, exit_probe, state }: Exit): string[] | Key {
  const found = [exit_ip, exit_ip_v6].filter((ip): ip is string => !!ip);
  if (found.length) return found;
  return exit_probe === "off" ? "reach.exit_off" : state === "bad" ? "reach.exit_none" : "reach.exit_waiting";
}
