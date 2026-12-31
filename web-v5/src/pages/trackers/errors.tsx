import { useSignal } from "@preact/signals";
import { useEffect } from "preact/hooks";
import { count, uptime } from "../../format";
import { t } from "../../i18n";
import { type Faults, readFaults } from "../../state/announce";
import { cleaned, once } from "../../state/detail";
import { libraries } from "../../state/libraries";
import { mask } from "../../state/private";
import { linkTo } from "../../state/route";
import { Dialog } from "../../ui/dialog";
import { faultWords, nameOf, roleOf } from ".";

/** What a tracker answered in the last hour, in its own words. */
export function ErrorsDialog({ host, name, onClose }: { host: string; name: string; onClose: () => void }) {
  const read = useSignal<Faults | "failed" | null>(null);
  const ask = () => {
    read.value = null;
    readFaults(host).then(
      (got) => (read.value = got),
      () => (read.value = "failed"),
    );
  };
  useEffect(ask, []);
  const now = read.value;
  /**
   * The list its engine is in, with the torrents whose last announce failed that
   * way. The daemon filters on the first tracker of each one.
   */
  const show = (engine: string, classes: readonly string[]) => {
    const role = roleOf(engine);
    libraries[role].list.filterBy([
      { field: "tracker", value: host },
      ...classes.map((value) => ({ field: "error_class" as const, value })),
    ]);
    location.hash = linkTo(role);
  };
  return (
    <Dialog title={t("trackers.errors_title", { host: name })} onClose={onClose}>
      <div class="flex flex-col gap-4 text-[0.8125rem]">
        {now === null ? (
          <p class="text-muted">{t("add.reading")}</p>
        ) : now === "failed" ? (
          <p>
            {t("trackers.errors_unread")}{" "}
            <button type="button" onClick={ask} class="cursor-pointer font-semibold text-accent hover:underline">
              {t("common.retry")}
            </button>
          </p>
        ) : !now.engines.length ? (
          <p>{t("trackers.errors_none")}</p>
        ) : (
          now.engines.flatMap(({ engine, classes }) =>
            classes.map((kind) => {
              const lists = [...new Set(kind.samples.map((s) => s.list_class).filter(Boolean))];
              return (
                <section key={`${engine} ${kind.class}`}>
                  <div class="flex flex-wrap items-baseline justify-between gap-x-3">
                    <h3 class="font-semibold">
                      {t("trackers.on_engine", { what: faultWords(kind.class, kind.count), engine: nameOf(engine) })}
                    </h3>
                    {lists.length > 0 && (
                      <button
                        type="button"
                        onClick={() => show(engine, lists)}
                        class="h-11 cursor-pointer font-semibold text-accent hover:underline md:h-6"
                      >
                        {t("trackers.show_torrents")}
                      </button>
                    )}
                  </div>
                  <ul class="pt-1">
                    {kind.samples.map((s, i) => (
                      <li key={i} class="border-t border-line py-1.5 first:border-t-0">
                        <p class="wrap-anywhere">{mask.text(once(cleaned(s.message)))}</p>
                        <p class="truncate text-xs text-muted" title={mask.name(s.name)}>
                          {[
                            t("trackers.times", { count: s.count, n: count(s.count) }),
                            s.ago_mins > 0 ? t("trackers.ago", { time: uptime(s.ago_mins * 60) }) : t("trackers.just_now"),
                            mask.name(s.name),
                          ]
                            .filter(Boolean)
                            .join(", ")}
                        </p>
                      </li>
                    ))}
                  </ul>
                </section>
              );
            }),
          )
        )}
        {now && now !== "failed" && now.engines.length > 0 && <p class="text-xs text-muted">{t("trackers.show_note")}</p>}
      </div>
    </Dialog>
  );
}
