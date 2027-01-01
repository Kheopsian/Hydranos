import { ChevronDown } from "lucide-preact";
import { type Key, t } from "../../i18n";
import type { SortKey, TorrentList } from "../../state/list";

/** The orders a phone offers: its rows have no column titles to press. */
const CHOICES: readonly { key: SortKey; ascending: boolean; label: Key }[] = [
  { key: "added_time", ascending: false, label: "sort.added_time_desc" },
  { key: "added_time", ascending: true, label: "sort.added_time_asc" },
  { key: "name", ascending: true, label: "sort.name_asc" },
  { key: "total_size", ascending: false, label: "sort.total_size_desc" },
  { key: "upload_rate", ascending: false, label: "sort.upload_rate_desc" },
  { key: "ratio", ascending: false, label: "sort.ratio_desc" },
  { key: "ratio", ascending: true, label: "sort.ratio_asc" },
];

export function SortMenu({ list }: { list: TorrentList }) {
  const { key, ascending } = list.sort.value;
  const now = CHOICES.findIndex((c) => c.key === key && c.ascending === ascending);
  return (
    <div class="relative min-w-0 self-start">
      <select
        aria-label={t("sort.by")}
        value={now}
        onChange={(e) => {
          const next = CHOICES[Number(e.currentTarget.value)];
          if (next) list.sortBy({ key: next.key, ascending: next.ascending });
        }}
        class="h-11 max-w-full cursor-pointer appearance-none text-ellipsis rounded-full border border-line-strong bg-page pr-9 pl-3.5 text-[0.8125rem] font-semibold text-muted"
      >
        {/* An order chosen on a wider screen that this menu does not offer. */}
        {now < 0 && <option value={-1}>{t("sort.by")}</option>}
        {CHOICES.map((c, i) => (
          <option key={c.label} value={i}>
            {t(c.label)}
          </option>
        ))}
      </select>
      <ChevronDown
        size={14}
        aria-hidden="true"
        class="pointer-events-none absolute top-1/2 right-3.5 -translate-y-1/2 text-muted"
      />
    </div>
  );
}
