import { useSignal } from "@preact/signals";
import { TriangleAlert } from "lucide-preact";
import { useEffect } from "preact/hooks";
import { bytes, percent } from "../format";
import { t } from "../i18n";
import { type Disk, diskName, disks, disksFailed, readDisks } from "../state/disks";
import { every } from "../state/drain";
import { mask } from "../state/private";
import { phone } from "../state/screen";

const EVERY_MS = 30_000;
const FULL = 0.9;

/** The disks the hoard engines keep torrents on, over their list. */
export function HoardDisks() {
  useEffect(() => every(readDisks, EVERY_MS), []);
  const all = useSignal(false);
  const found = disks.value ?? [];
  const few = phone.value ? 1 : 3;
  const more = found.length - few;
  return (
    <>
      {disksFailed.value && <p class="shrink-0 text-[0.8125rem] text-muted">{t("disks.unread")}</p>}
      {found.length > 0 && (
        <section aria-label={t("disks.title")} class="flex shrink-0 items-start gap-x-4 rounded-xl border border-line bg-surface px-3.5 py-2 text-[0.8125rem]">
          {/* One or two disks take the room of three: their folders are long. */}
          <ul class={`grid max-h-[30dvh] min-w-0 flex-1 gap-x-6 gap-y-2 overflow-y-auto ${found.length > 2 ? "md:grid-cols-3" : "md:grid-cols-2"}`}>
            {(all.value ? found : found.slice(0, few)).map((disk) => (
              <One key={diskName(disk)} disk={disk} />
            ))}
          </ul>
          {more > 0 && (
            <button type="button" aria-expanded={all.value} onClick={() => (all.value = !all.value)} class="h-11 shrink-0 cursor-pointer font-semibold text-accent hover:underline md:h-8">
              {all.value ? t("disks.fewer") : t("disks.more", { count: more })}
            </button>
          )}
        </section>
      )}
    </>
  );
}

function One({ disk }: { disk: Disk }) {
  const { available, used = 0, total = 0, free = 0 } = disk;
  const share = total ? Math.min(1, used / total) : 0;
  const full = share >= FULL;
  const name = mask.folder(diskName(disk));
  return (
    <li class="min-w-0 py-1">
      <p class="flex items-baseline gap-2">
        <span title={name} class="min-w-0 flex-1 truncate font-semibold">
          {name}
        </span>
        {available ? (
          <span class="shrink-0 text-muted tabular-nums">
            <span class={full ? "font-semibold text-warn" : ""}>{percent(share)}</span> · {t("drain.free", { size: bytes(free) })}
          </span>
        ) : (
          <span class="flex shrink-0 items-center gap-1.5 font-semibold text-bad">
            <TriangleAlert size={14} aria-hidden="true" />
            {t("disks.gone")}
          </span>
        )}
      </p>
      <div aria-hidden="true" class="mt-1 h-1.5 overflow-hidden rounded-full bg-raised">
        <div class={`h-full ${full ? "bg-warn" : "bg-hoard"}`} style={{ width: `${share * 100}%` }} />
      </div>
    </li>
  );
}
