import { useId } from "preact/hooks";
import { t } from "../i18n";

/** Files to leave out by name, one on each line. */
export function SkipRules({ value, hint, onInput }: { value: string; hint: string; onInput: (value: string) => void }) {
  const id = useId();
  return (
    <div>
      <label for={id} class="mb-1 block font-semibold">
        {t("file.rules")}
      </label>
      <textarea
        id={id}
        rows={3}
        wrap="off"
        spellcheck={false}
        autocomplete="off"
        autocapitalize="none"
        aria-describedby={`${id}-hint`}
        placeholder={"*sample*\n*.nfo"}
        value={value}
        onInput={(e) => onInput(e.currentTarget.value)}
        class="block w-full resize-y rounded-md border border-line-strong bg-page p-2.5 text-base md:text-[0.8125rem]"
      />
      <p id={`${id}-hint`} class="pt-1 text-xs text-muted">
        {hint}
      </p>
    </div>
  );
}
