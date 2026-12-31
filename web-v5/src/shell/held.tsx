import { count } from "../format";
import { t } from "../i18n";
import { heldCount } from "../state/drain";
import type { Page } from "../state/route";

/** On Race, when torrents keep its disk full whatever the drain does. */
export function HeldDot({ page, class: at }: { page: Page; class: string }) {
  const n = page === "race" ? heldCount.value : 0;
  if (!n) return null;
  const said = t("drain.held", { count: n, n: count(n) });
  return (
    <span title={said} class={`size-2 shrink-0 rounded-full bg-warn ${at}`}>
      <span class="sr-only">{said}</span>
    </span>
  );
}
