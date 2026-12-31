import type { Ref } from "preact";

/** A bordered field of one line. Its name is a label of its own, or `name`. */
export function TextInput(props: {
  value: string;
  onInput: (value: string) => void;
  type?: "text" | "search" | "password";
  id?: string;
  /** Read out where no label is on screen. */
  name?: string;
  placeholder?: string;
  describedby?: string;
  /** The id of a list to choose from. */
  list?: string;
  invalid?: boolean;
  autofocus?: boolean;
  /** A phone shows its keys for figures. */
  decimal?: boolean;
  box?: Ref<HTMLInputElement>;
  class?: string;
}) {
  return (
    <input
      ref={props.box}
      id={props.id}
      type={(props.type ?? "text") as "text"}
      aria-label={props.name}
      aria-describedby={props.describedby}
      placeholder={props.placeholder}
      list={props.list}
      autofocus={props.autofocus}
      inputMode={props.decimal ? "decimal" : undefined}
      aria-invalid={props.invalid}
      autocomplete={props.type === "password" ? "new-password" : "off"}
      autocapitalize="none"
      spellcheck={false}
      value={props.value}
      onInput={(e) => props.onInput(e.currentTarget.value)}
      class={`h-11 min-w-0 rounded-md border border-line-strong bg-page px-2.5 text-base aria-invalid:border-bad md:h-8 md:text-[0.8125rem] ${props.class ?? "w-full"}`}
    />
  );
}
