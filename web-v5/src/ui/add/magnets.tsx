import { Magnet as MagnetIcon, RotateCw, X } from "lucide-preact";
import { useEffect } from "preact/hooks";
import { count } from "../../format";
import { t } from "../../i18n";
import { forgetMagnet, type Magnet, magnets, magnetTrouble, retryMagnet, waitOf, watchMagnets } from "../../state/magnets";

function say(magnet: Magnet): string {
  if (magnet.state === "failed") return t("magnet.failed", { why: magnet.error });
  const wait = waitOf(magnet);
  if (wait === null) return t("magnet.asking");
  return t("magnet.again", { count: wait, n: count(wait), why: magnet.error });
}

const BUTTON = "flex h-11 w-11 shrink-0 cursor-pointer items-center justify-center text-muted hover:text-text md:w-9";

/** The magnets that are not torrents yet. Nothing while there are none. */
export function Magnets() {
  useEffect(watchMagnets, []);
  if (!magnets.value.length) return null;
  return (
    <section aria-labelledby="magnets" class="mt-4">
      <h3 id="magnets" class="mb-1 text-xs font-semibold text-muted">
        {t("magnet.title")}
      </h3>
      <ul class="max-h-60 overflow-y-auto rounded-lg border border-line">
        {magnets.value.map((magnet) => (
          <li key={magnet.info_hash} class="flex items-center border-t border-line pl-3 first:border-t-0">
            <MagnetIcon size={16} class="shrink-0 text-muted" aria-hidden="true" />
            <div class="min-w-0 flex-1 py-1.5 pl-2.5">
              <p class="truncate text-[0.8125rem] font-semibold" title={magnet.name}>
                {magnet.name}
              </p>
              <p class={`text-xs wrap-anywhere ${magnet.state === "failed" ? "text-bad" : "text-muted"}`}>{say(magnet)}</p>
            </div>
            {magnet.state === "failed" && (
              <button
                type="button"
                aria-label={t("magnet.retry", { name: magnet.name })}
                title={t("magnet.retry_short")}
                onClick={() => void retryMagnet(magnet)}
                class={BUTTON}
              >
                <RotateCw size={15} aria-hidden="true" />
              </button>
            )}
            <button
              type="button"
              aria-label={t("magnet.forget", { name: magnet.name })}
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
        {magnetTrouble.value}
      </p>
    </section>
  );
}
