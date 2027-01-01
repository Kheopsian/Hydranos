import { beforeEach, expect, test, vi } from "vitest";
import { torrentFiles } from "../src/state/files";

type Answer = (path: string, body?: { priority: number }) => unknown;
let answer: Answer;
vi.mock("../src/api/client", () => ({
  api: async (path: string, init?: RequestInit) => answer(path, init?.body ? JSON.parse(String(init.body)) : undefined),
}));

const file = { index: 0, path: "a", size: 10, done: 5, priority: 1, checking: false };
let held = 1;
const sent: number[] = [];
beforeEach(() => {
  held = 1;
  sent.length = 0;
  answer = (path, body) => {
    if (path.includes("/files?")) return { complete: true, files: [file] };
    if (body) sent.push((held = body.priority));
    return { copies: [{ engine: "race", file_priorities: [1], complete: true }, { engine: "vpn2", file_priorities: [held], complete: false }] };
  };
});
const priority = (list: ReturnType<typeof torrentFiles>) => list.read.value?.files[0]?.priority;

test("the priorities are those of this copy, not of the first engine", async () => {
  held = 7;
  const list = torrentFiles("h", "vpn2");
  await list.load();
  expect(priority(list)).toBe(7);
  expect(list.read.value?.complete).toBe(false);
});

test("an answer from before a change does not undo it", async () => {
  const list = torrentFiles("h", "vpn2");
  await list.load();
  let late: (v: unknown) => void = () => {};
  const usual = answer;
  answer = (path, body) => (path.includes("/files?") ? new Promise((done) => (late = done)) : usual(path, body));
  const slow = list.load();
  answer = usual;
  void list.setPriority([0], 6);
  const done = list.setPriority([0], 7);
  expect(priority(list)).toBe(7);
  late({ complete: false, files: [file] });
  await slow;
  expect(priority(list)).toBe(7);
  await done;
  expect(sent).toEqual([6, 7]);
  expect(priority(list)).toBe(7);
});

test("a refusal is said, and the old priority comes back", async () => {
  const list = torrentFiles("h", "vpn2");
  await list.load();
  const usual = answer;
  answer = (path, body) => {
    if (body) throw new Error("no");
    return usual(path, body);
  };
  await list.setPriority([0], 7);
  expect(list.said.value).toEqual({ error: "no" });
  expect(priority(list)).toBe(1);
});
