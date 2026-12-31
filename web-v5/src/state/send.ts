import { signal } from "@preact/signals";
import { api } from "../api/client";
import type { Engine, Role } from "../api/types";
import { engineOf, type Selection } from "./selection";
import type { Action, Params } from "./tasks";
import { mask } from "./private";

/** Another Hydranos, declared on the Nodes page. */
export interface Node {
  name: string;
  url: string;
  enabled: boolean;
  /** Of the only certificate it is taken with, "" when any that is known will do. */
  fingerprint: string;
  /** Its engines are left out when it has none, or does not answer. */
  health: { online: boolean; engines?: string[]; version?: string; torrents?: number; error?: string };
}

/** Null until they are read. The last ones stay while they are read again. */
export const nodes = signal<readonly Node[] | null>(null);
export const nodesUnread = signal(false);

let reading: Promise<void> | null = null;
/** What a read under way will tell is from before a change. */
let late = false;
/** The daemon asks each node, which takes seconds when one is down: one read serves all who ask. */
export function readNodes(): Promise<void> {
  reading ??= api<Node[]>("/api/nodes")
    .then(
      (all) => {
        if (!late) nodes.value = all;
        nodesUnread.value = false;
      },
      () => void (nodesUnread.value = true),
    )
    .finally(() => {
      reading = null;
      late = false;
    });
  return reading;
}
/** A read that starts after now, for what has just changed. */
export function readNodesAgain(): Promise<void> {
  if (!reading) return readNodes();
  late = true;
  return reading.then(readNodes);
}

/** With one engine and no node, there is nothing to choose. */
export const elsewhere = (engines: readonly Engine[]) =>
  engines.length > 1 || nodesUnread.value || !!nodes.value?.some((n) => n.enabled);

/**
 * What going there means. Engines of one instance read the same files; to and
 * from a node the data goes over the network. A copy that leaves is deleted here
 * once the node has it all.
 */
export type Kind = "move" | "copy" | "leave" | "send" | "bring";
/** An engine torrents can go to. */
export interface Target {
  kind: Kind;
  label: string;
  action: Action;
  params: Params;
}

/** What the rows of a node start with. A node can be called "local" too. */
const labelOf = (name: string) => (name === "local" || name.startsWith("local-") ? `node.${name}` : name);

/** The node a row is on. Names can hold a hyphen: the longest one wins. */
const nodeOf = (agent: string, all: readonly Node[]) =>
  all
    .filter((n) => agent.startsWith(`${labelOf(n.name)}-`))
    .sort((a, b) => b.name.length - a.name.length)[0];

const networkOf = (e: Engine) => e.network ?? "standard";
const enginesOf = (n: Node) => (n.enabled && n.health.online && n.health.engines) || [];

/** From this instance to its other engines, and to the nodes. */
function fromHere(now: Selection, engines: readonly Engine[], all: readonly Node[], view: Role): Target[] {
  const rows = now.by === "rows";
  // A list by filters is that of a role, and does not say which engine has what.
  const role = engines.find((e) => e.id === view)?.role;
  const sources = rows
    ? engines.filter((e) => [...now.rows.values()].some((r) => engineOf(r) === e.id))
    : engines.filter((e) => e.role === role);
  // I2P and the open internet do not share a torrent.
  const fits = (network: string) =>
    rows ? sources.every((e) => networkOf(e) === network) : sources.some((e) => networkOf(e) === network);
  const there = engines.filter((e) => fits(networkOf(e)) && !(sources.includes(e) && (rows || sources.length === 1)));
  const far = fits("standard") ? all.flatMap((n) => enginesOf(n).map((engine) => ({ node: n.name, engine }))) : [];
  return [
    ...there.map(({ id }) => ({ kind: "move", label: id, action: "move-engine", params: { engine: id } }) as const),
    ...there.map(({ id }) => ({ kind: "copy", label: id, action: "copy", params: { engine: id } }) as const),
    ...far.map((to) => ({ kind: "leave", label: onNode(to), action: "handoff", params: { ...to, then: "remove" } }) as const),
    ...far.map((to) => ({ kind: "send", label: onNode(to), action: "handoff", params: { ...to, then: "keep" } }) as const),
  ];
}
/** Not with a hyphen: "a-b" and "c" would read as "a" and "b-c". */
const onNode = ({ node, engine }: { node: string; engine: string }) => `${node}: ${engine}`;
/** The label of a target, as it is drawn. An engine here can take from a node, which its label does not name. */
export function drawn({ label, params }: Pick<Target, "label" | "params">): string {
  const node = String(params.node ?? "");
  const engine = String(params.engine ?? "");
  return node && label === onNode({ node, engine }) ? onNode({ node: mask.node(node), engine }) : label;
}

/** From a node to its other engines, or to this instance. */
function fromNode(agent: string, engines: readonly Engine[], all: readonly Node[]): Target[] {
  const node = nodeOf(agent, all);
  if (!node || !enginesOf(node).length) return [];
  const { name } = node;
  const from = agent.slice(labelOf(name).length + 1);
  return [
    ...enginesOf(node)
      .filter((engine) => engine !== from)
      .map(
        (engine) =>
          ({ kind: "move", label: onNode({ node: name, engine }), action: "node-move", params: { node: name, engine } }) as const,
      ),
    ...engines
      .filter((e) => networkOf(e) === "standard")
      .map(
        ({ id }) =>
          ({ kind: "bring", label: id, action: "node-fetch", params: { node: name, from_engine: from, engine: id } }) as const,
      ),
  ];
}

/** The engines a selection can go to, here and on the nodes. */
export function targets(now: Selection, engines: readonly Engine[], all: readonly Node[], view: Role): Target[] {
  const agents = now.by === "rows" ? [...new Set([...now.rows.values()].map((r) => r.agent))] : [];
  if (agents.every((agent) => engineOf({ agent }) !== null)) return fromHere(now, engines, all, view);
  // The daemon is told the engine of the node to take from: one at a time.
  const [agent = ""] = agents;
  return agents.length === 1 ? fromNode(agent, engines, all) : [];
}
