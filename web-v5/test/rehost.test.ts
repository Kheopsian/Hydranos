import { beforeEach, expect, test, vi } from "vitest";

const answers: Record<string, unknown>[] = [];
vi.mock("../src/api/client", () => ({
  api: vi.fn(async (path: string, init?: RequestInit) =>
    init?.method === "POST" ? { job_id: "new" } : path === "/api/trackers/rehost" ? answers.shift() : [],
  ),
}));
const { moved, moving, readMove, startMove } = await import("../src/state/rehost");
beforeEach(() => {
  answers.length = 0;
  moved.value = null;
});

test("a move that ended before this page was opened is not told", async () => {
  answers.push({ job_id: "old", state: "done" });
  await readMove();
  expect([moving.value, moved.value]).toEqual([null, null]);
});

test("a move seen under way is told once it ends", async () => {
  answers.push({ job_id: "a", state: "running" }, { job_id: "a", state: "done", changed: 3 });
  await readMove();
  expect(moving.value?.job_id).toBe("a");
  await readMove();
  expect(moving.value).toBeNull();
  expect(moved.value).toMatchObject({ changed: 3 });
});

test("a move too short to be seen is told too", async () => {
  answers.push({ job_id: "new", state: "done" });
  await startMove({ from: "a", to: "b" });
  expect(moved.value?.job_id).toBe("new");
});
