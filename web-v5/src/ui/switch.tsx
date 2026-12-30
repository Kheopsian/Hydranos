import { useId } from "preact/hooks";

/** A setting that is on or off, with what it does under its name. */
export function Switch(props: {
  label: string;
  hint: string;
  on: boolean;
  /** Not known yet. */
  disabled?: boolean;
  onChange: (on: boolean) => void;
}) {
  const id = useId();
  return (
    <div class="flex items-center gap-4 border-t border-line py-2 first:border-t-0">
      <div class="min-w-0 flex-1">
        <p id={id} class="text-[0.8125rem] font-semibold">
          {props.label}
        </p>
        <p id={`${id}-hint`} class="text-xs text-muted">
          {props.hint}
        </p>
      </div>
      <Toggle on={props.on} labelledby={id} describedby={`${id}-hint`} disabled={props.disabled} onChange={props.onChange} />
    </div>
  );
}

/** The switch alone. */
export function Toggle(props: {
  on: boolean;
  name?: string;
  labelledby?: string;
  describedby?: string;
  disabled?: boolean;
  onChange: (on: boolean) => void;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={props.on}
      aria-label={props.name}
      aria-labelledby={props.labelledby}
      aria-describedby={props.describedby}
      disabled={props.disabled}
      onClick={() => props.onChange(!props.on)}
      class="group -m-1 flex h-11 w-11 shrink-0 cursor-pointer items-center justify-center disabled:cursor-default disabled:opacity-60 md:h-8"
    >
      <span class="flex h-5 w-8.5 rounded-full border border-line-strong bg-raised p-0.5 group-aria-checked:justify-end group-aria-checked:border-accent group-aria-checked:bg-accent">
        <span class="aspect-square h-full rounded-full bg-muted group-aria-checked:bg-on-accent" />
      </span>
    </button>
  );
}
