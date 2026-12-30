import i18next from "i18next";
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
  vi.restoreAllMocks();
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

/** A file that does not arrive, after a new version replaced it for example. */
function lose(code: string) {
  const add = i18next.addResourceBundle.bind(i18next);
  vi.spyOn(i18next, "addResourceBundle").mockImplementation((lang, ...rest) => {
    if (lang === code) throw new Error("404");
    return add(lang, ...rest);
  });
}

test("a language that does not load says so until one does", async () => {
  lose("es");
  const { languageFailed, receive } = await load();
  receive({ language: "es" });
  await vi.waitFor(() => expect(languageFailed.value).toBe(true));
  expect(lang()).toBe("en");
  receive({ language: "fr" });
  await vi.waitFor(() => expect(lang()).toBe("fr"));
  expect(languageFailed.value).toBe(false);
});

test("a language given up before it failed to load says nothing", async () => {
  lose("es");
  const { languageFailed, loadLanguage } = await load();
  const spanish = loadLanguage("es");
  const french = loadLanguage("fr");
  await expect(spanish).rejects.toThrow("404");
  await french;
  expect(languageFailed.value).toBe(false);
});
