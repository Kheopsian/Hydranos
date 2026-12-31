import { effect, signal } from "@preact/signals";
import i18next from "i18next";
import en from "./locales/en.json";
import { isPrivate, mask } from "./state/private";
import { saved, settings } from "./state/settings";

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

// `x_one` and `x_other` are asked for as `x`, with a count. `x_ordinal_one` too, with `ordinal`.
type Plural<K> = K extends `${infer Base}_ordinal_${string}` ? Base : K extends `${infer Base}_${"one" | "many" | "other"}` ? Base : K;
export type Key = Plural<keyof typeof en>;

const files = import.meta.glob<{ default: Record<string, string> }>([
  "./locales/*.json",
  "!./locales/en.json",
]);

const isLanguage = (code: string): code is Language => Object.hasOwn(languages, code);

/** The first tag Hydranos has a language for. */
export function languageFrom(...tags: unknown[]): Language {
  for (const tag of tags) {
    const code = typeof tag === "string" ? (tag.toLowerCase().split("-")[0] ?? "") : "";
    if (isLanguage(code)) return code;
  }
  return "en";
}

export const language = signal<Language>("en");
/** The language asked for did not load: the page stays in the one before. */
export const languageFailed = signal(false);

let latest = 0;

export async function loadLanguage(code: Language): Promise<void> {
  const mine = ++latest;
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
    try {
      i18next.addResourceBundle(code, "translation", (await file()).default);
    } catch (e) {
      if (mine === latest) languageFailed.value = true;
      throw e;
    }
  }
  // Another language was asked for while this one loaded.
  if (mine !== latest) return;
  await i18next.changeLanguage(code);
  document.documentElement.lang = code;
  language.value = code;
  languageFailed.value = false;
}

/** For the pages before sign-in, where the server's settings cannot be read. */
const SEEN = "hydranos_lang";

/** Speak the language of the settings; without one, the last this browser saw, else its own. */
export async function followLanguage(): Promise<void> {
  const first = languageFrom(
    localStorage.getItem(SEEN),
    localStorage.getItem("hydra_lang"),
    ...navigator.languages,
  );
  // A language file that does not load leaves the page in English.
  await loadLanguage(first).catch(() => loadLanguage("en"));
  effect(() => {
    const held = saved.value.language;
    // Not a choice still being saved: the server may refuse it.
    if (typeof held === "string" && isLanguage(held)) localStorage.setItem(SEEN, held);
    // Asked again even for the language on screen: another may be loading.
    // `languageFailed` tells of a failure.
    loadLanguage(languageFrom(settings.value.language, first)).catch(() => {});
  });
}

/** The text of a name the daemon gives. It can have some this interface does not know. */
export const named = (key: string, otherwise: string) => (i18next.exists(key) ? t(key as Key) : otherwise);

/** Values that hold what the daemon, a node or a tracker wrote. */
const WRITTEN = ["reason", "why", "error", "message", "about"];

export function t(key: Key, values: Record<string, string | number | boolean> = {}): string {
  // Read so that a component redraws when the language changes.
  void language.value;
  if (isPrivate.value) {
    values = { ...values };
    for (const name of WRITTEN) if (typeof values[name] === "string") values[name] = mask.text(values[name]);
  }
  return i18next.t(key as string, values) as string;
}
