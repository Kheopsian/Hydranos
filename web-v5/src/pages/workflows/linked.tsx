import { count } from "../../format";
import { t } from "../../i18n";
import { links } from "../../state/workflows";

/** Rules on hardlinks see only the torrents whose files were looked at. */
export function Linked() {
  const known = links.value;
  if (!known?.catalogue) return null;
  const { catalogue, measured, data_missing: gone, partly_missing: partly } = known;
  return (
    <p class="text-xs text-muted">
      {measured >= catalogue ? t("wf.links_all") : t("wf.links", { n: count(measured), total: count(catalogue) })}
      {gone > 0 && ` ${t("wf.links_gone", { count: gone, n: count(gone) })}`}
      {partly > 0 && ` ${t("wf.links_partly", { count: partly, n: count(partly) })}`}
    </p>
  );
}
