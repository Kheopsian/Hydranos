import { signal } from "@preact/signals";
import { api } from "../api/client";
import type { Engine } from "../api/types";
import { engineOf, type Selection } from "./selection";
import type { Action, Params } from "./tasks";

/** Another Hydranos, declared on the Nodes page. */
export interface Node {
  name: string;
  enabled: boolean;
  /** Its engines are left out when it has none, or does not answer. */
  health: { online: boolean; engines?: string[] };
}

/** Null until they are read. The last ones stay while they are read again. */
export const nodes = signal<readonly Node[] | null>(null);
export const nodesUnread = signal(false);

/** The daemon asks each node, which takes seconds when one is down. */
export async function readNodes(): Promise<void> {
  try {
    nodes.value = (await api<Node[]>("/api/nodes")).filter((n) => n.enabled);
    nodesUnread.value = false;
  } catch {
    nodesUnread.value = true;
  }
}

/** An engine torrents can go to. */
export interface Target {
  label: string;
  action: Action;
  params: Params;
  /** The data goes over the network. Otherwise both engines read the same files. */
  sent: boolean;
  /** The node, when the copy here is deleted once that node has it all. */
  leaves?: string;
}
export interface Targets {
  move: Target[];
  copy: Target[];
}

/** What the rows of a node start with. A node can be called "local" too. */
const labelOf = (name: string) => (name === "local" || name.startsWith("local-") ? `node.${name}` : name);

/** The node a row is on. Names can hold a hyphen: the longest one wins. */
const nodeOf = (agent: string, all: readonly Node[]) =>
  all
    .filter((n) => agent.startsWith(`${labelOf(n.name)}-`))
    .sort((a, b) => b.name.length - a.name.length)[0];

/** The engines a selection can go to, here and on the nodes. */
export function targets(now: Selection, engines: readonly Engine[], all: readonly Node[], view: string): Targets {
  const move: Target[] = [];
  const copy: Target[] = [];
  const agents = now.by === "rows" ? [...new Set([...now.rows.values()].map((r) => r.agent))] : [];
  const sources = agents.map((agent) => engineOf({ agent }));
  const here = !sources.includes(null);
  if (now.by === "filters") {
    // The list is that of a role: with one engine in it, they are all there.
    const role = engines.find((e) => e.id === view)?.role;
    if (engines.filter((e) => e.role === role).length === 1) sources.push(view);
  }
  const networks = new Set(engines.filter((e) => sources.includes(e.id)).map((e) => e.network ?? "standard"));
  const network = (e: Engine) => e.network ?? "standard";

  if (here) {
    for (const e of engines) {
      // I2P and the open internet do not share a torrent.
      if (sources.includes(e.id) || [...networks].some((n) => n !== network(e))) continue;
      const to = { label: e.id, params: { engine: e.id }, sent: false };
      move.push({ ...to, action: "move-engine" });
      copy.push({ ...to, action: "copy" });
    }
    if (networks.has("i2p")) return { move, copy };
    for (const { name, health } of all) {
      for (const engine of (health.online && health.engines) || []) {
        const to = { label: `${labelOf(name)}-${engine}`, action: "handoff", sent: true } as const;
        move.push({ ...to, params: { node: name, engine, then: "remove" }, leaves: name });
        copy.push({ ...to, params: { node: name, engine, then: "keep" } });
      }
    }
    return { move, copy };
  }

  // From another node, one engine of it at a time: the daemon is told which.
  const [agent = ""] = agents.length === 1 ? agents : [];
  const node = nodeOf(agent, all);
  if (!node) return { move, copy };
  const from = agent.slice(labelOf(node.name).length + 1);
  for (const engine of node.health.engines ?? []) {
    if (engine === from) continue;
    const label = `${labelOf(node.name)}-${engine}`;
    move.push({ label, action: "node-move", params: { node: node.name, engine }, sent: false });
  }
  for (const e of engines) {
    if (network(e) === "i2p") continue;
    copy.push({
      label: e.id,
      action: "node-fetch",
      params: { node: node.name, from_engine: from, engine: e.id },
      sent: true,
    });
  }
  return { move, copy };
}

/** With one engine and no node, there is nothing to choose. */
export const elsewhere = (engines: readonly Engine[]) => engines.length > 1 || !!nodes.value?.length;
