import { afterEach, beforeEach, expect, test, vi } from "vitest";

const asked = vi.hoisted(() => vi.fn());
vi.mock("../src/api/client", () => ({ api: asked }));
const { forgetMagnet, magnets, magnetTrouble, retryMagnet, waitOf, watchMagnets } = await import("../src/state/magnets");

const magnet = (more = {}) => ({
  info_hash: "ab",
  name: "n",
  engine: "race",
  category: "",
  next_try: 0,
  state: "resolving" as const,
  error: "",
  ...more,
});

beforeEach(() => {
  vi.useFakeTimers();
  asked.mockReset();
  magnets.value = [];
});
afterEach(() => vi.useRealTimers());

test("the wait is said only while there is one", () => {
  expect(waitOf(magnet({ next_try: 100 }), 40_000)).toBe(1);
  expect(waitOf(magnet({ next_try: 161 }), 40_000)).toBe(3);
  expect(waitOf(magnet({ next_try: 40 }), 40_000)).toBeNull();
  expect(waitOf(magnet({ next_try: 100, state: "failed" }), 40_000)).toBeNull();
});

test("they are read for as long as they are shown, also after a failure", async () => {
  asked.mockResolvedValueOnce({ magnets: [magnet()] }).mockRejectedValueOnce(new Error("x")).mockResolvedValue({ magnets: [] });
  const stop = watchMagnets();
  await vi.advanceTimersByTimeAsync(0);
  expect(magnets.value).toHaveLength(1);
  await vi.advanceTimersByTimeAsync(3000);
  expect(magnets.value).toHaveLength(1);
  await vi.advanceTimersByTimeAsync(3000);
  expect(magnets.value).toHaveLength(0);
  stop();
  await vi.advanceTimersByTimeAsync(9000);
  expect(asked).toHaveBeenCalledTimes(3);
});

test("an answer from before a change does not bring a magnet back", async () => {
  let late: (v: unknown) => void = () => {};
  asked.mockReturnValueOnce(new Promise((r) => (late = r)));
  const stop = watchMagnets();
  asked.mockResolvedValue({ magnets: [] });
  await forgetMagnet(magnet());
  late({ magnets: [magnet()] });
  await vi.advanceTimersByTimeAsync(0);
  expect(magnets.value).toHaveLength(0);
  expect(asked).toHaveBeenCalledWith("/api/magnets/ab", { method: "DELETE" });
  stop();
});

test("a refusal is said", async () => {
  asked.mockRejectedValueOnce(new Error("no such magnet")).mockResolvedValue({ magnets: [] });
  await retryMagnet(magnet());
  expect(asked).toHaveBeenCalledWith("/api/magnets/ab/retry", { method: "POST" });
  expect(magnetTrouble.value).toBe("no such magnet");
});
