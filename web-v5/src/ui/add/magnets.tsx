import { Magnet as MagnetIcon, RotateCw, X } from "lucide-preact";
import { useEffect, useRef } from "preact/hooks";
import { count } from "../../format";
import { t } from "../../i18n";
import {
  forgetMagnet,
  type Magnet,
  magnets,
  magnetsUnread,
  magnetTrouble,
  retryMagnet,
  waitOf,
  watchMagnets,
} from "../../state/magnets";
import { mask } from "../../state/private";

function say(magnet: Magnet): string {
  if (magnet.state === "failed") return t("magnet.failed", { why: magnet.error });
  const wait = waitOf(magnet);
  if (wait === null) return magnet.error ? t("magnet.asking_again", { why: magnet.error }) : t("magnet.asking");
  return t("magnet.again", { count: wait, n: count(wait), why: magnet.error });
}

const BUTTON = "flex h-11 w-11 shrink-0 cursor-pointer items-center justify-center text-muted hover:text-text md:w-9";

/** The magnets that are not torrents yet. Nothing while there are none. `spare` gets the focus when the last one goes. */
export function Magnets({ spare }: { spare: string }) {
  useEffect(watchMagnets, []);
  const box = useRef<HTMLUListElement>(null);
  /** The row that has the focus. Its button may go away with it. */
  const held = useRef<number | null>(null);
  useEffect(() => {
    if (held.current === null || document.activeElement !== document.body) return;
    const rows = box.current?.querySelectorAll<HTMLElement>("[data-out]") ?? [];
    (rows[Math.min(held.current, rows.length - 1)] ?? document.getElementById(spare))?.focus();
  }, [magnets.value]);
  if (!magnets.value.length) return null;
  return (
    <section aria-labelledby="magnets" class="mt-4">
      <h3 id="magnets" class="mb-1 text-xs font-semibold text-muted">
        {t("magnet.title")}
      </h3>
      <ul ref={box} class="max-h-60 overflow-y-auto rounded-lg border border-line">
        {magnets.value.map((magnet, i) => (
          <li key={magnet.info_hash} onFocusIn={() => (held.current = i)} class="flex items-center border-t border-line pl-3 first:border-t-0">
            <MagnetIcon size={16} class="shrink-0 text-muted" aria-hidden="true" />
            <div class="min-w-0 flex-1 py-1.5 pl-2.5">
              <p class="truncate text-[0.8125rem] font-semibold" title={mask.name(magnet.name)}>
                {mask.name(magnet.name)}
              </p>
              <p class={`text-xs wrap-anywhere ${magnet.state === "failed" ? "text-bad" : "text-muted"}`}>{say(magnet)}</p>
            </div>
            {magnet.state === "failed" && (
              <button
                type="button"
                aria-label={t("magnet.retry", { name: mask.name(magnet.name) })}
                title={t("magnet.retry_short")}
                onClick={() => void retryMagnet(magnet)}
                class={BUTTON}
              >
                <RotateCw size={15} aria-hidden="true" />
              </button>
            )}
            <button
              type="button"
              data-out
              aria-label={t("magnet.forget", { name: mask.name(magnet.name) })}
              title={t("magnet.forget_short")}
              onClick={() => void forgetMagnet(magnet)}
              class={BUTTON}
            >
              <X size={15} aria-hidden="true" />
            </button>
          </li>
        ))}
      </ul>
      <p role="alert" class="mt-1 text-xs text-bad empty:hidden">
        {(magnetTrouble.value && mask.text(magnetTrouble.value)) ?? (magnetsUnread.value && t("magnet.unread"))}
      </p>
    </section>
  );
}
