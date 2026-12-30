import { signal } from "@preact/signals";

function matches(query: string) {
  const media = matchMedia(query);
  const now = signal(media.matches);
  media.addEventListener("change", () => (now.value = media.matches));
  return now;
}

// The breakpoints of styles.css, for what a class cannot decide.
export const phone = matches("(width < 48rem)");
export const narrow = matches("(width < 64rem)");
export const wide = matches("(width >= 90rem)");
export const full = matches("(width >= 120rem)");
export const huge = matches("(width >= 150rem)");
