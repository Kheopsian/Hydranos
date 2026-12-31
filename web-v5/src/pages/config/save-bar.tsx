import { useEffect } from "preact/hooks";
import { type Key, named, t } from "../../i18n";
import { cards, changed, drafts, restart, restarting, saveFile, waiting } from "../../state/config";
import { BUTTON } from "../../ui/button";
import { useSaving } from "../../ui/saving";

const MAIN = "h-11 shrink-0 cursor-pointer rounded-lg bg-accent px-3 text-[0.8125rem] font-semibold text-on-accent hover:brightness-110 aria-disabled:cursor-default aria-disabled:opacity-60 md:h-8.5";
/** Names a few, and counts them past that. */
const FEW = 3;
const namesOf = (ids: readonly string[]) => {
  if (ids.length > FEW) return "";
  const all = cards.value?.flatMap((c) => c.settings) ?? [];
  return ids
    .map((id) => {
      const known = all.find((s) => s.id === id);
      const name = known?.about.text ?? known?.name ?? id.slice(id.lastIndexOf(".") + 1);
      return named(`set.${name}`, name);
    })
    .join(", ");
};
const counted = (key: Key, ids: readonly string[]) => {
  const names = namesOf(ids);
  return t(key, { count: ids.length }) + (names ? `${t("config.colon")} ${names}` : "");
};

/** What is not saved, and what waits for a restart. */
export function SaveBar() {
  const { busy, failed, reason, run } = useSaving();
  const now = changed.value;
  const wrong = now.filter((c) => "wrong" in c).length;
  const later = now.filter((c) => !c.setting.live).map((c) => c.setting.id);
  // What went wrong was about what was there then.
  useEffect(() => void (failed.value = false), [drafts.value]);
  const save = (then?: () => Promise<void>) =>
    wrong ||
    run(async () => {
      if (now.length) await saveFile();
      await then?.();
    });
  if (!now.length && !waiting.value.length && !restarting.value && !failed.value) return null;
  const off = busy.value || wrong > 0;
  return (
    <section aria-label={t("config.changes")} class="sticky -bottom-2 z-10 flex flex-wrap items-center gap-x-3 gap-y-2 rounded-xl border border-line-strong bg-raised px-3.5 py-3 text-[0.8125rem] shadow-lg">
      <div role="status" class="min-w-0 flex-1 basis-64">
        <p class="font-semibold">
          {restarting.value
            ? t("config.restarting")
            : wrong
              ? t("config.to_fix", { count: wrong })
              : now.length
                ? t("config.unsaved", { count: now.length })
                : counted("config.waiting", waiting.value)}
        </p>
        <p class="text-xs text-muted empty:hidden">
          {restarting.value ? t("config.restarting_about") : now.length ? later.length > 0 && counted("config.needs_restart", later) : t("config.waiting_about")}
        </p>
        {failed.value && <p class="pt-1 text-xs text-bad wrap-anywhere">{t(now.length ? "config.not_saved_why" : "config.not_restarted", { reason: reason.value })}</p>}
      </div>
      {!restarting.value && (
        <div class="flex flex-wrap items-center gap-2">
          {now.length > 0 && (
            <button type="button" aria-disabled={busy.value} onClick={() => !busy.value && (drafts.value = {})} class={BUTTON}>
              {t("config.discard")}
            </button>
          )}
          {now.length > 0 && (
            <button type="button" aria-disabled={off} onClick={() => void save()} class={later.length ? BUTTON : MAIN}>
              {t(later.length ? "config.save_later" : "config.save")}
            </button>
          )}
          {(later.length > 0 || !now.length) && (
            <button type="button" aria-disabled={off} onClick={() => void save(restart)} class={MAIN}>
              {t(now.length ? "config.save_restart" : "config.restart")}
            </button>
          )}
        </div>
      )}
    </section>
  );
}
