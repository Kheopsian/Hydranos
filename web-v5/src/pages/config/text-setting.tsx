import { useId } from "preact/hooks";
import { t } from "../../i18n";
import type { ConfigPart } from "../../state/config-part";
import { Setting } from "./section";

/** A text of a part of Config, with what is wrong with it. */
export function TextSetting(props: { of: ConfigPart; field: string; name: string; hint?: string; secret?: boolean; figures?: boolean; placeholder?: string }) {
  const { of, field, hint, secret, figures } = props;
  const id = useId();
  const wrong = of.wrong.value.get(field);
  return (
    <Setting
      name={props.name}
      hint={hint}
      labels={id}
      note={
        wrong && (
          <p id={`${id}-wrong`} class="text-xs text-bad">
            {t(wrong)}
          </p>
        )
      }
    >
      <input
        id={id}
        type={(secret ? "password" : "text") as "text"}
        value={String(of.form.value[field] ?? "")}
        placeholder={props.placeholder}
        inputMode={figures ? "numeric" : undefined}
        autocomplete={secret ? "new-password" : "off"}
        autocapitalize="none"
        spellcheck={false}
        aria-invalid={wrong !== undefined}
        aria-describedby={`${hint ? `${id}-hint` : ""} ${wrong ? `${id}-wrong` : ""}`.trim() || undefined}
        onInput={(e) => of.set(field, e.currentTarget.value)}
        class={`h-11 min-w-0 rounded-md border border-line-strong bg-page px-2.5 text-base aria-invalid:border-bad md:h-8.5 md:text-[0.8125rem] ${figures ? "w-24 text-right tabular-nums" : "w-full md:w-72"}`}
      />
    </Setting>
  );
}
