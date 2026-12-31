import { useEffect } from "preact/hooks";
import { type Key, named, t } from "../../i18n";
import { cards, changed, restart, restarting, saveFile, waiting } from "../../state/config";
import { BUTTON } from "../../ui/button";
import { useSaving } from "../../ui/saving";
import { discard, inOrder, PARTS, reread, typed } from "./parts";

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
  const parts = PARTS.filter((p) => p.changes.value.length);
  const count = parts.reduce((n, p) => n + p.changes.value.length, now.length);
  const wrong = parts.reduce((n, p) => n + p.wrong.value.size, now.filter((c) => "wrong" in c).length);
  const later = [...now.filter((c) => !c.setting.live).map((c) => c.setting.id), ...parts.filter((p) => p.later.value).map((p) => p.id)];
  // What went wrong was about what was there then.
  useEffect(() => void (failed.value = false), [typed.value]);
  const save = (then?: () => Promise<void>) =>
    wrong ||
    run(async () => {
      if (now.length) await saveFile();
      // One that fails leaves those before it saved, and what is not is still counted.
      try {
        for (const p of inOrder(parts)) await p.save();
      } finally {
        if (parts.length) await reread();
      }
      await then?.();
    });
  if (!count && !waiting.value.length && !restarting.value && !failed.value) return null;
  const off = busy.value || wrong > 0;
  return (
    <section aria-label={t("config.changes")} class="sticky -bottom-2 z-10 flex flex-wrap items-center gap-x-3 gap-y-2 rounded-xl border border-line-strong bg-raised px-3.5 py-3 text-[0.8125rem] shadow-lg">
      <div role="status" class="min-w-0 flex-1 basis-64">
        <p class="font-semibold">
          {restarting.value
            ? t("config.restarting")
            : wrong
              ? t("config.to_fix", { count: wrong })
              : count
                ? t("config.unsaved", { count })
                : counted("config.waiting", waiting.value)}
        </p>
        <p class="text-xs text-muted empty:hidden">
          {restarting.value ? t("config.restarting_about") : count ? later.length > 0 && counted("config.needs_restart", later) : t("config.waiting_about")}
        </p>
        {/* A part of it can be saved, and wait. */}
        {count > 0 && waiting.value.length > 0 && <p class="text-xs text-muted">{counted("config.waiting", waiting.value)}</p>}
        {failed.value && <p class="pt-1 text-xs text-bad wrap-anywhere">{t(count ? "config.not_saved_why" : "config.not_restarted", { reason: reason.value })}</p>}
      </div>
      {!restarting.value && (
        <div class="flex flex-wrap items-center gap-2">
          {count > 0 && (
            <button type="button" aria-disabled={busy.value} onClick={() => !busy.value && discard()} class={BUTTON}>
              {t("config.discard")}
            </button>
          )}
          {count > 0 && (
            <button type="button" aria-disabled={off} onClick={() => void save()} class={later.length ? BUTTON : MAIN}>
              {t(later.length ? "config.save_later" : "config.save")}
            </button>
          )}
          {(later.length > 0 || !count) && (
            <button type="button" aria-disabled={off} onClick={() => void save(restart)} class={MAIN}>
              {t(count ? "config.save_restart" : "config.restart")}
            </button>
          )}
        </div>
      )}
    </section>
  );
}
