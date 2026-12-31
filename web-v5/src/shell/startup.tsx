import { t } from "../i18n";
import { startEngines, startHeld } from "../state/startup";
import { BUTTON } from "../ui/button";
import { useSaving } from "../ui/saving";

const nameOf = (id: string) => (id === "race" || id === "hoard" ? t(`nav.${id}`) : id);

/** Engines that start paused look broken. It is said on every page, and stays until they are let go. */
export function StartHeld() {
  const { busy, failed, reason, run } = useSaving();
  const held = startHeld.value;
  if (!held.length) return null;
  return (
    <div class="flex flex-wrap items-center gap-x-3 gap-y-2 border-b border-line bg-raised px-4 py-2 text-[0.8125rem] wide:px-5">
      <div role="status" class="min-w-0 flex-1 basis-60 wrap-anywhere">
        <p class="font-semibold">{t("startup.held", { count: held.length, names: held.map(nameOf).join(", ") })}</p>
        <p class="text-muted">{t("startup.about")}</p>
        {failed.value && <p class="text-bad">{t("nodes.not_done", { reason: reason.value })}</p>}
      </div>
      <button type="button" aria-disabled={busy.value} onClick={() => void run(startEngines)} class={BUTTON}>
        {t(busy.value ? "startup.starting" : "startup.go")}
      </button>
    </div>
  );
}
