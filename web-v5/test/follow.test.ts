import { afterEach, beforeEach, expect, test, vi } from "vitest";

// What a browser keeps from one page load to the next.
const held = new Map<string, string>();
const page = { hidden: false, documentElement: { dataset: {} as Record<string, string>, lang: "" } };

const patch = vi.fn<() => Promise<Response>>();
class Source {
  static last: Source;
  onmessage?: (event: { data: string }) => void;
  constructor() {
    Source.last = this;
  }
  close() {}
}
const stream = (data: unknown) =>
  Source.last.onmessage?.({ data: JSON.stringify({ event: "ui_settings", data }) });

/** A page load: every module starts afresh. */
async function load() {
  vi.resetModules();
  page.documentElement.dataset = {};
  const { followTheme } = await import("../src/theme");
  const i18n = await import("../src/i18n");
  followTheme();
  await i18n.followLanguage();
  await vi.waitFor(() => expect(page.documentElement.lang).not.toBe(""));
  return { ...i18n, ...(await import("../src/state/settings")) };
}
const theme = () => page.documentElement.dataset.theme;
const lang = () => page.documentElement.lang;

beforeEach(() => {
  held.clear();
  page.documentElement.lang = "";
  patch.mockReset();
  vi.stubGlobal("localStorage", {
    getItem: (k: string) => held.get(k) ?? null,
    setItem: (k: string, v: string) => void held.set(k, v),
  });
  vi.stubGlobal("sessionStorage", { getItem: () => null });
  vi.stubGlobal("navigator", { languages: ["en"] });
  vi.stubGlobal("document", { ...page, addEventListener() {}, removeEventListener() {} });
  vi.stubGlobal("EventSource", Source);
  vi.stubGlobal("fetch", (path: string) =>
    path === "/api/ui/settings" ? patch() : Promise.resolve(new Response("{}")),
  );
});
afterEach(() => {
  vi.unstubAllGlobals();
});

test("the page follows the settings of the live stream", async () => {
  await load();
  expect([theme(), lang()]).toEqual(["abyss", "en"]);
  const { follow } = await import("../src/api/stream");
  const stop = follow();
  await vi.waitFor(() => expect(Source.last?.onmessage).toBeDefined());
  stream({ theme: "daylight", language: "fr" });
  expect(theme()).toBe("daylight");
  await vi.waitFor(() => expect(lang()).toBe("fr"));
  stop();
});

test("before sign-in, the page opens as this browser last saw it", async () => {
  held.set("hydra_theme", "daylight").set("hydra_lang", "de");
  const { receive } = await load();
  expect([theme(), lang()]).toEqual(["daylight", "de"]);
  receive({ theme: "abyss", language: "fr" });
  await load();
  expect([theme(), lang()]).toEqual(["abyss", "fr"]);
  // v4 keeps its own.
  expect([held.get("hydra_theme"), held.get("hydra_lang")]).toEqual(["daylight", "de"]);
});

test("a refused choice does not come back at the next load", async () => {
  patch.mockImplementation(async () => new Response("{}", { status: 500 }));
  const { save } = await load();
  await Promise.allSettled([save("theme", "daylight"), save("language", "fr")]);
  await load();
  expect([theme(), lang()]).toEqual(["abyss", "en"]);
});
