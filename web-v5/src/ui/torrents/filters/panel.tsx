import { t } from "../../../i18n";
import type { TorrentList } from "../../../state/list";
import { ClearAll, useKeptFocus } from "./bar";
import { Groups } from "./choices";
import { groups } from "./groups";

/** The filters beside the table, on a wide screen. */
export function FilterPanel({ list }: { list: TorrentList }) {
  const box = useKeptFocus<HTMLElement>(list);
  return (
    <aside
      ref={box}
      aria-label={t("filter.title")}
      class="-my-5 -ml-5 flex w-64 shrink-0 flex-col gap-3 overflow-y-auto border-r border-line px-2.5 py-4"
    >
      {list.filters.value.length > 0 && (
        <div class="px-2">
          <ClearAll list={list} />
        </div>
      )}
      <Groups list={list} groups={groups(list)} />
    </aside>
  );
}
