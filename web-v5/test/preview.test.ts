import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { adding, type Choice, unfolded } from "../src/state/add";
import { canShow, leavePreviews, previews, showFiles, stopPreview } from "../src/state/preview";

const LINK = "magnet:?xt=urn:btih:ab&dn=Some+Book";
const choice: Choice = { category: "books", engine: "", folder: "", subfolder: null, skip: false, stopped: false };
const resolving = { info_hash: "ab", state: "resolving" };

let sent: string[];
let answers: (() => Response)[];
const json = (body: unknown, status = 200) => () => new Response(JSON.stringify(body), { status });
beforeEach(() => {
  vi.useFakeTimers();
  sent = [];
  previews.value = [];
  adding.value = [];
  for (const store of ["localStorage", "sessionStorage"]) vi.stubGlobal(store, { getItem: () => null });
  vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
    sent.push(`${init?.method ?? "GET"} ${url}`);
    return init?.method === "DELETE" ? json({})() : (answers.shift() ?? json(resolving))();
  });
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

test("a magnet becomes a file of the window once its details are in", async () => {
  answers = [json(resolving, 202), json(resolving), json({ ...resolving, state: "ready", name: "book" }), () => new Response("d4:infod6:lengthi5e4:name4:bookee")];
  const found = vi.fn();
  showFiles([LINK, "https://example.org/a.torrent"], choice, found);
  expect(previews.value.map((p) => p.name)).toEqual(["Some Book"]);
  expect(canShow([LINK])).toBe(false);
  await vi.advanceTimersByTimeAsync(3000);
  expect(sent.at(-1)).toBe("GET /api/magnets/preview/ab/torrent");
  expect(previews.value).toEqual([]);
  expect(found).toHaveBeenCalledWith(LINK);
  expect(adding.value?.map((f) => [f.file.name, f.meta?.files.length])).toEqual([["book.torrent", 1]]);
  expect(unfolded.value).toBe(adding.value?.[0]?.id);
});

test("a failure is said, and it can be asked again", async () => {
  answers = [json(resolving, 202), json({ error: "busy" }, 502), json({ ...resolving, state: "failed", error: "no peers found" })];
  showFiles([LINK], choice, vi.fn());
  await vi.advanceTimersByTimeAsync(3000);
  expect(previews.value[0]?.failed).toBe("no peers found");
  expect(canShow([LINK])).toBe(true);
  expect(adding.value).toEqual([]);
});

test("one taken away is stopped, one being added is not", async () => {
  answers = [];
  showFiles([LINK], choice, vi.fn());
  await vi.advanceTimersByTimeAsync(0);
  stopPreview(previews.value[0]!);
  expect(sent.at(-1)).toBe("DELETE /api/magnets/preview/ab");

  showFiles([LINK], choice, vi.fn());
  await vi.advanceTimersByTimeAsync(0);
  leavePreviews(true);
  await vi.advanceTimersByTimeAsync(3000);
  expect(sent.at(-1)).toBe("POST /api/magnets/preview");
  expect(previews.value).toEqual([]);
});
