import { useId } from "preact/hooks";
import { t } from "../i18n";
import { isPrivate, mask } from "../state/private";
import { amountOf, DURATIONS, SIZES, type Wrong } from "../state/workflows";
import { TextInput } from "./text-input";

export type Wrongs = ReadonlyMap<number | string, Wrong>;
export const PICK =
  "h-11 min-w-0 cursor-pointer rounded-md border border-line-strong bg-page px-2 text-base aria-invalid:border-bad md:h-8 md:text-[0.8125rem]";

/** What is wrong with a field, or what to know of it. */
export function Fault({ id, wrong, hint }: { id: string; wrong?: Wrong; hint?: string }) {
  if (!wrong && !hint) return null;
  return (
    <p id={id} class={`pt-1 text-xs ${wrong ? "text-bad" : "text-muted"}`}>
      {wrong ? t(`wf.wrong_${wrong}`) : hint}
    </p>
  );
}

/** A number and its unit, which are one value. */
export function Amount(props: {
  kind: "duration" | "size";
  name: string;
  value: string;
  invalid?: boolean;
  describedby?: string;
  /** Of bytes per second. */
  rate?: boolean;
  /** Only these. */
  units?: readonly string[];
  onInput: (value: string) => void;
}) {
  const { kind, value, onInput } = props;
  const [n, unit] = amountOf(value, kind);
  const units: readonly string[] = props.units ?? (kind === "duration" ? (Object.keys(DURATIONS) as (keyof typeof DURATIONS)[]) : SIZES);
  return (
    <span class="flex min-w-0 gap-1.5">
      <TextInput
        name={props.name}
        value={n}
        invalid={props.invalid}
        describedby={props.describedby}
        decimal
        // What is no digit would be read as a unit.
        onInput={(typed) => onInput(typed.replace(",", ".").replace(/[^\d.]/g, "") + unit)}
        class="w-20 text-right tabular-nums"
      />
      <select aria-label={t("wf.unit")} value={unit} onChange={(e) => onInput(n + e.currentTarget.value)} class={PICK}>
        {units.map((u) => (
          <option key={u} value={u}>
            {u in DURATIONS ? t(`wf.unit_${u as keyof typeof DURATIONS}`) : props.rate ? `${u}/s` : u}
          </option>
        ))}
      </select>
    </span>
  );
}

/** One of a list. A value that is not in it stays shown: saving must not change it unseen. */
export function Pick(props: {
  name: string;
  /** Null when nothing is chosen yet. */
  value: string | null;
  options: readonly { value: string; label: string }[];
  /** What an empty value is called, where it is one. */
  none?: string;
  invalid?: boolean;
  describedby?: string;
  onChange: (value: string) => void;
  /** The stand-in of a value that is not among the options, in private mode. */
  masked?: (value: string) => string;
  class?: string;
}) {
  const { value, options, none } = props;
  // A select has only texts: one that no value can be stands for "not yet".
  const unset = "\n";
  const lost = value && !options.some((o) => o.value === value);
  return (
    <select
      aria-label={props.name}
      aria-invalid={props.invalid}
      aria-describedby={props.describedby}
      value={value === null || (value === "" && !none) ? unset : value}
      onChange={(e) => props.onChange(e.currentTarget.value)}
      class={`${PICK} ${props.class ?? ""}`}
    >
      {(value === null || (value === "" && !none)) && (
        <option value={unset} disabled>
          {t("wf.choose")}
        </option>
      )}
      {none && <option value="">{none}</option>}
      {lost && <option value={value}>{t("wf.lost", { name: (props.masked ?? mask.text)(value) })}</option>}
      {options.map((o) => (
        <option key={o.value} value={o.value}>
          {o.label}
        </option>
      ))}
    </select>
  );
}

/** A text, with those that are known to choose from. */
export function Suggest(props: {
  name: string;
  value: string;
  options: readonly string[];
  invalid?: boolean;
  describedby?: string;
  onChange: (value: string) => void;
  class?: string;
}) {
  const id = useId();
  return (
    <>
      <TextInput list={id} name={props.name} value={props.value} invalid={props.invalid} describedby={props.describedby} onInput={props.onChange} class={props.class} />
      <datalist id={id}>
        {!isPrivate.value && props.options.map((value) => (
          <option key={value} value={value} />
        ))}
      </datalist>
    </>
  );
}
