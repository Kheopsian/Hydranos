import { ArrowDown, ArrowUp, Plus } from "lucide-preact";
import { live, status } from "../api/stream";
import { bytes, count, speed, uptime } from "../format";
import { languageFailed, t } from "../i18n";
import { addFiles } from "../state/add";
import { hoard } from "../state/hoard";
import { byRole, ROLES } from "../state/roles";
import { page } from "../state/route";
import { GROUPS } from "./pages";
import { Search } from "./search";

const labels = new Map(GROUPS.flatMap((g) => g.items).map((i) => [i.page, i.label]));

function Traffic(props: { up: boolean; rate: number; today: number; total: number }) {
  const Icon = props.up ? ArrowUp : ArrowDown;
  return (
    <div title={t("header.today_hint")} class="whitespace-nowrap tabular-nums">
      <p class="flex items-center gap-1.5 text-[0.8125rem] leading-[1.125rem] font-semibold">
        <Icon
          size={15}
          class={props.up ? "text-good" : "text-muted"}
          aria-label={t(props.up ? "header.upload" : "header.download")}
        />
        {speed(props.rate)}
      </p>
      <p class="text-2xs text-muted">
        {t("header.today", { size: bytes(props.today) })} ·{" "}
        {t("header.total", { size: bytes(props.total) })}
      </p>
    </div>
  );
}

export function Header() {
  const s = status.value;
  const roles = s && byRole(s.engines);
  const role = ROLES.find((r) => r === page.value);
  // The engines are those of this instance; the Hoard list has the other nodes too.
  const torrents = role && roles && ((role === "hoard" ? hoard.total.value : null) ?? roles[role].torrents);
  const kept = role === "hoard" && hoard.filters.value.length && !hoard.stale.value ? hoard.filtered.value : null;
  return (
    <>
      <header class="flex h-14 shrink-0 items-center gap-3.5 border-b border-line px-4 wide:h-16 wide:px-5">
        <div class="flex min-w-0 flex-1 flex-col md:flex-row md:items-baseline md:gap-3.5">
          <h1 class="truncate text-lg leading-6 font-semibold md:text-xl">
            {t(labels.get(page.value) ?? "nav.more")}
          </h1>
          {s && roles && (
            <p class="truncate text-xs text-muted md:text-[0.8125rem]">
              {typeof torrents === "number"
                ? kept !== null
                  ? t("header.torrents_of", { count: torrents, kept: count(kept), n: count(torrents) })
                  : t("header.torrents", { count: torrents, n: count(torrents) })
                : t("header.uptime", { time: uptime(s.uptime) })}
            </p>
          )}
        </div>
        <Search />
        {s && roles && (
          <div class="hidden gap-5 md:flex">
            <Traffic
              up
              rate={roles.race.upload + roles.hoard.upload}
              today={s.day_uploaded}
              total={s.baseline.global_uploaded}
            />
            <Traffic
              up={false}
              rate={roles.race.download + roles.hoard.download}
              today={s.day_downloaded}
              total={s.baseline.global_downloaded}
            />
          </div>
        )}
        <button
          type="button"
          aria-label={t("add.go")}
          onClick={() => void addFiles()}
          class="flex h-11 w-11 shrink-0 cursor-pointer items-center justify-center gap-1.5 rounded-lg bg-accent text-[0.8125rem] font-semibold whitespace-nowrap text-on-accent hover:brightness-110 md:h-9 md:w-auto md:px-3.5"
        >
          <span class="max-md:hidden">{t("add.go")}</span>
          <Plus size={16} aria-hidden="true" />
        </button>
      </header>
      <div role="status">
        {!live.value && (
          <p class="bg-alert px-4 py-2 text-[0.8125rem] text-on-alert wide:px-5">{t("stream.lost")}</p>
        )}
        {languageFailed.value && (
          <p class="bg-alert px-4 py-2 text-[0.8125rem] text-on-alert wide:px-5">{t("language.failed")}</p>
        )}
      </div>
    </>
  );
}
