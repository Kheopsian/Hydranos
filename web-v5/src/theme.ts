export type Theme = "abyss" | "daylight";

/** Slate, Ember and Kelp are gone in v5; their users get Abyss. */
export function themeFrom(seen: string | null): Theme {
  return seen === "daylight" ? "daylight" : "abyss";
}

export function applyTheme(theme: Theme): void {
  document.documentElement.dataset.theme = theme;
}
