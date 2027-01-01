import { useSignal } from "@preact/signals";
import { FolderOpen } from "lucide-preact";
import { useEffect } from "preact/hooks";
import { t } from "../i18n";
import { foldersUnder } from "../state/categories";
import { isPrivate } from "../state/private";
import { Browse } from "./browse";

/** A path on the server, typed or found among its folders. Its hint is `id`-hint. */
export function Folder(props: { id: string; /** Where it has no label on screen. */ name?: string; value: string; placeholder?: string; invalid: boolean; autofocus?: boolean; onInput: (value: string) => void }) {
  const { id, value } = props;
  const browsing = useSignal(false);
  const there = useSignal<readonly string[]>([]);
  const parent = value.slice(0, value.lastIndexOf("/") + 1);
  useEffect(() => {
    let late = false;
    if (parent)
      foldersUnder(parent).then(
        (got) => !late && (there.value = got),
        () => !late && (there.value = []),
      );
    return () => (late = true);
  }, [parent]);
  return (
    <div class="w-full min-w-0">
      <div class="flex gap-1.5">
        <input
          id={id}
          list={`${id}-there`}
          value={value}
          autofocus={props.autofocus}
          placeholder={props.placeholder}
          aria-label={props.name}
          aria-invalid={props.invalid}
          aria-describedby={`${id}-hint`}
          autocomplete="off"
          autocapitalize="none"
          spellcheck={false}
          onInput={(e) => props.onInput(e.currentTarget.value)}
          class="h-11 w-full min-w-0 rounded-md border border-line-strong bg-page px-2.5 text-base aria-invalid:border-bad md:h-9 md:text-[0.8125rem]"
        />
        <button
          type="button"
          aria-label={t("browse.open")}
          title={t("browse.open")}
          aria-expanded={browsing.value}
          onClick={() => (browsing.value = !browsing.value)}
          class="flex h-11 w-11 shrink-0 cursor-pointer items-center justify-center rounded-md border border-line-strong text-muted hover:text-text md:h-9 md:w-9"
        >
          <FolderOpen size={16} aria-hidden="true" />
        </button>
      </div>
      <datalist id={`${id}-there`}>
        {!isPrivate.value && there.value.map((path) => (
          <option key={path} value={path} />
        ))}
      </datalist>
      {browsing.value && (
        <Browse
          from={value}
          onUse={(path) => {
            browsing.value = false;
            props.onInput(path);
            document.getElementById(id)?.focus();
          }}
        />
      )}
    </div>
  );
}
