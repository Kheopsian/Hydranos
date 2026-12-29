import { expect, test } from "vitest";
import { languages, startLanguage } from "../src/i18n";
import { themeFrom } from "../src/theme";

const files = import.meta.glob<Record<string, string>>("../src/locales/*.json", {
  eager: true,
  import: "default",
});
const en = files["../src/locales/en.json"] ?? {};
const variables = (text: string) => [...text.matchAll(/\{\{(\w+)\}\}/g)].map((m) => m[1]).sort();

test("every language has a file, and every file a language", () => {
  const found = Object.keys(files).map((f) => f.replace(/^.*\/(\w+)\.json$/, "$1"));
  expect(found.sort()).toEqual(Object.keys(languages).sort());
});

test("translations use known keys and the same variables as English", () => {
  for (const [file, texts] of Object.entries(files)) {
    for (const [key, text] of Object.entries(texts)) {
      const english = en[key] ?? en[key.replace(/_many$/, "_other")];
      expect(english, `${file}: ${key}`).toBeDefined();
      expect(variables(text), `${file}: ${key}`).toEqual(variables(english ?? ""));
    }
  }
});

test("the language is the last one seen, else the browser's, else English", () => {
  expect(startLanguage("de", ["fr-FR"])).toBe("de");
  expect(startLanguage(null, ["ja", "pt-BR", "fr"])).toBe("pt");
  expect(startLanguage("xx", ["constructor"])).toBe("en");
});

test("the themes v5 drops open in Abyss", () => {
  expect(themeFrom("daylight")).toBe("daylight");
  for (const seen of ["slate", "ember", "kelp", null]) expect(themeFrom(seen)).toBe("abyss");
});
