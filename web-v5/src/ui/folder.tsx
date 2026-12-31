import { useSignal } from "@preact/signals";
import { useEffect } from "preact/hooks";
import { foldersUnder } from "../state/categories";
import { isPrivate } from "../state/private";

/** A path on the server, with the folders that are there to choose from. Its hint is `id`-hint. */
export function Folder(props: { id: string; /** Where it has no label on screen. */ name?: string; value: string; invalid: boolean; autofocus?: boolean; onInput: (value: string) => void }) {
  const { id, value } = props;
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
    <>
      <input
        id={id}
        list={`${id}-there`}
        value={value}
        autofocus={props.autofocus}
        aria-label={props.name}
        aria-invalid={props.invalid}
        aria-describedby={`${id}-hint`}
        autocomplete="off"
        autocapitalize="none"
        spellcheck={false}
        onInput={(e) => props.onInput(e.currentTarget.value)}
        class="h-11 w-full min-w-0 rounded-md border border-line-strong bg-page px-2.5 text-base aria-invalid:border-bad md:h-9 md:text-[0.8125rem]"
      />
      <datalist id={`${id}-there`}>
        {!isPrivate.value && there.value.map((path) => (
          <option key={path} value={path} />
        ))}
      </datalist>
    </>
  );
}
