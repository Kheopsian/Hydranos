import { useEffect } from "preact/hooks";

/** The table, or the rows of a phone. */
export const toList = () => document.querySelector<HTMLElement>("[data-list]")?.focus({ preventScroll: true });

/** What leaves the page with the focus: the keyboard goes on in the list. */
export function useListAfter() {
  useEffect(
    () => () =>
      queueMicrotask(() => {
        if (document.activeElement === document.body) toList();
      }),
    [],
  );
}
