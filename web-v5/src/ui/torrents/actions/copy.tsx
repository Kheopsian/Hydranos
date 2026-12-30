import { useSignal } from "@preact/signals";
import { Check } from "lucide-preact";
import { useEffect, useRef } from "preact/hooks";
import { type Key, t } from "../../../i18n";
import type { Picked } from "../../../state/selection";
import { copy } from "../../copy";
import { MENU_ITEM } from "../../menu";

/** What can be copied of one torrent. */
export function CopyChoice({ row, close }: { row: Picked; close: () => void }) {
  const done = useSignal<{ label: Key; ok: boolean } | null>(null);
  const lines: readonly [Key, string][] = [
    ["torrent.name", row.name],
    ["copy.hash", row.hash],
    ["copy.magnet", `magnet:?xt=urn:btih:${row.hash}&dn=${encodeURIComponent(row.name)}`],
    ["copy.folder", row.folder],
  ];
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => () => clearTimeout(timer.current), []);
  const press = async (label: Key, text: string) => {
    const ok = await copy(text);
    done.value = { label, ok };
    clearTimeout(timer.current);
    if (ok) timer.current = setTimeout(close, 700);
  };
  return (
    <>
      <ul>
        {lines.map(([label, text]) => (
          <li key={label}>
            <button type="button" title={text} onClick={() => void press(label, text)} class={MENU_ITEM}>
              <span class="flex-1">{t(label)}</span>
              {done.value?.ok && done.value.label === label && (
                <Check size={15} class="text-accent" aria-hidden="true" />
              )}
            </button>
          </li>
        ))}
      </ul>
      <p role="status" class={done.value?.ok === false ? "px-2 pb-1 text-xs text-bad" : "sr-only"}>
        {done.value && t(done.value.ok ? "copy.done" : "copy.failed")}
      </p>
    </>
  );
}
