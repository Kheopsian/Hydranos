import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { Engine } from "../src/api/types";
import { addEngine, type EngineDraft, forgetWaiting, isOlder, type Node, nodeDraft, NodeTaken, problemOf, removeEngine, rotateKey, saveNode, stillWaiting, waiting, wrongEngine, wrongNode } from "../src/state/nodes";

const PIN = "ab".repeat(32);
const node: Node = { name: "nas", url: "https://10.0.0.2:8199", enabled: true, fingerprint: PIN, health: { online: true } };
const engine = (id: string, listen_port: number) => ({ id, listen_port }) as Engine;

let sent: [string, string, unknown][];
let answer: (path: string, method: string) => [number, unknown];
beforeEach(() => {
  sent = [];
  waiting.value = { added: [], removed: [], at: 0 };
  answer = () => [200, [node]];
  for (const store of ["localStorage", "sessionStorage"]) vi.stubGlobal(store, { getItem: () => null });
  vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
    const method = init?.method ?? "GET";
    if (method !== "GET") sent.push([method, url, init?.body ? JSON.parse(String(init.body)) : undefined]);
    const [status, body] = answer(url, method);
    return new Response(JSON.stringify(body), { status });
  });
});
afterEach(() => vi.unstubAllGlobals());

test("what the daemon would refuse of a node is told before", () => {
  const good = { name: "de", url: "http://10.0.0.3:8199", key: "k", fingerprint: "" };
  const wrong = (part: object, was: Node | null = null) => wrongNode({ ...good, ...part }, was);
  expect(wrong({})).toBeNull();
  for (const name of [" ", "a/b", ".."]) expect(wrong({ name })).toBe("name");
  for (const url of ["", "10.0.0.3:8199", "nas:8199", "ftp://nas"]) expect(wrong({ url })).toBe("url");
  for (const url of ["http://localhost:8199", "https://127.0.0.1", "http://[::1]:8199"]) expect(wrong({ url })).toBe("loopback");
  // Others can bear a name that only starts so.
  expect(wrong({ url: "http://localhost.lan:8199" })).toBeNull();
  expect(wrong({ key: "" })).toBe("key");
  expect(wrong({ key: "" }, { ...node, fingerprint: "" })).toBeNull();
  // The daemon would keep the certificate and say nothing.
  expect(wrong({ url: node.url }, node)).toBe("pinned");
  expect(wrong({ url: "http://10.0.0.2:8199" }, node)).toBe("pinned_url");
  expect(wrong({ url: node.url, fingerprint: "ab:cd" })).toBe("fingerprint");
  expect(wrong({ url: node.url, fingerprint: PIN.toUpperCase().replace(/..(?!$)/g, "$&:") })).toBeNull();
});

test("only what changed of a node is sent, and none is put in the place of another", async () => {
  await saveNode(nodeDraft(node), node);
  expect(sent).toEqual([]);
  await saveNode({ ...nodeDraft(node), url: "https://10.0.0.9:8199/", key: " k " }, node);
  expect(sent).toEqual([["PATCH", "/api/nodes/nas", { url: "https://10.0.0.9:8199", api_key: "k" }]]);
  // The other changes would be saved before the name is refused.
  await expect(saveNode({ ...nodeDraft(node), name: "nas", key: "x" }, { ...node, name: "old" })).rejects.toBeInstanceOf(NodeTaken);
  await expect(saveNode({ ...nodeDraft(node), key: "k" }, null)).rejects.toBeInstanceOf(NodeTaken);
  expect(sent).toHaveLength(1);
});

test("a new key is not lost when it could not be stored here", async () => {
  answer = (_, method) => (method === "POST" ? [500, { error: "not stored", api_key: "new" }] : [200, []]);
  expect(await rotateKey("nas")).toEqual({ key: "new", problem: "not stored" });
  answer = (_, method) => (method === "POST" ? [502, { error: "refused" }] : [200, []]);
  await expect(rotateKey("nas")).rejects.toThrow("refused");
});

test("versions and reasons", () => {
  expect(isOlder("4.13.2", "4.14.0")).toBe(true);
  expect(isOlder("4.14.0", "4.9.9")).toBe(false);
  expect(isOlder("4.14.0", "4.14.0")).toBe(false);
  expect(isOlder("dev", "4.14.0")).toBe(false);
  expect(problemOf("cle API refusee")).toBe("key");
  expect(problemOf("HTTP 502")).toBeNull();
  expect(problemOf("nas is declared over cleartext http://: its API key ...")).toBe("cleartext");
});

test("an engine has a name and a port of its own, and comes with the restart", async () => {
  const here = [engine("race", 16171), engine("vpn1", 16180)];
  const draft: EngineDraft = { id: "vpn2", role: "hoard", port: "16181", interface: "wg0", i2p: false, sam: "" };
  const wrong = (part: Partial<EngineDraft>) => wrongEngine({ ...draft, ...part }, here);
  expect([wrong({}), wrong({ id: "a b" }), wrong({ id: "race" }), wrong({ port: "0" }), wrong({ port: "70000" }), wrong({ port: "16171" })]).toEqual([null, "id", "taken", "port", "port", "port_taken"]);
  expect([wrong({ i2p: true, sam: "router:7656" }), wrong({ i2p: true, sam: "127.0.0.1:7656" })]).toEqual(["sam", null]);
  await addEngine(draft);
  expect(sent[0]?.[2]).toEqual({ id: "vpn2", role: "hoard", listen_port: 16181, bind_interface: "wg0" });
  // Neither is known to the daemon before it starts again.
  expect([wrong({}), wrong({ id: "other" })]).toEqual(["taken", "port_taken"]);
  await addEngine({ ...draft, id: "dark", port: "16182", i2p: true, sam: "127.0.0.1:7656" });
  expect(sent[1]?.[2]).toEqual({ id: "dark", role: "hoard", listen_port: 16182, i2p_sam: "127.0.0.1:7656" });
  await removeEngine("vpn1");
  expect(stillWaiting(here)).toEqual({ added: [{ id: "vpn2", port: 16181 }, { id: "dark", port: 16182 }], removed: ["vpn1"] });
  await removeEngine("dark");
  expect(stillWaiting(here).added).toHaveLength(1);
  // It restarted.
  expect(stillWaiting([engine("vpn2", 1)])).toEqual({ added: [], removed: [] });
  // One that does not start would hold its name and its port.
  forgetWaiting(60);
  expect(wrong({})).toBe("taken");
  vi.useFakeTimers({ now: Date.now() + 60_000 });
  forgetWaiting(30);
  vi.useRealTimers();
  expect(wrong({})).toBeNull();
});
