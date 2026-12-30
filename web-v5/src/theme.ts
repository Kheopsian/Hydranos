import { effect, signal } from "@preact/signals";
import { saved, settings } from "./state/settings";

export const themes = { abyss: "Abyss", daylight: "Daylight" } as const;
export type Theme = keyof typeof themes;

const isTheme = (name: unknown): name is Theme => typeof name === "string" && Object.hasOwn(themes, name);

/** The first name that is a theme. v4's Slate, Ember and Kelp are gone: Abyss. */
export function themeFrom(...names: unknown[]): Theme {
  return names.find(isTheme) ?? "abyss";
}

/** For the pages before sign-in, where the server's settings cannot be read. */
const SEEN = "hydranos_theme";

export const theme = signal<Theme>("abyss");

/** Draw the theme of the settings; without one, the last this browser saw. */
export function followTheme(): void {
  const first = themeFrom(localStorage.getItem(SEEN), localStorage.getItem("hydra_theme"));
  effect(() => {
    theme.value = themeFrom(settings.value.theme, first);
    document.documentElement.dataset.theme = theme.value;
    // Not a choice still being saved: the server may refuse it.
    if (isTheme(saved.value.theme)) localStorage.setItem(SEEN, saved.value.theme);
  });
}
