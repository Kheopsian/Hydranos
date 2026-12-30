import { useEffect } from "preact/hooks";

export const toList = () => document.querySelector<HTMLElement>("[role=grid]")?.focus({ preventScroll: true });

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
