import { useId } from "preact/hooks";

/** A name on the left and its choices on the right. */
export function Select<V extends string>(props: {
  label: string;
  value: V;
  options: Readonly<Record<V, string>>;
  onChange: (value: V) => void;
}) {
  const id = useId();
  return (
    <div class="flex min-h-14 items-center gap-3.5 border-t border-line">
      <label for={id} class="min-w-0 flex-1">
        {props.label}
      </label>
      <select
        id={id}
        value={props.value}
        onChange={(e) => props.onChange(e.currentTarget.value as V)}
        class="h-10 w-40 cursor-pointer rounded-lg border border-line-strong bg-page px-2.5 text-base md:text-sm"
      >
        {Object.entries<string>(props.options).map(([value, name]) => (
          <option key={value} value={value}>
            {name}
          </option>
        ))}
      </select>
    </div>
  );
}
