import type { Status } from "../../api/types";
import { bytes, count } from "../../format";
import { t } from "../../i18n";
import { Card, CardTitle, Row } from "../../ui/card";

export function Storage({ s }: { s: Status }) {
  const { seeded_bytes, data_bytes, shared_bytes, missing_files } = s.storage;
  const own = data_bytes === null || shared_bytes === null ? null : data_bytes - shared_bytes;
  return (
    <Card class="order-4 lg:order-2">
      <CardTitle>{t("overview.storage")}</CardTitle>
      <dl class="flex flex-1 flex-col">
        <Row label={t("overview.storage.seed_size")} value={bytes(seeded_bytes)} />
        <Row label={t("overview.storage.on_disk")} value={bytes(data_bytes)} />
        <Row label={t("overview.storage.shared")} value={bytes(shared_bytes)} />
        <Row label={t("overview.storage.own")} value={bytes(own)} />
        <Row label={t("overview.storage.missing")} value={count(missing_files)} />
      </dl>
    </Card>
  );
}
