import { useSignal } from "@preact/signals";
import { Eye, EyeOff } from "lucide-preact";
import { useId } from "preact/hooks";
import { t } from "../i18n";

export function Field(props: {
  label: string;
  value: string;
  onInput: (value: string) => void;
  autocomplete: string;
  secret?: boolean;
  autofocus?: boolean;
}) {
  const id = useId();
  const shown = useSignal(false);
  return (
    <div>
      <label for={id} class="mb-1.5 block font-semibold">
        {props.label}
      </label>
      <div class="flex h-11 items-center rounded-lg border border-line-strong bg-page focus-within:outline-2 focus-within:outline-accent">
        <input
          id={id}
          // Preact types one attribute set per input type, not a type that changes.
          type={(props.secret && !shown.value ? "password" : "text") as "text"}
          value={props.value}
          required
          autofocus={props.autofocus}
          autocomplete={props.autocomplete}
          autocapitalize="none"
          spellcheck={false}
          onInput={(e) => props.onInput(e.currentTarget.value)}
          class="h-full min-w-0 flex-1 bg-transparent px-3.5 text-base outline-none md:text-sm"
        />
        {props.secret && (
          <button
            type="button"
            aria-label={t(shown.value ? "sign_in.hide" : "sign_in.show")}
            onClick={() => (shown.value = !shown.value)}
            class="flex h-full w-11 cursor-pointer items-center justify-center rounded-lg text-muted hover:text-text"
          >
            {shown.value ? <EyeOff size={16} /> : <Eye size={16} />}
          </button>
        )}
      </div>
    </div>
  );
}
