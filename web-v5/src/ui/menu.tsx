import { useSignal } from "@preact/signals";
import type { ComponentChildren, RefObject } from "preact";
import { useEffect, useLayoutEffect, useRef } from "preact/hooks";

/** A line to press in a menu. */
export const MENU_ITEM =
  "flex h-11 w-full cursor-pointer items-center gap-2 rounded-md px-2 text-left text-[0.8125rem] font-semibold hover:bg-raised disabled:cursor-default disabled:opacity-60 disabled:hover:bg-transparent aria-disabled:opacity-60 md:h-8";

/** The panel's width, w-72, and the margin of the page. */
const WIDTH = 288;
const MARGIN = 16;

/** Told of a press outside, or when the focus goes elsewhere. */
export function useOutside(box: RefObject<HTMLElement | null>, on: boolean, then: () => void) {
  useEffect(() => {
    if (!on) return;
    const outside = (e: Event) => {
      if (!box.current?.contains(e.target as Node)) then();
    };
    document.addEventListener("pointerdown", outside);
    document.addEventListener("focusin", outside);
    return () => {
      document.removeEventListener("pointerdown", outside);
      document.removeEventListener("focusin", outside);
    };
  }, [on]);
}

/** A button that opens a small panel, closed by Escape or a press outside. */
export function Menu(props: {
  label: ComponentChildren;
  class?: string;
  /** Opens above the button. */
  up?: boolean;
  children: (close: () => void) => ComponentChildren;
}) {
  const open = useSignal(false);
  /** Moved to the left where the right has no room. */
  const shift = useSignal(0);
  const box = useRef<HTMLDivElement>(null);
  const button = useRef<HTMLButtonElement>(null);
  useOutside(box, open.value, () => (open.value = false));
  useLayoutEffect(() => {
    const at = box.current?.getBoundingClientRect();
    if (!at) return;
    const fits = at.left + WIDTH + MARGIN <= innerWidth;
    // In line with the right of the button, but never past the left of the screen.
    shift.value = fits ? 0 : Math.max(at.width - WIDTH, MARGIN - at.left);
  }, [open.value]);
  const close = () => {
    open.value = false;
    button.current?.focus();
  };
  return (
    <div
      ref={box}
      class="relative"
      onKeyDown={(e) => {
        if (e.key !== "Escape" || !open.value) return;
        e.stopPropagation();
        close();
      }}
    >
      <button
        ref={button}
        type="button"
        aria-expanded={open.value}
        onClick={() => (open.value = !open.value)}
        class={
          props.class ??
          "flex h-9 cursor-pointer items-center gap-2 rounded-lg border border-line-strong bg-surface px-3 text-[0.8125rem] whitespace-nowrap text-muted hover:text-text"
        }
      >
        {props.label}
      </button>
      {open.value && (
        <div
          style={{ left: `${shift.value}px` }}
          class={`absolute z-20 flex max-h-[min(28rem,60dvh)] w-72 flex-col gap-3 overflow-y-auto rounded-xl border border-line-strong bg-surface p-2 shadow-lg ${props.up ? "bottom-full mb-1" : "top-full mt-1"}`}
        >
          {props.children(close)}
        </div>
      )}
    </div>
  );
}
