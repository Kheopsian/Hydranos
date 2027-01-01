import { expect, test } from "vitest";
import { allIn, foldersOf, found, leftOut, rulesIn } from "../src/state/choice";

const files = (...paths: string[]) => paths.map((path, index) => ({ index, path, size: 1 }));

test("files are put in their folders, in their order", () => {
  const top = foldersOf(files("b/x/1", "a", "b/2", "b/x/3"));
  expect(top.files.map((f) => f.path)).toEqual(["a"]);
  expect(top.folders.map((f) => f.path)).toEqual(["b"]);
  expect(top.folders[0]?.folders.map((f) => [f.path, f.name])).toEqual([["b/x", "x"]]);
  expect(allIn(top).map((f) => f.index)).toEqual([0, 3, 2, 1]);
});

// The same ones as in `skipfiles.rs`.
test("a rule names a file or a folder it is in, as in the daemon", () => {
  for (const [rule, path, fits] of [
    ["*sample*", "Film.Sample.mkv", true],
    ["*sample*", "SAMPLE/film.mkv", true],
    ["*.nfo", "film.NFO", true],
    ["*.nfo", "film.nfo.txt", false],
    ["extras/*", "Extras/a/b.mkv", true],
    ["extras/*", "disc/extras/b.mkv", false],
    ["s?.mkv", "s1.mkv", true],
    ["s?.mkv", "s10.mkv", false],
    ["film", "film.mkv", false],
    ["[a]+", "[a]+", true],
    ["[a]+", "aa", false],
  ] as const)
    expect(leftOut([rule], files(path, "other")).has(0), `${rule} on ${path}`).toBe(fits);
});

test("rules that leave nothing are not followed", () => {
  expect(leftOut(["*.nfo"], files("a.nfo", "b.nfo")).size).toBe(0);
  expect([...leftOut(["a*", "*.txt"], files("a.nfo", "b.nfo"))]).toEqual([0]);
});

test("rules are typed one on each line", () => {
  expect(rulesIn(" *.nfo \n\n*sample*\n*.nfo")).toEqual(["*.nfo", "*sample*"]);
});

test("files are found by words or by a rule", () => {
  const all = files("Season 1/Show 1x01.mkv", "Season 2/Show 2x01.mkv", "show.nfo");
  const names = (text: string) => found(text, all).map((f) => f.index);
  expect(names("")).toEqual([0, 1, 2]);
  expect(names("SHOW season 2")).toEqual([1]);
  expect(names("*.nfo")).toEqual([2]);
  expect(names("season 1/*")).toEqual([0]);
});
