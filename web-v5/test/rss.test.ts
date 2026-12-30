import { expect, test } from "vitest";
import { byFolder, type Feed, feedDraft, shownPath, splitPath, webLink, wrongFeed } from "../src/state/rss";

const feed = (path: string) => ({ id: 1, path, url: "https://a.example/rss", refresh_secs: 900 }) as Feed;

test("a path is a folder and a name", () => {
  expect(splitPath("a\\b\\Name")).toEqual({ folder: "a\\b", name: "Name" });
  expect(splitPath("Name")).toEqual({ folder: "", name: "Name" });
  expect(shownPath("a\\b\\Name")).toBe("a / b / Name");
  expect(byFolder([feed("b\\x"), feed("z"), feed("b\\a"), feed("c")]).map(([folder, mine]) => [folder, mine.map((f) => f.path)])).toEqual([
    ["", ["c", "z"]],
    ["b", ["b\\a", "b\\x"]],
  ]);
});

test("what the daemon would refuse is told before", () => {
  const good = feedDraft(feed("a\\Name"), 1800);
  expect(good).toEqual({ url: "https://a.example/rss", folder: "a", name: "Name", every: "15" });
  expect(wrongFeed(good, false, 300)).toBeNull();
  expect(wrongFeed({ ...good, url: "magnet:?x" }, false, 300)).toBe("url");
  expect(wrongFeed({ ...good, name: "" }, false, 300)).toBe("name");
  // Named after its site, but only where there is no folder to put it in.
  expect(wrongFeed({ ...good, name: "", folder: "" }, true, 300)).toBeNull();
  expect(wrongFeed({ ...good, name: "" }, true, 300)).toBe("name");
  expect(wrongFeed({ ...good, folder: "a\\\\b" }, false, 300)).toBe("path");
  expect(wrongFeed({ ...good, every: "4" }, false, 300)).toBe("every");
  expect(wrongFeed({ ...good, every: "7.5" }, false, 300)).toBe("every");
});

test("a link of a feed goes to a page or nowhere", () => {
  expect(webLink("https://a.example/t/1")).toBe("https://a.example/t/1");
  expect(webLink("javascript:alert(1)")).toBeUndefined();
});
