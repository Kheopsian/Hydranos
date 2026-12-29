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
