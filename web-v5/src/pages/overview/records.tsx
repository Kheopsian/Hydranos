import type { Records as RecordsAnswer } from "../../api/types";
import { count, figure, shortDate } from "../../format";
import { type Key, t } from "../../i18n";
import { Card, CardTitle, Row } from "../../ui/card";

const RECORD_NAMES: Record<string, Key> = {
  "Peak upload": "record.peak_upload",
  "Peak download": "record.peak_download",
  "Peak swarm peers": "record.peak_swarm_peers",
  "Best upload day": "record.best_upload_day",
  "Peak live seeds": "record.peak_live_seeds",
  "Best line test": "record.best_line_test",
};

/** Those something was done for. The daemon keeps two decimals and sends zeros too: what is under 0.01 is one. */
export const reached = (all: RecordsAnswer["records"]) => all.filter((r) => r.value > 0);

export function Records({ records, failed }: { records: RecordsAnswer | null; failed: boolean }) {
  const rows = reached(records?.records ?? []);
  return (
    <Card class="order-5 flex-1 lg:order-none">
      <CardTitle>{t("overview.records")}</CardTitle>
      {rows.length > 0 ? (
        <dl class="flex flex-1 flex-col">
          {rows.map((r) => {
            const name = RECORD_NAMES[r.label];
            return (
              <Row
                key={r.label}
                label={name ? t(name) : r.label}
                note={shortDate(r.date)}
                value={r.unit ? `${figure(r.value)} ${r.unit}` : count(r.value)}
              />
            );
          })}
        </dl>
      ) : (
        (records || failed) && (
          <p class="border-t border-line pt-2 text-muted">
            {t(records ? "overview.records_empty" : "overview.records_error")}
          </p>
        )
      )}
    </Card>
  );
}
