import { beforeEach, expect, test, vi } from "vitest";
import type { Engine } from "../src/api/types";
import type { Picked, Selection } from "../src/state/selection";

let answer: () => Promise<unknown>;
vi.mock("../src/api/client", () => ({ api: () => answer(), ApiError: class extends Error {} }));
const { drawn, elsewhere, nodes, nodesUnread, readNodes, targets } = await import("../src/state/send");
const { receive } = await import("../src/state/settings");
type Node = NonNullable<typeof nodes.value>[number];

const engine = (id: string, role: string, network: "standard" | "i2p" = "standard") =>
  ({ id, role, network }) as unknown as Engine;
const ENGINES = [engine("race", "race"), engine("hoard", "hoard"), engine("vpn2", "hoard"), engine("dark", "race", "i2p")];
const node = (name: string, engines?: string[], enabled = true): Node => ({
  name,
  url: `https://${name}.example`,
  fingerprint: "",
  enabled,
  health: { online: !!engines, engines },
});
const NODES = [node("nas", ["hoard", "2-hoard"]), node("nas-2", ["race", "hoard"]), node("off")];

const rows = (...agents: string[]): Selection => ({
  by: "rows",
  rows: new Map(agents.map((agent, i) => [`${agent} ${i}`, { agent, hash: String(i) } as Picked])),
});
const all: Selection = { by: "filters", filters: [], matched: 9, except: new Map() };
const go = (now: Selection, engines = ENGINES, some = NODES) => {
  const out: Record<string, string[]> = {};
  for (const { kind, label } of targets(now, engines, some, "hoard")) (out[kind] ??= []).push(label);
  return out;
};
beforeEach(() => {
  nodes.value = null;
  nodesUnread.value = false;
});

test("one from here goes to the other engines and to the nodes that answer", () => {
  const near = ["race", "vpn2"];
  const far = ["nas: hoard", "nas: 2-hoard", "nas-2: race", "nas-2: hoard"];
  expect(go(rows("local-hoard"))).toEqual({ move: near, copy: near, leave: far, send: far });
  const some = targets(rows("local-hoard"), ENGINES, NODES, "hoard");
  // Only the one that is asked about ends with files deleted.
  const removes = some.filter((x) => x.params.then === "remove");
  expect(removes.length).toBe(4);
  expect(removes.every((x) => x.kind === "leave" && x.action === "handoff" && x.params.node)).toBe(true);
});

test("a torrent stays on its network", () => {
  expect(go(rows("local-dark"))).toEqual({});
  expect(go(all).move).toEqual(["race", "hoard", "vpn2"]);
});

test("one from a node moves there, or is brought here", () => {
  expect(go(rows("nas-2-race"))).toEqual({ move: ["nas-2: hoard"], bring: ["race", "hoard", "vpn2"] });
  const bring = targets(rows("nas-2-race"), ENGINES, NODES, "hoard").find((x) => x.kind === "bring");
  expect(bring).toMatchObject({ action: "node-fetch", params: { node: "nas-2", from_engine: "race", engine: "race" } });
  expect(go(rows("off-hoard"))).toEqual({});
});

test("a node that is off is still known by its name, not taken for another", () => {
  expect(go(rows("nas-2-race"), ENGINES, [node("nas", ["hoard"]), node("nas-2", ["race"], false)])).toEqual({});
});

test("a node called local is not this one", () => {
  const some = targets(rows("node.local-hoard"), ENGINES, [node("local", ["race", "hoard"])], "hoard");
  expect(some[0]).toMatchObject({ label: "local: race", params: { node: "local", engine: "race" } });
});

test("several places at once have nowhere in common", () => {
  expect(go(rows("local-hoard", "nas-hoard"))).toEqual({});
});

test("of a whole list, the engine is only known when it is the only one", () => {
  expect(go(all).move).toContain("hoard");
  expect(go(all, ENGINES.slice(0, 2)).move).toEqual(["race"]);
});

test("the nodes are read once for all who ask, and a failure can be seen", async () => {
  const asked = vi.fn(async () => [node("nas", ["hoard"])]);
  answer = asked;
  await Promise.all([readNodes(), readNodes()]);
  expect(asked).toHaveBeenCalledOnce();
  expect(elsewhere([])).toBe(true);
  nodes.value = null;
  expect(elsewhere([])).toBe(false);
  answer = async () => {
    throw new Error("down");
  };
  await readNodes();
  expect(elsewhere([])).toBe(true);
});

test("a target is drawn by its label, and in private mode without the name of a node", () => {
  const labels = (now: Selection) => targets(now, ENGINES, NODES, "hoard").map((x) => [x.kind, drawn(x)].join(" "));
  expect(labels(rows("nas-2-race"))).toEqual(["move nas-2: hoard", "bring race", "bring hoard", "bring vpn2"]);
  receive({ private_mode: true });
  const seen = labels(rows("nas-2-race"));
  expect(seen).toContain("bring race");
  expect(seen.join()).not.toContain("nas");
  receive({});
});
