import { expect, test } from "vitest";
import type { Engine } from "../src/api/types";
import type { Picked, Selection } from "../src/state/selection";
import { type Node, targets } from "../src/state/send";

const engine = (id: string, role: string, network: "standard" | "i2p" = "standard") =>
  ({ id, role, network }) as unknown as Engine;
const ENGINES = [engine("race", "race"), engine("hoard", "hoard"), engine("vpn2", "hoard"), engine("dark", "hoard", "i2p")];
const node = (name: string, engines?: string[]): Node => ({ name, enabled: true, health: { online: !!engines, engines } });
const NODES = [node("nas", ["hoard"]), node("nas-2", ["race", "hoard"]), node("off")];

const rows = (...agents: string[]): Selection => ({
  by: "rows",
  rows: new Map(agents.map((agent, i) => [`${agent} ${i}`, { agent, hash: String(i) } as Picked])),
});
const all: Selection = { by: "filters", filters: [], matched: 9, except: new Map() };
const go = (now: Selection, engines = ENGINES) => {
  const { move, copy } = targets(now, engines, NODES, "hoard");
  return { move: move.map((x) => x.label), copy: copy.map((x) => x.label) };
};

test("one from here goes to the other engines and to the nodes that answer", () => {
  const there = ["race", "vpn2", "nas-hoard", "nas-2-race", "nas-2-hoard"];
  expect(go(rows("local-hoard"))).toEqual({ move: there, copy: there });
  const { move, copy } = targets(rows("local-hoard"), ENGINES, NODES, "hoard");
  expect(move[0]).toMatchObject({ action: "move-engine", params: { engine: "race" }, sent: false });
  expect(move[0]?.leaves).toBeUndefined();
  // Only this one deletes something.
  expect(move[2]).toMatchObject({ action: "handoff", params: { node: "nas", engine: "hoard", then: "remove" }, leaves: "nas" });
  expect(copy[2]).toMatchObject({ params: { then: "keep" } });
  expect(copy[2]?.leaves).toBeUndefined();
});

test("a torrent stays on its network", () => {
  expect(go(rows("local-dark"))).toEqual({ move: [], copy: [] });
});

test("one from a node moves there, or is brought here", () => {
  expect(go(rows("nas-2-hoard"))).toEqual({ move: ["nas-2-race"], copy: ["race", "hoard", "vpn2"] });
  const { copy } = targets(rows("nas-2-hoard"), ENGINES, NODES, "hoard");
  expect(copy[0]).toMatchObject({ action: "node-fetch", params: { node: "nas-2", from_engine: "hoard", engine: "race" } });
});

test("a node called local is not this one", () => {
  const { move } = targets(rows("node.local-hoard"), ENGINES, [node("local", ["race", "hoard"])], "hoard");
  expect(move).toMatchObject([{ label: "node.local-race", params: { node: "local", engine: "race" } }]);
});

test("several places at once have nowhere in common", () => {
  expect(go(rows("local-hoard", "nas-hoard"))).toEqual({ move: [], copy: [] });
});

test("of a whole list, the engine is only known when it is the only one", () => {
  expect(go(all).move).toContain("hoard");
  expect(go(all, ENGINES.slice(0, 2)).move).not.toContain("hoard");
});
