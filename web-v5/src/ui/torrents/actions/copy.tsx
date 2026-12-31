import { useSignal } from "@preact/signals";
import { Check } from "lucide-preact";
import { useEffect, useRef } from "preact/hooks";
import { t } from "../../../i18n";
import type { Picked } from "../../../state/selection";
import { isPrivate } from "../../../state/private";
import { copy } from "../../copy";
import { MENU_ITEM } from "../../menu";

interface Line {
  label: string;
  text: string;
  /** Not shown, only copied. */
  secret?: boolean;
}

export function CopyLines({ lines, close }: { lines: readonly Line[]; close: () => void }) {
  const done = useSignal<{ at: number; ok: boolean } | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => () => clearTimeout(timer.current), []);
  const press = async (at: number, text: string) => {
    const ok = await copy(text);
    done.value = { at, ok };
    clearTimeout(timer.current);
    if (ok) timer.current = setTimeout(close, 700);
  };
  return (
    <>
      <ul>
        {lines.map(({ label, text, secret }, i) => (
          <li key={i}>
            <button type="button" title={secret || isPrivate.value ? undefined : text} onClick={() => void press(i, text)} class={MENU_ITEM}>
              <span class="min-w-0 flex-1 truncate">{label}</span>
              {done.value?.ok && done.value.at === i && <Check size={15} class="text-accent" aria-hidden="true" />}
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

/** What can be copied of one torrent. */
export function CopyChoice({ row, close }: { row: Picked; close: () => void }) {
  const lines: readonly Line[] = [
    { label: t("torrent.name"), text: row.name },
    { label: t("copy.hash"), text: row.hash },
    { label: t("copy.magnet"), text: `magnet:?xt=urn:btih:${row.hash}&dn=${encodeURIComponent(row.name)}` },
    { label: t("copy.folder"), text: row.folder },
  ];
  return <CopyLines lines={lines} close={close} />;
}
