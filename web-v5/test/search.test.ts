import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { TorrentPage } from "../src/api/types";
import { torrentSearch } from "../src/state/search";

beforeEach(() => void vi.useFakeTimers());
afterEach(() => void vi.useRealTimers());

const none: TorrentPage = { total: 9, filtered: 0, rows: [], facets: null };

function daemon() {
  const asked: { text: string; answer: () => Promise<unknown>; refuse: () => Promise<unknown> }[] = [];
  const search = torrentSearch((role, query) => {
    if (role === "race") return Promise.resolve(none);
    return new Promise((resolve, reject) => {
      const settled = () => vi.advanceTimersByTimeAsync(0);
      asked.push({
        text: query.get("search")!,
        answer: () => (resolve(none), settled()),
        refuse: () => (reject(new Error("down")), settled()),
      });
    });
  });
  return { asked, search };
}

test("typing asks once, when it pauses", async () => {
  const { asked, search } = daemon();
  for (const text of ["d", "de", "deb"]) search.type(text);
  await vi.advanceTimersByTimeAsync(300);
  expect(asked.map((a) => a.text)).toEqual(["deb"]);
  search.type("deb ");
  await vi.advanceTimersByTimeAsync(300);
  expect(asked).toHaveLength(1);
});

test("one search at a time, and an answer to an old text is dropped", async () => {
  const { asked, search } = daemon();
  search.type("deb");
  await vi.advanceTimersByTimeAsync(300);
  for (const text of ["debi", "debia"]) {
    search.type(text);
    await vi.advanceTimersByTimeAsync(300);
  }
  expect(asked).toHaveLength(1);
  await asked[0]!.answer();
  expect(search.found.value).toBeNull();
  expect(asked.map((a) => a.text)).toEqual(["deb", "debia"]);
  await asked[1]!.answer();
  expect(search.found.value?.text).toBe("debia");
});

test("typing on during a search waits for the next pause, and asks a text once", async () => {
  const { asked, search } = daemon();
  search.type("deb");
  await vi.advanceTimersByTimeAsync(300);
  search.type("debi");
  await asked[0]!.answer();
  expect(asked).toHaveLength(1);
  expect(search.waiting.value).toBe(true);
  search.type("debia");
  await vi.advanceTimersByTimeAsync(300);
  expect(asked.map((a) => a.text)).toEqual(["deb", "debia"]);
  await asked[1]!.answer();
  await vi.advanceTimersByTimeAsync(1000);
  expect(asked).toHaveLength(2);
  expect(search.waiting.value).toBe(false);
});

test("signs alone are not searched", async () => {
  const { asked, search } = daemon();
  search.type("--");
  await vi.advanceTimersByTimeAsync(300);
  expect(asked).toHaveLength(0);
});

test("an emptied box shows nothing, even when an answer comes after", async () => {
  const { asked, search } = daemon();
  search.type("deb");
  await vi.advanceTimersByTimeAsync(300);
  search.type("");
  await asked[0]!.answer();
  expect(search.found.value).toBeNull();
  expect(asked).toHaveLength(1);
});

test("a failed search says so until the next text", async () => {
  const { asked, search } = daemon();
  search.type("deb");
  await vi.advanceTimersByTimeAsync(300);
  await asked[0]!.refuse();
  expect(search.failed.value).toBe(true);
  search.type("debi");
  expect(search.failed.value).toBe(false);
});
