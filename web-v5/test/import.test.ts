import { afterEach, expect, test, vi } from "vitest";
import { EMPTY, last, mapOf, readImport, retry, start, unseen } from "../src/state/import";

const asked: { path: string; body: unknown }[] = [];
const answers = (give: (path: string) => unknown) => {
  const store = { getItem: () => null, setItem: () => {}, removeItem: () => {} };
  vi.stubGlobal("localStorage", store);
  vi.stubGlobal("sessionStorage", store);
  vi.stubGlobal("fetch", async (path: string, init: RequestInit = {}) => {
    asked.push({ path, body: init.body ? JSON.parse(String(init.body)) : undefined });
    return new Response(JSON.stringify(give(path)));
  });
};
afterEach(() => {
  asked.length = 0;
  last.value = undefined;
  vi.unstubAllGlobals();
});

test("only the folders that are elsewhere here are sent", () => {
  expect(mapOf({ "/a": "/a", "/b": " /data/b ", "/c": "" })).toEqual({ "/b": "/data/b" });
});

test("each client is sent what it is read by, and nothing of the other", async () => {
  answers(() => ({ running: false }));
  await start({ ...EMPTY, url: " http://q:8080 ", username: "me", password: " p ", dir: "/typed/before" }, {}, true);
  await start({ ...EMPTY, client: "transmission", dir: "/tr", password: "p" }, { "/a": "/b" }, false);
  expect(asked.filter((a) => a.body)).toEqual([
    { path: "/api/import/qbit/start", body: { url: "http://q:8080", username: "me", password: " p ", insecure: false, path_map: {}, start_stopped: true } },
    { path: "/api/import/transmission/start", body: { dir: "/tr", categories_from_dirs: true, import_labels: true, path_map: { "/a": "/b" }, start_stopped: false } },
  ]);
});

test("a retry with no folder to correct keeps those of the import that failed", async () => {
  answers(() => ({ running: false }));
  await retry({});
  await retry({ "/a": "/a" });
  // An empty map says that they were right as the old client names them.
  expect(asked.filter((a) => a.body).map((a) => a.body)).toEqual([{}, { path_map: {} }]);
});

test("a folder that is not seen is named as the old client names it", async () => {
  answers(() => ({ results: [{ is_dir: true }, { is_dir: false }] }));
  expect([...(await unseen({ "/a": "/data/a", "/b": "" }))]).toEqual(["/b"]);
  expect(asked[0]?.body).toEqual({ paths: ["/data/a", "/b"] });
});

test("no import since the start is told from one not read yet", async () => {
  expect(last.value).toBeUndefined();
  answers(() => ({ running: false }));
  await readImport();
  expect(last.value).toBeNull();
});
