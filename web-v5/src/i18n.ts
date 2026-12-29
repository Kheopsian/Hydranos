import { signal } from "@preact/signals";
import i18next from "i18next";
import en from "./locales/en.json";

/** Every language Hydranos ships, by its own name. */
export const languages = {
  en: "English",
  fr: "Français",
  de: "Deutsch",
  es: "Español",
  it: "Italiano",
  nl: "Nederlands",
  pt: "Português",
} as const;
export type Language = keyof typeof languages;

// `x_one` and `x_other` are asked for as `x`, with a count.
type Plural<K> = K extends `${infer Base}_${"one" | "many" | "other"}` ? Base : K;
export type Key = Plural<keyof typeof en>;

const files = import.meta.glob<{ default: Record<string, string> }>([
  "./locales/*.json",
  "!./locales/en.json",
]);

const isLanguage = (code: string): code is Language => Object.hasOwn(languages, code);

/** The language to start in: the last one this browser saw, else its own. */
export function startLanguage(seen: string | null, wanted: readonly string[]): Language {
  for (const tag of [seen ?? "", ...wanted]) {
    const code = tag.toLowerCase().split("-")[0] ?? "";
    if (isLanguage(code)) return code;
  }
  return "en";
}

export const language = signal<Language>("en");

export async function loadLanguage(code: Language): Promise<void> {
  if (!i18next.isInitialized) {
    await i18next.init({
      lng: "en",
      fallbackLng: "en",
      // Keys are flat: a dot is a plain character.
      keySeparator: false,
      nsSeparator: false,
      // Preact escapes the text it draws.
      interpolation: { escapeValue: false },
      resources: { en: { translation: en } },
    });
  }
  const file = files[`./locales/${code}.json`];
  if (file && !i18next.hasResourceBundle(code, "translation")) {
    i18next.addResourceBundle(code, "translation", (await file()).default);
  }
  await i18next.changeLanguage(code);
  document.documentElement.lang = code;
  language.value = code;
}

export function t(key: Key, values: Record<string, string | number> = {}): string {
  // Read so that a component redraws when the language changes.
  void language.value;
  return i18next.t(key as string, values) as string;
}
