import { useId } from "preact/hooks";
import { t } from "../../i18n";
import type { ConfigPart } from "../../state/config-part";

/** The port of an engine, beside its other fields. */
export function PortField({ of, field }: { of: ConfigPart; field: string }) {
  const id = useId();
  const wrong = of.wrong.value.get(field);
  return (
    <>
      <label class="flex items-center gap-2">
        <span class="text-muted">{t("net.port")}</span>
        <input
          value={String(of.form.value[field] ?? "")}
          inputMode="numeric"
          autocomplete="off"
          aria-invalid={wrong !== undefined}
          aria-describedby={wrong && id}
          onInput={(e) => of.set(field, e.currentTarget.value.trim())}
          class="h-11 w-20 rounded-md border border-line-strong bg-page px-2.5 text-right text-base tabular-nums aria-invalid:border-bad md:h-8.5 md:text-[0.8125rem]"
        />
      </label>
      {wrong && (
        <p id={id} class="w-full text-xs text-bad md:text-right">
          {t(wrong)}
        </p>
      )}
    </>
  );
}
