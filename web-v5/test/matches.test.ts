import { beforeEach, expect, test, vi } from "vitest";
import { asRename, guess, isBelow, type Matches, type Missing, pointAt, seedOnlyByDefault, setSeedOnly } from "../src/state/matches";

const sent: unknown[] = [];
let refuse = "";
vi.mock("../src/api/client", () => ({
  api: async () => ({}),
  send: async (_: string, path: string, body: { from: string }) => {
    sent.push([path, body]);
    if (body.from === refuse) throw new Error("taken");
  },
}));
beforeEach(() => {
  sent.length = 0;
  refuse = "";
});

const file = (index: number, path: string, found: string[] = [], folder: string | null = "pack"): Missing => ({ index, folder, path, size: 9, found, changed: [] });

test("a file is chosen without asking when it can only be one", () => {
  const files = [
    file(0, "a.mkv", ["old/x.mkv"]),
    file(1, "sub/b.mkv", ["old/y.mkv", "old/B.mkv"]),
    file(2, "c.mkv", ["old/1.mkv", "old/2.mkv"]),
    file(3, "d.mkv", ["old/d.mkv", "other/d.mkv"]),
    file(4, "e.mkv"),
  ];
  expect([...guess(files)]).toEqual([[0, "old/x.mkv"], [1, "old/B.mkv"]]);
});

test("a file two of them could be is left to the user", () => {
  expect(guess([file(0, "a", ["old/x"]), file(1, "b", ["old/x"])]).size).toBe(0);
});

test("a file of another size is never chosen without asking", () => {
  expect(guess([{ ...file(0, "a.mkv"), changed: [{ path: "old/a.mkv", size: 8 }] }]).size).toBe(0);
});

test("seed only is on by default once a file of another size is chosen", () => {
  const edited = { ...file(0, "a.mkv", ["old/b.mkv"]), changed: [{ path: "old/a.mkv", size: 8 }] };
  const now: Matches = { save_path: "/d", can_rename: true, seed_only: false, files: [edited, file(1, "c.mkv", ["old/a.mkv"])] };
  expect(seedOnlyByDefault(now, new Map())).toBe(false);
  expect(seedOnlyByDefault(now, new Map([[0, "old/b.mkv"]]))).toBe(false);
  expect(seedOnlyByDefault(now, new Map([[1, "old/a.mkv"]]))).toBe(false);
  expect(seedOnlyByDefault(now, new Map([[0, "old/a.mkv"]]))).toBe(true);
  expect(seedOnlyByDefault({ ...now, seed_only: true }, new Map())).toBe(true);
});

test("seed only is set on the copy that was asked about", async () => {
  await setSeedOnly("h", "my engine", true);
  expect(sent).toEqual([["/api/torrents/h/seed-only?engine=my%20engine", { seed_only: true }]]);
});

test("a path stays below the folder, and in a folder when there are several files", () => {
  const many = file(0, "a");
  const one = file(0, "a", [], null);
  for (const path of ["new/a", "new/deep/a"]) expect(isBelow(path, many), path).toBe(true);
  for (const path of ["", "a", "/a", "new/", "../a", "new/../a", "new//a", "new\\a", "new/a\\b"]) expect(isBelow(path, many), path).toBe(false);
  expect(isBelow("a", one)).toBe(true);
  expect(isBelow("", one)).toBe(false);
});

test("the daemon is told the folder apart", () => {
  expect(asRename(file(0, "s/a.mkv"), "old/deep/b.mkv")).toEqual({ from: "s/a.mkv", from_folder: "pack", folder: "old", to: "deep/b.mkv" });
  expect(asRename(file(0, "a.mkv", [], null), "old/b.mkv")).toEqual({ from: "a.mkv", to: "old/b.mkv" });
});

test("only what was chosen is asked for, and the first refusal ends it", async () => {
  const files = [file(0, "a"), file(1, "b"), file(2, "c"), file(3, "d")];
  const chosen = new Map([[0, "x/a"], [2, "x/c"], [3, "x/d"]]);
  refuse = "c";
  const { done, refused } = await pointAt("h", "my engine", files, chosen);
  expect([done, refused?.file.path, refused?.reason]).toEqual([1, "c", "taken"]);
  expect(sent).toHaveLength(2);
  expect(sent[0]).toEqual(["/api/torrents/h/files/rename?engine=my%20engine", { from: "a", from_folder: "pack", folder: "x", to: "a" }]);
});
