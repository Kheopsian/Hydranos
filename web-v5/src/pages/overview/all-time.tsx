import type { Records, Status } from "../../api/types";
import { bytes, decimal, longDate, PIB } from "../../format";
import { t } from "../../i18n";
import { Card } from "../../ui/card";

export function AllTime({ s, records }: { s: Status; records: Records | null }) {
  const { global_uploaded: up, global_downloaded: down } = s.baseline;
  // From the live counter, so that the bar and the figure cannot disagree.
  const next = Math.floor(up / PIB) + 1;
  const done = up / PIB - (next - 1);
  const eta = records?.next_pib === next ? records.next_eta_date : undefined;
  return (
    <Card label={t("overview.all_time")} class="order-2 gap-3 lg:order-none">
      <p class="flex flex-wrap items-baseline gap-x-3 text-muted">
        <span class="text-2xl leading-8 font-bold text-text tabular-nums">{bytes(up)}</span>
        {t("overview.uploaded_ratio", { ratio: decimal(down > 0 ? up / down : null) })}
      </p>
      <div
        role="progressbar"
        aria-label={t("overview.milestone_progress", { n: next })}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={Math.floor(done * 100)}
        class="h-2.5 overflow-hidden rounded-full bg-line"
      >
        <div class="h-full rounded-full bg-milestone" style={{ width: `${done * 100}%` }} />
      </div>
      <p class="font-semibold text-milestone">
        {eta
          ? t("overview.milestone_eta", { n: next, date: longDate(eta) })
          : t("overview.milestone_left", { size: bytes(next * PIB - up), n: next })}
      </p>
    </Card>
  );
}
