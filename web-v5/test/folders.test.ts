import { expect, test, vi } from "vitest";
import { api } from "../src/api/client";
import { above, inside, startFrom } from "../src/state/folders";

vi.mock("../src/api/client", () => ({ api: vi.fn() }));

test("one folder up, and one down, on both kinds of system", () => {
  expect(above("/data/films/")).toBe("/data");
  expect(above("/data")).toBe("/");
  expect(above("/")).toBeNull();
  expect(above("C:\\data")).toBe("C:\\");
  expect(above("C:\\")).toBeNull();
  expect(inside("/", "data")).toBe("/data");
  expect(inside("/data", "films")).toBe("/data/films");
  expect(inside("C:\\data", "films")).toBe("C:\\data\\films");
  expect(inside("C:/data", "films")).toBe("C:/data/films");
});

test("it opens on the closest folder there is, else where the downloads go", async () => {
  const there = (path: string) => ({ path, dirs: [] });
  vi.mocked(api).mockImplementation(async (url: string) => {
    if (url === "/api/fs/browse") return there("/downloads");
    if (url === "/api/fs/browse?path=%2Fdata") return there("/data");
    throw new Error("no such folder");
  });
  expect((await startFrom("/data/new/one")).path).toBe("/data");
  expect((await startFrom("")).path).toBe("/downloads");
  expect((await startFrom("/elsewhere")).path).toBe("/downloads");
});
