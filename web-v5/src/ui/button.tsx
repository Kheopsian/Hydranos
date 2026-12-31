import type { ComponentChildren } from "preact";

export function Button(props: {
  children: ComponentChildren;
  type?: "button" | "submit";
  disabled?: boolean;
  onClick?: () => void;
}) {
  return (
    <button
      type={props.type ?? "button"}
      disabled={props.disabled}
      onClick={props.onClick}
      class="h-11 w-full cursor-pointer rounded-lg bg-accent px-4 font-semibold text-on-accent hover:brightness-110 disabled:cursor-default disabled:opacity-60"
    >
      {props.children}
    </button>
  );
}

/** The look of a button in a page, beside a text or in its header. */
export const BUTTON =
  "h-11 shrink-0 cursor-pointer rounded-lg border border-line-strong px-3 text-[0.8125rem] font-semibold hover:bg-raised aria-disabled:cursor-default aria-disabled:opacity-60 md:h-8.5";
