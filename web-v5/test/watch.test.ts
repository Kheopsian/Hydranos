import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { AlreadyWatched, dropFolder, pathOf, saveFolder, watched, type WatchFolder } from "../src/state/watch";

const folder = (path: string, more: Partial<WatchFolder> = {}): WatchFolder => ({ path, category: "books", engine: "", paused: false, enabled: true, ...more });
let held: WatchFolder[];
beforeEach(() => {
  held = [folder("/in"), folder("/more", { engine: "vpn1" })];
  for (const store of ["localStorage", "sessionStorage"]) vi.stubGlobal(store, { getItem: () => null });
  vi.stubGlobal("fetch", async (_: string, init?: RequestInit) => {
    if (init?.method === "PUT") held = JSON.parse(init.body as string);
    return new Response(JSON.stringify({ folders: held.map((f) => ({ folder: f, status: {} })), scan_every_secs: 10 }));
  });
});
afterEach(() => vi.unstubAllGlobals());

test("one folder changes, and the others stay as the server has them", async () => {
  await saveFolder("/in", folder("/in2", { paused: true }));
  await saveFolder(null, folder("/new"));
  expect(held).toEqual([folder("/in2", { paused: true }), folder("/more", { engine: "vpn1" }), folder("/new")]);
  await dropFolder("/more");
  expect(watched.value?.folders.map((f) => f.folder.path)).toEqual(["/in2", "/new"]);
});

test("a folder is watched once", async () => {
  await expect(saveFolder(null, folder("/in"))).rejects.toThrow(AlreadyWatched);
  await expect(saveFolder("/more", folder("/in"))).rejects.toThrow(AlreadyWatched);
  expect(held).toHaveLength(2);
});

test("the slash at the end is not part of a folder", () => {
  expect([" /in/ ", "/in//", "/", "C:\\", "C:\\in\\"].map(pathOf)).toEqual(["/in", "/in", "/", "C:\\", "C:\\in"]);
});
