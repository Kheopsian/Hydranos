import { expect, test, vi } from "vitest";
import { byFolder, type Feed, feedDraft, saveFeed, shownPath, splitPath, webLink, wrongFeed } from "../src/state/rss";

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

test("only what was changed is sent", async () => {
  const sent: unknown[] = [];
  for (const store of ["localStorage", "sessionStorage"]) vi.stubGlobal(store, { getItem: () => null });
  vi.stubGlobal("fetch", async (_url: string, init?: RequestInit) => {
    if (init?.method === "PATCH") sent.push(JSON.parse(String(init.body)));
    return new Response("{}", { headers: { "Content-Type": "application/json" } });
  });
  // 330 seconds read as 6 minutes: another name must not make it that.
  const was = { ...feed("a\\Name"), refresh_secs: 330 };
  await saveFeed({ ...feedDraft(was, 0), name: "Other" }, was);
  await saveFeed({ ...feedDraft(was, 0), every: "10" }, was);
  expect(await saveFeed(feedDraft(was, 0), was)).toBe(was);
  expect(sent).toEqual([{ path: "a\\Other" }, { refresh_secs: 600 }]);
  vi.unstubAllGlobals();
});
