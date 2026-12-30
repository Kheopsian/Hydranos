import { beforeEach, expect, test, vi } from "vitest";

const api = vi.hoisted(() => vi.fn());
vi.mock("../src/api/client", () => ({ api }));
const { receive, save, settings } = await import("../src/state/settings");

const sent = () => api.mock.calls.map(([, init]) => JSON.parse(init.body));

beforeEach(() => {
  api.mockReset();
  receive({ theme: "abyss" });
});

test("a choice shows at once and stays once saved", async () => {
  api.mockResolvedValue({});
  const done = save("theme", "daylight");
  expect(settings.value.theme).toBe("daylight");
  await done;
  expect(settings.value.theme).toBe("daylight");
  expect(sent()).toEqual([{ theme: "daylight" }]);
});

test("a refused choice is taken back, and the next one still goes out", async () => {
  api.mockRejectedValueOnce(new Error("no")).mockResolvedValue({});
  await expect(save("theme", "daylight")).rejects.toThrow("no");
  expect(settings.value.theme).toBe("abyss");
  await save("language", "fr");
  expect(settings.value).toEqual({ theme: "abyss", language: "fr" });
});

test("quick choices are sent in order and the last one never flickers back", async () => {
  const answers: (() => void)[] = [];
  api.mockImplementation(() => new Promise<void>((done) => answers.push(done)));
  const first = save("theme", "daylight");
  const second = save("theme", "abyss");
  await vi.waitFor(() => expect(answers).toHaveLength(1));
  answers[0]?.();
  await first;
  expect(settings.value.theme).toBe("abyss");
  await vi.waitFor(() => expect(answers).toHaveLength(2));
  answers[1]?.();
  await second;
  expect(sent()).toEqual([{ theme: "daylight" }, { theme: "abyss" }]);
  expect(settings.value.theme).toBe("abyss");
});

test("another device's change does not undo a choice being saved", async () => {
  let answer = () => {};
  api.mockImplementation(() => new Promise<void>((done) => (answer = done)));
  const done = save("theme", "daylight");
  receive({ theme: "abyss", language: "de" });
  expect(settings.value).toEqual({ theme: "daylight", language: "de" });
  await vi.waitFor(() => expect(api).toHaveBeenCalled());
  answer();
  await done;
  expect(settings.value).toEqual({ theme: "daylight", language: "de" });
});

test("going back to an earlier choice never shows the one in between", async () => {
  const answers: (() => void)[] = [];
  api.mockImplementation(() => new Promise<void>((done) => answers.push(done)));
  const choices = ["daylight", "abyss", "daylight"].map((theme) => save("theme", theme));
  for (const [i, choice] of choices.entries()) {
    await vi.waitFor(() => expect(answers).toHaveLength(i + 1));
    answers[i]?.();
    await choice;
    expect(settings.value.theme).toBe("daylight");
  }
});

test("only the last choice of a setting reports a refusal", async () => {
  api.mockRejectedValueOnce(new Error("no")).mockResolvedValueOnce({}).mockRejectedValueOnce(new Error("no"));
  const replaced = save("theme", "daylight");
  const kept = save("theme", "abyss");
  const other = save("language", "fr");
  await expect(replaced).resolves.toBeUndefined();
  await expect(kept).resolves.toBeUndefined();
  await expect(other).rejects.toThrow("no");
});

test("a late answer does not undo a newer change from another device", async () => {
  let answer = () => {};
  api.mockImplementation(() => new Promise<void>((done) => (answer = done)));
  const done = save("theme", "daylight");
  await vi.waitFor(() => expect(api).toHaveBeenCalled());
  receive({ theme: "daylight" });
  receive({ theme: "abyss" });
  answer();
  await done;
  expect(settings.value.theme).toBe("abyss");
});

test("a frame from before the change does not undo it", async () => {
  let answer = () => {};
  api.mockImplementation(() => new Promise<void>((done) => (answer = done)));
  const done = save("theme", "daylight");
  await vi.waitFor(() => expect(api).toHaveBeenCalled());
  receive({ theme: "abyss", language: "de" });
  answer();
  await done;
  expect(settings.value).toEqual({ theme: "daylight", language: "de" });
});
